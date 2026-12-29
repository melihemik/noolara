//! Answering: `render`, `json`, `redirect_to`, `respond_to`, `send_file`.

use super::Context;
use crate::error::{Error, Result};
use crate::http::{Format, Response, file, url};
use crate::storage::{Blob, Variant};
use serde::Serialize;
use std::path::Path;

impl Context {
    /// Render `app/views/<template>.<format>` inside the layout. The format is the first that the
    /// client accepts and that there is a template for.
    ///
    /// Without a directory, the template is in that of the controller: in actions of
    /// `PostsController`, `"index"` is `posts/index`, or `application/index` for one that several
    /// controllers have.
    pub fn render<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        self.render_in(template, &data, self.layout().as_deref())
    }

    fn render_in<S: Serialize>(&self, template: &str, data: &S, layout: Option<&str>) -> Result<Response> {
        let page = self.app().views().render_for(self, &self.formats(), template, data, layout)?;
        Ok(Response::html(page.body).with_content_type(page.format.mime()))
    }

    /// Render with an explicit status (`render :new, status: :unprocessable_entity`).
    pub fn render_status<S: Serialize>(&self, status: u16, template: &str, data: S) -> Result<Response> {
        Ok(self.render(template, data)?.with_status(status))
    }

    /// Render without a layout.
    pub fn render_without_layout<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        self.render_in(template, &data, None)
    }

    /// Render a template to a string (`render_to_string`).
    pub fn render_to_string<S: Serialize>(&self, template: &str, data: S) -> Result<String> {
        Ok(self.app().views().render_for(self, &self.formats(), template, &data, None)?.body)
    }

    /// Render a Turbo Stream response from `app/views/<template>.turbo_stream`
    /// (or an explicit list of streams with [`crate::view::TurboStream`]).
    pub fn render_turbo_stream<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        let page = self.app().views().render_for(self, &[Format::TurboStream], template, &data, None)?;
        Ok(Response::html(page.body).with_content_type(Format::TurboStream.mime()))
    }

    /// `render json:`
    pub fn json<S: Serialize + ?Sized>(&self, value: &S) -> Result<Response> {
        Ok(Response::new(200).with_content_type("application/json").with_body(serde_json::to_vec(value)?))
    }

    /// `redirect_to` – 302 for GET, 303 for other methods (what Turbo expects). Only within the
    /// site: a location that comes from a parameter can't lead visitors elsewhere. Use
    /// [`Response::redirect`] to send them to another site on purpose.
    pub fn redirect_to(&self, location: impl AsRef<str>) -> Response {
        let response = if self.request().is_get() { Response::redirect(location) } else { Response::see_other(location) };
        Response { local_redirect: true, ..response }
    }

    /// `redirect_back(fallback_location:)`
    pub fn redirect_back(&self, fallback: &str) -> Response {
        self.redirect_to(self.request().referer().and_then(|referer| self.url_from(referer)).unwrap_or(fallback))
    }

    /// A URL that may come from anywhere, if it leads to this site (`url_from`).
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// fn after_login(c: &Context) -> Response {
    ///     let return_to = c.param("return_to").unwrap_or_default();
    ///     c.redirect_to(c.url_from(&return_to).unwrap_or("/"))
    /// }
    /// ```
    pub fn url_from<'a>(&self, location: &'a str) -> Option<&'a str> {
        url::is_local(location, &self.request().host).then_some(location)
    }

    /// `head :status`
    pub fn head(&self, status: u16) -> Response {
        Response::head(status)
    }

    /// `send_file` – a file below the app's directory (or an absolute path), piece by piece and
    /// with ranges, so that videos can be sought. Not found if there is no such file.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// async fn report(c: Context) -> noolara::Result<Response> {
    ///     Ok(c.send_file("storage/reports/2026.pdf").await?.download_as("Rapor 2026.pdf"))
    /// }
    /// ```
    ///
    /// Don't build the path from parameters.
    pub async fn send_file(&self, path: impl AsRef<Path>) -> Result<Response> {
        let path = self.config().path(path);
        file::send_file(self.request(), &path, &path.to_string_lossy()).await
    }

    /// Answer with a file of a record. That's for files that not everyone may see: whoever knows
    /// the [`url`](Blob::url) of one can get it, but here the action decides.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Debug, Default)] struct Invoice { id: Id, user_id: i64, pdf: HasOneAttached }
    /// # impl Model for Invoice {}
    /// # async fn current_user_id(c: &Context) -> noolara::Result<i64> { Ok(1) }
    /// async fn pdf(c: Context) -> noolara::Result<Response> {
    ///     let own = Invoice::where_eq("user_id", current_user_id(&c).await?).includes("pdf");
    ///     let invoice = own.find(c.db()?, c.id()?).await?;
    ///     c.send_blob(invoice.pdf.required()?).await
    /// }
    /// ```
    pub async fn send_blob(&self, blob: &Blob) -> Result<Response> {
        self.app().storage().send(self.request(), blob).await
    }

    /// Answer with a [`Variant`] of an image that not everyone may see:
    /// `c.send_variant(&photo.variant("thumb")?)`.
    pub async fn send_variant(&self, variant: &Variant) -> Result<Response> {
        self.app().storage().send_variant(self.db()?, self.request(), variant, false).await
    }

    /// Respond depending on the requested format (`respond_to`). Of the formats that the client
    /// accepts, the one it prefers is chosen.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # async fn index(c: Context) -> noolara::Result<Response> {
    /// # let posts: Vec<String> = vec![];
    /// c.respond_to()
    ///     .html(|| c.render("posts/index", context! { posts }))
    ///     .json(|| c.json(&posts))
    ///     .finish()
    /// # }
    /// ```
    pub fn respond_to(&self) -> RespondTo<'_> {
        RespondTo { c: self, answers: Vec::new() }
    }
}

