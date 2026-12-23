//! What mails look like, shown in the browser (`ActionMailer::Preview`).

use super::Mail;
use crate::app::App;
use crate::controller::{Context, Target, settle};
use crate::error::{Error, Result};
use crate::http::url::encode_segment;
use crate::http::{Request, Response};
use crate::i18n;
use crate::routing::{BoxFuture, Handler, handler};
use crate::support::number::number_to_human_size;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use std::future::Future;
use std::sync::Arc;

const PATH: &str = "/noolara/mailers";
const PAGE: &str = include_str!("preview.html");

#[derive(Clone)]
pub(crate) struct Preview {
    name: String,
    compose: Arc<dyn Fn(App) -> BoxFuture<Result<Mail>> + Send + Sync>,
}

impl Preview {
    pub fn new<F, Fut>(name: &str, compose: F) -> Self
    where
        F: Fn(App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Mail>> + Send + 'static,
    {
        Preview { name: name.trim_matches('/').to_string(), compose: Arc::new(move |app| Box::pin(compose(app))) }
    }

    fn url(&self) -> String {
        format!("{PATH}/{}", self.name.split('/').map(encode_segment).collect::<Vec<_>>().join("/"))
    }

    /// The mail, without a trace of what was saved in order to make it.
    async fn mail(&self, app: &App, locale: &str) -> Result<Mail> {
        let mail = i18n::with_locale(locale, (self.compose)(app.clone()));
        let mut mail = match app.database() {
            Some(db) => db.rehearse(mail).await?,
            None => mail.await?,
        };
        if mail.from.is_empty() {
            mail.from = app.config().mailer.default_from.clone();
        }
        Ok(mail)
    }
}

/// The page for a request, if it's about previews and they are switched on.
pub(crate) fn find(app: &App, request: &Request) -> Option<(Target, Handler)> {
    let name = request.path.strip_prefix(PATH).filter(|rest| rest.is_empty() || rest.starts_with('/'))?;
    if !app.config().mailer.previews || !request.is_get() {
        return None;
    }
    let name = crate::http::url::decode(name.trim_matches('/')).to_string();
    let target = Target { controller: "noolara/mailers".into(), action: "preview".into(), ..Default::default() };
    Some((target, settle(handler(move |c| show(c, name.clone())))))
}

#[derive(Serialize)]
struct File {
    name: String,
    size: String,
    url: String,
}

async fn show(c: Context, name: String) -> Result<Response> {
    let app = c.app().clone();
    let previews = &app.mailer().hooks.previews;
    let list: Vec<_> = previews.iter().map(|preview| (&preview.name, preview.url())).collect();
    if name.is_empty() {
        return page(minijinja::context! { previews => list });
    }
    let preview = previews.iter().find(|preview| preview.name == name);
    let preview = preview.ok_or_else(|| Error::Status(404, format!("There is no preview {name:?}")))?;
    let locale = c.param("locale").filter(|locale| app.i18n().is_available(locale)).unwrap_or_else(|| c.locale());
    let mail = preview.mail(&app, &locale).await?;

    if let Some(index) = c.param("attachment") {
        let file = index.parse().ok().and_then(|index: usize| mail.attachments.get(index));
        let file = file.ok_or_else(|| Error::Status(404, "There is no such attachment".into()))?;
        return Ok(Response::send_data(file.data.clone(), &file.content_type, Some(&file.filename), false));
    }
    let query = |name: &str, value: &str| format!("{}?locale={}&{name}={}", preview.url(), encode_segment(&locale), encode_segment(value));
    let parts = [("html", mail.html_body.is_some()), ("text", mail.text_body.is_some()), ("source", true)];
    let parts: Vec<&str> = parts.into_iter().filter(|(_, is_there)| *is_there).map(|(part, _)| part).collect();
    let part = c.param("part").filter(|part| parts.contains(&part.as_str())).unwrap_or_else(|| parts[0].to_string());
    if c.param("frame").is_some() {
        return Ok(html(&mail));
    }
    let content = match part.as_str() {
        "text" => mail.text_body.clone(),
        "source" => Some(mail.to_rfc822().unwrap_or_else(|problem| problem.to_string())),
        _ => None,
    };
    let files = mail.attachments.iter().enumerate();
    let files = files.map(|(index, file)| File {
        name: file.filename.clone(),
        size: number_to_human_size(file.data.len() as u64),
        url: query("attachment", &index.to_string()),
    });
    let headers: Vec<_> = mail.summary().into_iter().filter(|(name, _)| *name != "Attachments").collect();
    let locales = app.i18n().available_locales();
    let locales: Vec<_> = locales.iter().map(|locale| (locale, format!("{}?locale={}", preview.url(), encode_segment(locale)))).collect();
    page(minijinja::context! {
        previews => list,
        name => preview.name,
        locales,
        locale,
        headers,
        files => files.collect::<Vec<_>>(),
        parts => parts.iter().map(|part| (part, query("part", part))).collect::<Vec<_>>(),
        part,
        frame => query("frame", "html"),
        content,
    })
}

fn page(data: minijinja::Value) -> Result<Response> {
    let policy = "default-src 'none'; style-src 'unsafe-inline'; frame-src 'self'";
    Ok(Response::html(crate::view::render_own("preview.html", PAGE, data)?).with_header("content-security-policy", policy))
}

/// The HTML of the mail for a frame, with its pictures.
fn html(mail: &Mail) -> Response {
    let mut html = mail.html_body.clone().unwrap_or_default();
    for file in mail.attachments.iter().filter(|file| file.is_inline) {
        let data = format!("data:{};base64,{}", file.content_type, STANDARD.encode(&file.data));
        html = super::message::replace_reference(&html, &file.filename, &data);
    }
    // Links open in a tab of their own, and scripts don't run, as in mail programs.
    let html = format!("<base target=\"_blank\">{html}");
    Response::html(html)
        .with_header("content-security-policy", "sandbox allow-popups allow-popups-to-escape-sandbox")
        .with_header("x-frame-options", "SAMEORIGIN")
}
