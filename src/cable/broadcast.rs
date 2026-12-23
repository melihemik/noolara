//! Records that show pages what has become of them (`Turbo::Broadcastable`).

use super::stream::Streamable;
use crate::app::App;
use crate::error::{Error, Result};
use crate::record::{Model, Record};
use crate::support::pluralize;
use crate::view::{TurboStream, merge, to_value};
use minijinja::Value;
use serde::Serialize;
use std::future::Future;

tokio::task_local! {
    static SILENT: ();
}

/// Run something without telling pages about the records that it changes
/// (`suppressing_turbo_broadcasts`), such as an import.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # async fn import(db: &Db) -> noolara::Result<()> { Ok(()) }
/// # async fn f(db: Db) -> noolara::Result<()> {
/// noolara::cable::without_broadcasts(import(&db)).await?;
/// # Ok(())
/// # }
/// ```
pub fn without_broadcasts<F: Future>(work: F) -> impl Future<Output = F::Output> {
    SILENT.scope((), work)
}

/// Models that can be shown by templates.
pub trait Broadcastable: Model + Serialize {
    /// Change the pages with `turbo_stream_from(...)` for this stream.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::cable::Broadcastable;
    /// # #[derive(Model, Clone, Debug, Default, Serialize)]
    /// # struct Post { id: Id, title: String }
    /// # impl Model for Post {}
    /// # async fn f(post: Post) -> noolara::Result<()> {
    /// // Shows app/views/posts/_post.html instead of the element with the id "post_7".
    /// post.broadcast_to(&post).replace().await?;
    /// post.broadcast_to("posts").partial("posts/row").target("list").prepend().await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Everyone gets the same HTML: it doesn't know who `current_user` is, and it's in the language
    /// of the request or job that it comes from. A site with several languages can have a stream for
    /// each, with `turbo_stream_from("posts", locale)` in the template:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::cable::Broadcastable;
    /// # #[derive(Model, Clone, Debug, Default, Serialize)]
    /// # struct Post { id: Id, title: String }
    /// # impl Model for Post {}
    /// # async fn f(app: App, post: Post) -> noolara::Result<()> {
    /// use noolara::i18n::with_locale;
    ///
    /// for locale in app.i18n().available_locales() {
    ///     with_locale(&locale, post.broadcast_to(("posts", &locale)).prepend()).await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    fn broadcast_to(&self, stream: impl Streamable) -> Broadcast {
        let state = match self.history() {
            None => State::Unknown,
            Some(_) if self.is_destroyed() => State::Destroyed,
            Some(_) if self.was_new_record() => State::Created,
            Some(_) => State::Updated,
        };
        Broadcast {
            stream: stream.stream_name(),
            record: to_value(self),
            id: self.dom_id(),
            list: pluralize(&Self::param_key()),
            model: Self::param_key(),
            state,
            partial: None,
            target: None,
            locals: Value::from(()),
            prepends: false,
        }
    }
}

impl<M: Model + Serialize> Broadcastable for M {}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Created,
    Updated,
    Destroyed,
    Unknown,
}

/// What is sent to a stream about a record. The record is shown by its partial,
/// `posts/_post.html`, unless you choose another one.
///
/// It is rendered in the language of the request that has caused it, and without its session. Who
/// is looking at the page isn't known.
#[must_use = "call `append`, `replace`, `remove` or the like"]
#[derive(Debug, Clone)]
pub struct Broadcast {
    stream: String,
    record: Value,
    /// `post_7`
    id: String,
    /// `posts`
    list: String,
    /// `post`
    model: String,
    state: State,
    partial: Option<String>,
    target: Option<String>,
    locals: Value,
    prepends: bool,
}

impl Broadcast {
    /// Another partial: `posts/row` is `app/views/posts/_row.html`. The record is in the variable
    /// `row` there, and in `post`.
    pub fn partial(mut self, name: &str) -> Self {
        self.partial = Some(name.to_string());
        self
    }

    /// Variables for the partial besides the record: `context! { compact => true }`.
    pub fn locals(mut self, locals: Value) -> Self {
        self.locals = locals;
        self
    }

    /// The id of the element to change. By default, records are added to the one called `posts`,
    /// and `post_7` is replaced, updated and removed.
    pub fn target(mut self, id: &str) -> Self {
        self.target = Some(id.to_string());
        self
    }

    /// Let [`Broadcast::changes`] put new records first.
    pub fn newest_first(mut self) -> Self {
        self.prepends = true;
        self
    }

    /// Show what the last save has done, for `after_commit`: add a new record, replace one that has
    /// changed, and remove one that was destroyed.
    ///
    /// [`Broadcast::target`] is only for new records then.
    pub async fn changes(mut self) -> Result<()> {
        match self.state {
            State::Created if self.prepends => self.prepend().await,
            State::Created => self.append().await,
            state => {
                self.target = None;
                match state {
                    State::Destroyed => self.remove().await,
                    State::Updated => self.replace().await,
                    _ => Err(Error::msg("this only works for models with a primary key of the type `Id`")),
                }
            }
        }
    }

    /// Show the record as the last one in a list.
    pub async fn append(self) -> Result<()> {
        self.add("append").await
    }

    /// Show the record as the first one in a list.
    pub async fn prepend(self) -> Result<()> {
        self.add("prepend").await
    }

    /// Show the record in front of the element with this id.
    pub async fn before(self, id: &str) -> Result<()> {
        self.target(id).add("before").await
    }

    /// Show the record after the element with this id.
    pub async fn after(self, id: &str) -> Result<()> {
        self.target(id).add("after").await
    }

    /// Show the record as it is now.
    pub async fn replace(self) -> Result<()> {
        let id = self.id.clone();
        self.show("replace", id).await
    }

    /// Change what is in the element of the record, but not the element itself.
    pub async fn update(self) -> Result<()> {
        let id = self.id.clone();
        self.show("update", id).await
    }

    pub async fn remove(self) -> Result<()> {
        let target = self.target.clone().unwrap_or_else(|| self.id.clone());
        self.send(|_| Ok(TurboStream::new().remove(&target))).await
    }

    /// Have the pages load themselves again. With `turbo_refreshes_with(method="morph")` they keep
    /// what hasn't changed.
    ///
    /// The page of whoever has made the change isn't loaded again: it has got the response.
    pub async fn refresh(self) -> Result<()> {
        self.send(|_| Ok(TurboStream::new().refresh())).await
    }

    async fn add(self, action: &str) -> Result<()> {
        let list = self.list.clone();
        self.show(action, list).await
    }

    async fn show(self, action: &str, target: String) -> Result<()> {
        let target = self.target.clone().unwrap_or(target);
        let own = crate::context! {
            _action => action, _target => target, _record => self.record, _partial => self.partial, _locals => self.locals
        };
        let data = merge([own, [(self.model.clone(), self.record.clone())].into_iter().collect()]);
        let template = "{{ turbo_stream.action(_action, _target, _record, partial=_partial, locals=_locals) }}";
        self.send(|app| app.views().render_str(template, &data).map(TurboStream::from_html)).await
    }

    async fn send(self, change: impl FnOnce(&App) -> Result<TurboStream>) -> Result<()> {
        if SILENT.try_with(|_| ()).is_ok() {
            return Ok(());
        }
        let Ok(app) = App::current() else {
            log::warn!("Pages don't hear about {}: there is no current app, see `App::scope`", self.id);
            return Ok(());
        };
        change(&app)?.broadcast_to(self.stream).await
    }
}