type Answer<'a> = Box<dyn FnOnce() -> Result<Response> + 'a>;

/// Builder for `respond_to do |format| ... end`.
pub struct RespondTo<'a> {
    c: &'a Context,
    answers: Vec<(Format, Answer<'a>)>,
}

impl<'a> RespondTo<'a> {
    pub fn html(self, f: impl FnOnce() -> Result<Response> + 'a) -> Self {
        self.format(Format::Html, f)
    }

    pub fn json(self, f: impl FnOnce() -> Result<Response> + 'a) -> Self {
        self.format(Format::Json, f)
    }

    pub fn turbo_stream(self, f: impl FnOnce() -> Result<Response> + 'a) -> Self {
        self.format(Format::TurboStream, f)
    }

    pub fn format(mut self, format: Format, f: impl FnOnce() -> Result<Response> + 'a) -> Self {
        self.answers.push((format, Box::new(f)));
        self
    }

    /// For any other format.
    pub fn any(self, f: impl FnOnce() -> Result<Response> + 'a) -> Self {
        self.format(Format::Any, f)
    }

    /// Answer: 406 Not Acceptable when there is nothing that the client accepts.
    pub fn finish(mut self) -> Result<Response> {
        let wanted = self.c.formats();
        let position = |format: &Format| self.answers.iter().position(|(offered, _)| format.accepts(offered));
        let chosen = wanted.iter().find_map(position).or_else(|| self.answers.iter().position(|(offered, _)| *offered == Format::Any));
        let Some(chosen) = chosen else {
            let offered: Vec<&str> = self.answers.iter().map(|(format, _)| format.extension()).collect();
            return Err(Error::Status(406, format!("Not Acceptable: there is only {}", offered.join(", "))));
        };
        let (format, answer) = self.answers.swap_remove(chosen);
        if format != Format::Any {
            self.c.state().format = Some(format);
        }
        let mut response = answer()?;
        response.add_vary("Accept");
        Ok(response)
    }
}
