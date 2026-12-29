//! What is left out while something runs: timestamps that nobody needs, and records that nobody wants.

use super::model::ModelSchema;
use std::future::Future;

/// The records of a model.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Kind {
    table: &'static str,
    /// What the table calls them, if it has those of several models.
    name: Option<&'static str>,
}

impl Kind {
    fn of<M: ModelSchema>() -> Self {
        Kind { table: M::table_name(), name: M::inheritance().map(|(_, name)| name) }
    }

    fn includes(self, other: Kind) -> bool {
        self.table == other.table && (self.name.is_none() || self.name == other.name)
    }
}

#[derive(Debug, Clone, Default)]
struct Exceptions {
    untouched: Vec<Kind>,
    is_nothing_touched: bool,
    unsaved: Vec<Kind>,
}

tokio::task_local! {
    static EXCEPTIONS: Exceptions;
}

fn current() -> Exceptions {
    EXCEPTIONS.try_with(Exceptions::clone).unwrap_or_default()
}

/// While this runs, no record is [touched](super::Record::touch), neither directly nor because of a
/// change in what belongs to it (`ActiveRecord::Base.no_touching`).
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Clone, Default)] struct Comment { id: Id, post_id: i64 }
/// # impl Model for Comment {}
/// # async fn import(db: &Db, comments: Vec<Comment>) -> Result<()> {
/// noolara::record::no_touching(async {
///     for comment in comments {
///         Comment::create(db, comment).await?; // The post doesn't change every time.
///     }
///     Ok(())
/// })
/// .await
/// # }
/// ```
///
/// [`Record::no_touching`](super::Record::no_touching) is only about the records of one model.
pub async fn no_touching<F: Future>(work: F) -> F::Output {
    EXCEPTIONS.scope(Exceptions { is_nothing_touched: true, ..current() }, work).await
}

pub(super) async fn without_touching<M: ModelSchema, F: Future>(work: F) -> F::Output {
    let mut exceptions = current();
    exceptions.untouched.push(Kind::of::<M>());
    EXCEPTIONS.scope(exceptions, work).await
}

pub(super) async fn without_saving<M: ModelSchema, F: Future>(work: F) -> F::Output {
    let mut exceptions = current();
    exceptions.unsaved.push(Kind::of::<M>());
    EXCEPTIONS.scope(exceptions, work).await
}

pub(crate) fn is_touched<M: ModelSchema>() -> bool {
    let is_exception = |e: &Exceptions| e.is_nothing_touched || e.untouched.iter().any(|kind| kind.includes(Kind::of::<M>()));
    !EXCEPTIONS.try_with(is_exception).unwrap_or_default()
}

pub(super) fn is_saved<M: ModelSchema>() -> bool {
    !EXCEPTIONS.try_with(|e| e.unsaved.iter().any(|kind| kind.includes(Kind::of::<M>()))).unwrap_or_default()
}
