//! What browsers get while there is no program that could answer them.

use super::colors;
use crate::error::Result;
use crate::http::Format;
use crate::http::format::accepted;
use crate::server::close_door;
use actix_web::http::{StatusCode, header};
use actix_web::{App, HttpRequest, HttpResponse, HttpServer, web};
use minijinja::{Value, context};
use std::net::TcpListener;
use std::process::ExitStatus;
use std::sync::Arc;
use tokio::sync::{Notify, watch};

const PAGE: &str = include_str!("page.html");
/// Answers as soon as it's worth it to ask for the page again. A program that is there by then
/// doesn't know the address, which is an answer as well.
const WAIT_PATH: &str = "/noolara/dev/wait";
/// Where the button leads.
const RETRY_PATH: &str = "/noolara/dev/retry";

pub(super) struct Page {
    title: &'static str,
    about: String,
    /// As the compiler shows them in a terminal.
    mistakes: Vec<String>,
    /// Whether it could help to try the same again.
    is_worth_a_try: bool,
}

impl Page {
    /// There is no program, because the compiler has found these mistakes. If there are none, cargo
    /// couldn't download something, for example.
    pub fn about(mistakes: Vec<String>) -> Page {
        let about = match mistakes.len() {
            0 => "The terminal shows why.".into(),
            1 => "The compiler has found a mistake.".into(),
            count => format!("The compiler has found {count} mistakes."),
        };
        Page { title: "The application can't be built", about, is_worth_a_try: mistakes.is_empty(), mistakes }
    }

    /// The program has ended, and nobody has asked it to.
    pub fn after(status: ExitStatus) -> Page {
        let about = format!("It has ended by itself ({status}). The terminal shows what it had to say.");
        Page { title: "The application doesn't run", about, mistakes: Vec::new(), is_worth_a_try: true }
    }

    /// Answer all requests with this page, until something has happened or somebody has pressed the
    /// button.
    pub async fn show(self, socket: TcpListener, happening: impl Future<Output = ()>) -> Result<()> {
        let (is_over, retry) = (watch::channel(false).0, Arc::new(Notify::new()));
        let data = web::Data::new((self, is_over.clone(), retry.clone()));
        let server = HttpServer::new(move || App::new().app_data(data.clone()).default_service(web::to(respond)));
        let server = server.workers(1).disable_signals().shutdown_timeout(1).listen(socket)?.run();
        let handle = server.handle();
        let server = tokio::spawn(server);
        tokio::select! {
            _ = happening => {}
            _ = retry.notified() => {}
        }
        // Those who wait for this ask again at once, which mustn't bring them here.
        close_door(&handle).await;
        let stopping = handle.stop(true);
        is_over.send_replace(true);
        stopping.await;
        let _ = server.await;
        Ok(())
    }

    fn html(&self, is_repeatable: bool) -> Result<String> {
        let data = context! {
            title => self.title,
            about => self.about,
            mistakes => self.mistakes.iter().map(|text| Value::from_safe_string(colors::to_html(text.trim_end()))).collect::<Vec<_>>(),
            is_worth_a_try => self.is_worth_a_try,
            // To load the page again would send the form again.
            is_repeatable,
            wait_path => WAIT_PATH,
            retry_path => RETRY_PATH,
        };
        crate::view::render_own("page.html", PAGE, data)
    }

    /// For those who don't want a page, such as curl and scripts.
    fn text(&self) -> String {
        let mistakes = self.mistakes.iter().map(|text| format!("\n{}\n", colors::remove(text.trim_end())));
        format!("{}. {}\n{}", self.title, self.about, mistakes.collect::<String>())
    }
}

type State = (Page, watch::Sender<bool>, Arc<Notify>);

async fn respond(http: HttpRequest, state: web::Data<State>) -> HttpResponse {
    let (page, is_over, retry) = &**state;
    match http.path() {
        WAIT_PATH => {
            let _ = is_over.subscribe().wait_for(|is_over| *is_over).await;
            return HttpResponse::NoContent().finish();
        }
        RETRY_PATH if http.method() == "POST" => {
            retry.notify_one();
            return HttpResponse::NoContent().finish();
        }
        path if *is_over.borrow() => {
            // Somebody else can answer this by now.
            let address = http.uri().path_and_query().map_or(path, |address| address.as_str());
            return HttpResponse::TemporaryRedirect().insert_header((header::LOCATION, address)).force_close().finish();
        }
        _ => {}
    }
    let formats = http.headers().get(header::ACCEPT).and_then(|accept| accept.to_str().ok()).map(accepted).unwrap_or_default();
    let html = formats.contains(&Format::Html).then(|| page.html(http.method() == "GET"));
    let (kind, body) = match html {
        Some(Ok(html)) => ("text/html; charset=utf-8", html),
        _ => ("text/plain; charset=utf-8", page.text()),
    };
    let mut response = HttpResponse::build(StatusCode::INTERNAL_SERVER_ERROR);
    response.insert_header((header::CACHE_CONTROL, "no-store")).insert_header((header::CONTENT_TYPE, kind)).body(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_about_mistakes() {
        let page = Page::about(vec!["\x1b[1m\x1b[91merror\x1b[0m: no `<x>`\n\n".into(), "error: another".into()]);
        let html = page.html(true).unwrap();
        assert!(html.contains("<title>The application can&#39;t be built</title>"), "{html}");
        assert!(html.contains("<pre><span class=\"bold color-1\">error</span>: no `&lt;x&gt;`</pre>\n"), "{html}");
        assert!(html.contains("found 2 mistakes") && html.contains(WAIT_PATH) && !html.contains("<button"), "{html}");
        assert!(!page.html(false).unwrap().contains("<script>"), "a form must not be sent again by itself");
        let text = "The application can't be built. The compiler has found 2 mistakes.\n\nerror: no `<x>`\n\nerror: another\n";
        assert_eq!(page.text(), text);
        for (page, words) in [(Page::about(Vec::new()), "terminal shows why"), (Page::after(ExitStatus::default()), "ended by itself")] {
            assert!(page.html(true).unwrap().contains("<button") && page.text().contains(words));
        }
    }
}
