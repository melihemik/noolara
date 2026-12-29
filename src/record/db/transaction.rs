//! Transactions: all or nothing.
//!
//! Whatever runs inside of [`Db::transaction`] belongs to the transaction, also code that has
//! the database from somewhere else (`c.db()`, `app.db()`) rather than from the closure. Only
//! tasks started with `tokio::spawn` have connections of their own.

use super::Db;
use super::driver::{Reply, Tx};
use super::statement::Statement;
use crate::app::App;
use crate::error::{Error, Result};
use crate::monitoring::fault;
use crate::record::key::LookupKey;
use crate::record::{BoxFuture, ModelSchema, boxed};
use crate::support::lock;
use std::any::TypeId;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::OwnedMutexGuard;

type Work<T> = Box<dyn FnOnce(Db, T) -> BoxFuture<'static, Result<()>> + Send>;

/// Work to do once a transaction is over.
enum Hook {
    Committed(Work<()>),
    Undone(Work<()>),
    Record(RecordHook),
}

/// The callbacks of a record that was saved or destroyed.
struct RecordHook {
    model: TypeId,
    key: LookupKey,
    event: RecordEvent,
    /// Gets what has happened to the record, or nothing if that was undone.
    work: Work<Option<RecordEvent>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum RecordEvent {
    Create,
    Update,
    Destroy,
}

/// The callbacks of a record run only once, for all that the transaction has done to it.
fn merged(hooks: Vec<Hook>) -> Vec<Hook> {
    use RecordEvent::*;
    let mut places: HashMap<(TypeId, LookupKey), usize> = HashMap::new();
    let mut merged: Vec<Hook> = Vec::new();
    for hook in hooks {
        if let Hook::Record(new) = &hook {
            let place = *places.entry((new.model, new.key.clone())).or_insert(merged.len());
            if let Some(Hook::Record(earlier)) = merged.get_mut(place) {
                let event = match (earlier.event, new.event) {
                    // Somebody has changed a copy that doesn't know about it.
                    (Destroy, Update) => continue,
                    (Create, Update) => Create,
                    (_, last) => last,
                };
                if let Hook::Record(new) = hook {
                    *earlier = RecordHook { event, ..new };
                }
                continue;
            }
        }
        merged.push(hook);
    }
    merged
}

/// An open transaction.
pub(super) struct Transaction {
    /// Gone once the transaction is finished.
    connection: Arc<tokio::sync::Mutex<Option<Connection>>>,
    hooks: Mutex<Vec<Hook>>,
    /// See [`Db::rehearse`]. Nobody is supposed to notice it: to all others, there is no transaction.
    is_rehearsal: bool,
}

/// What a transaction has for itself until it's finished.
struct Connection {
    source: Source,
    /// The savepoint of a transaction that has borrowed the connection and not given it back.
    lent: Option<String>,
}

enum Source {
    Pool(Tx),
    /// A rehearsal has only one connection for all, so the others wait for it.
    Rehearsal(OwnedMutexGuard<Option<Connection>>),
}

impl Connection {
    fn tx(&mut self) -> Result<&mut Tx> {
        match &mut self.source {
            Source::Pool(tx) => Ok(tx),
            Source::Rehearsal(connection) => connection.as_mut().ok_or_else(finished)?.tx(),
        }
    }

    async fn run(&mut self, statement: &Statement<'_>) -> Result<Reply> {
        if let Some(savepoint) = self.lent.take() {
            // Its future was dropped in the middle of the work.
            self.tx()?.run(&Statement::script(undo(&savepoint))).await?;
        }
        self.tx()?.run(statement).await
    }

    async fn finish(self, keep: bool) -> Result<()> {
        match self.source {
            Source::Pool(tx) if keep => tx.commit().await,
            Source::Pool(tx) => tx.rollback().await,
            Source::Rehearsal(mut lender) => {
                let lender = lender.as_mut().ok_or_else(finished)?;
                let Some(savepoint) = lender.lent.clone() else { return Ok(()) };
                if keep {
                    // Nobody will commit this, but it has to fail where a commit would.
                    lender.tx()?.check_deferred().await?;
                }
                let end = if keep { release(&savepoint) } else { undo(&savepoint) };
                lender.tx()?.run(&Statement::script(end)).await?;
                lender.lent = None;
                Ok(())
            }
        }
    }
}

/// A name that no other savepoint has. MySQL forgets the first of two with the same name.
fn savepoint_name() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(1);
    format!("noolara_{}", COUNT.fetch_add(1, Relaxed))
}

fn release(savepoint: &str) -> String {
    format!("RELEASE SAVEPOINT {savepoint}")
}

fn undo(savepoint: &str) -> String {
    format!("ROLLBACK TO SAVEPOINT {savepoint}; RELEASE SAVEPOINT {savepoint}")
}

impl Transaction {
    async fn begin(db: &Db, is_rehearsal: bool) -> Result<Self> {
        let source = match db.open_transaction() {
            None => Source::Pool(db.pool.begin().await?),
            Some(rehearsal) => {
                let mut connection = rehearsal.connection().await?;
                let lender = connection.as_mut().ok_or_else(finished)?;
                let savepoint = savepoint_name();
                lender.run(&Statement::script(format!("SAVEPOINT {savepoint}"))).await?;
                lender.lent = Some(savepoint);
                Source::Rehearsal(connection)
            }
        };
        let connection = Arc::new(tokio::sync::Mutex::new(Some(Connection { source, lent: None })));
        Ok(Transaction { connection, hooks: Mutex::default(), is_rehearsal })
    }

    async fn connection(&self) -> Result<OwnedMutexGuard<Option<Connection>>> {
        let connection = self.connection.clone().lock_owned();
        if !self.is_rehearsal {
            return Ok(connection.await);
        }
        let too_long = |_| Error::msg("waited too long for the end of another transaction: tests have only one connection to the database");
        tokio::time::timeout(Duration::from_secs(10), connection).await.map_err(too_long)
    }

    pub async fn run(&self, statement: &Statement<'_>) -> Result<Reply> {
        let mut connection = self.connection().await?;
        let connection = connection.as_mut().ok_or_else(finished)?;
        #[cfg(feature = "postgres")]
        if self.is_rehearsal && matches!(connection.tx()?, Tx::Postgres(_)) {
            // There, a statement that fails is the end of the transaction. But nobody knows of one.
            connection.run(&Statement::script("SAVEPOINT noolara_statement")).await?;
            let reply = connection.run(statement).await;
            let done = if reply.is_err() { undo("noolara_statement") } else { release("noolara_statement") };
            connection.run(&Statement::script(done)).await?;
            return reply;
        }
        connection.run(statement).await
    }

    fn hooks(&self) -> MutexGuard<'_, Vec<Hook>> {
        lock(&self.hooks)
    }

    /// Commit, or undo everything.
    async fn finish(&self, keep: bool) -> Result<()> {
        let connection = self.connection().await?.take().ok_or_else(finished)?;
        connection.finish(keep).await
    }

    async fn undo(&self) {
        if let Err(e) = self.finish(false).await {
            log::error!("rollback failed: {e}");
        }
    }
}

fn finished() -> Error {
    Error::msg("the transaction is already finished")
}

tokio::task_local! {
    /// The innermost transaction around the running code.
    static AROUND: Arc<Around>;
}

struct Around {
    /// Which pool the transaction belongs to: each has a URL of its own in memory.
    pool: Arc<str>,
    transaction: Arc<Transaction>,
    /// On another database.
    outer: Option<Arc<Around>>,
}

fn around(pool: &Arc<str>) -> Option<Arc<Transaction>> {
    let mut next = AROUND.try_with(Arc::clone).ok();
    while let Some(around) = next {
        if Arc::ptr_eq(&around.pool, pool) {
            return Some(around.transaction.clone());
        }
        next = around.outer.clone();
    }
    None
}

impl Db {
    /// The transaction that statements belong to, if any.
    pub(super) fn open_transaction(&self) -> Option<Arc<Transaction>> {
        match &self.transaction {
            Some(own) if !own.is_rehearsal => Some(own.clone()),
            other => around(&self.url).or_else(|| other.clone()),
        }
    }

    /// Whether statements belong to a transaction.
    pub fn in_transaction(&self) -> bool {
        self.open_transaction().is_some_and(|transaction| !transaction.is_rehearsal)
    }

    /// The work is boxed, or else futures of code with a few transactions in each other would
    /// become very large.
    fn inside<F: Future>(&self, transaction: &Arc<Transaction>, work: F) -> impl Future<Output = F::Output> + use<F> {
        let outer = AROUND.try_with(Arc::clone).ok();
        AROUND.scope(Arc::new(Around { pool: self.url.clone(), transaction: transaction.clone(), outer }), Box::pin(work))
    }

    /// Run `f` inside a transaction: committed when it returns `Ok`, rolled back on `Err` (or
    /// when the future is dropped). [`Error::AfterCommit`] means that it was committed, but that
    /// a hook that ran afterwards failed.
    ///
    /// Inside a transaction this opens a savepoint, so a nested block that fails is undone
    /// without losing the work around it (`transaction(requires_new: true)`).
    ///
    /// ```no_run
    /// # async fn demo(db: noolara::record::Db) -> noolara::Result<()> {
    /// db.transaction(|tx| async move {
    ///     tx.execute("UPDATE accounts SET balance = balance - 10 WHERE id = ?", &[1.into()]).await?;
    ///     tx.execute("UPDATE accounts SET balance = balance + 10 WHERE id = ?", &[2.into()]).await?;
    ///     Ok(())
    /// }).await
    /// # }
    /// ```
    ///
    /// The handle that `f` gets always belongs to the transaction. Others, such as `c.db()`, do as
    /// well while `f` runs, except in tasks that it spawns.
    ///
    /// If two transactions have locked what the other one needs next, the database gives one of
    /// them up. That is an [`Error::Deadlocked`], and the whole transaction can be done again.
    /// Statements without a transaction around them are repeated for you.
    pub async fn transaction<F, Fut, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(open) = self.open_transaction().filter(|transaction| !transaction.is_rehearsal) {
            return self.savepoint(&open, f).await;
        }
        let started = Instant::now();
        let transaction = Arc::new(Transaction::begin(self, false).await?);
        let result = self.inside(&transaction, async { f(self.belonging_to(&transaction)).await }).await;
        let result = match result {
            Ok(value) => transaction.finish(true).await.map(|_| value),
            Err(e) => {
                transaction.undo().await;
                Err(e)
            }
        };
        self.publish("transaction.record", started, result.as_ref().err(), |database| {
            let outcome = if result.is_ok() { "commit" } else { "rollback" };
            serde_json::json!({ "database": database, "outcome": outcome })
        });
        let hooks = std::mem::take(&mut *transaction.hooks());
        match result {
            Ok(value) => self.run_hooks(hooks, true).await.map(|_| value),
            Err(e) => {
                // This is more important than what else goes wrong.
                let _ = self.run_hooks(hooks, false).await;
                Err(e)
            }
        }
    }

    fn belonging_to(&self, transaction: &Arc<Transaction>) -> Db {
        Db { transaction: Some(transaction.clone()), ..self.clone() }
    }

    async fn savepoint<F, Fut, T>(&self, transaction: &Arc<Transaction>, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let (name, earlier) = (savepoint_name(), transaction.hooks().len());
        self.execute_batch(&format!("SAVEPOINT {name}")).await?;
        let result = self.inside(transaction, async { f(self.belonging_to(transaction)).await }).await;
        if result.is_ok() {
            self.execute_batch(&release(&name)).await?;
            return result;
        }
        let hooks = transaction.hooks().split_off(earlier);
        self.execute_batch(&undo(&name)).await?;
        let _ = self.run_hooks(hooks, false).await;
        result
    }

    /// The transaction, unless there is none, or only a rehearsal, which nobody is supposed to
    /// notice.
    fn real_transaction(&self) -> Option<Arc<Transaction>> {
        self.open_transaction().filter(|transaction| !transaction.is_rehearsal)
    }

    /// Run `f` in the current transaction, opening one only when there is none (what a plain
    /// `transaction do` does in Rails). Cheaper than a nested [`Db::transaction`], but a failure
    /// must be passed on: the work done so far is not undone here.
    pub async fn join_transaction<F, Fut, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if self.in_transaction() { Box::pin(f(self.clone())).await } else { self.transaction(f).await }
    }

    /// Do something once the surrounding transaction is committed, or right away outside of one
    /// (`ActiveRecord.after_all_transactions_commit`). Dropped if the transaction rolls back.
    pub async fn after_commit<F, Fut>(&self, f: F) -> Result<()>
    where
        F: FnOnce(Db) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        match self.real_transaction() {
            Some(transaction) => {
                transaction.hooks().push(Hook::Committed(Box::new(|db, _| Box::pin(f(db)))));
                Ok(())
            }
            None => boxed(f(self.clone())).await,
        }
    }

    /// Do something if the surrounding transaction is undone, and then only after that: put
    /// something right that isn't in the database. Outside of a transaction nothing is undone, so
    /// nothing happens. The same goes for a transaction whose future is dropped.
    pub fn after_rollback<F, Fut>(&self, f: F)
    where
        F: FnOnce(Db) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        if let Some(transaction) = self.real_transaction() {
            transaction.hooks().push(Hook::Undone(Box::new(|db, _| Box::pin(f(db)))));
        }
    }

    /// Run callbacks of a record when the surrounding transaction is over, or right away outside
    /// of one. If there are several for the same record, only the last ones run.
    pub(crate) async fn after_change<M, F, Fut>(&self, record: &M, event: RecordEvent, f: F) -> Result<()>
    where
        M: ModelSchema,
        F: FnOnce(M, Db, Option<RecordEvent>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let record = record.clone();
        match (self.real_transaction(), LookupKey::of(&record.id_value())) {
            (Some(transaction), Some(key)) => {
                let work: Work<_> = Box::new(|db, event| Box::pin(f(record, db, event)));
                transaction.hooks().push(Hook::Record(RecordHook { model: TypeId::of::<M>(), key, event, work }));
                Ok(())
            }
            _ => boxed(f(record, self.clone(), Some(event))).await,
        }
    }

    /// Run every hook, then report the first failure.
    async fn run_hooks(&self, hooks: Vec<Hook>, is_committed: bool) -> Result<()> {
        let mut outcome = Ok(());
        for hook in merged(hooks) {
            let done = match hook {
                Hook::Committed(work) if is_committed => work(self.clone(), ()),
                Hook::Undone(work) if !is_committed => work(self.clone(), ()),
                Hook::Record(RecordHook { event, work, .. }) => work(self.clone(), is_committed.then_some(event)),
                _ => continue,
            };
            if let Err(e) = done.await {
                if is_committed {
                    // The one who has opened the transaction gets it.
                    log::error!("a hook failed after the commit: {e}");
                } else {
                    fault(App::of(self).ok(), "record", "a hook failed after the rollback", &e);
                }
                outcome = outcome.and(Err(Error::AfterCommit(Box::new(e))));
            }
        }
        outcome
    }

    /// Do something and undo everything that it has changed in the database, so that tests can
    /// share one (`use_transactional_tests`):
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// # let db = Db::memory().await?;
    /// # db.execute_batch("CREATE TABLE posts (title TEXT)").await?;
    /// db.rehearse(async {
    ///     db.execute("INSERT INTO posts (title) VALUES ('Hello')", &[]).await?;
    ///     assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM posts", &[]).await?, 1);
    ///     Ok(())
    /// })
    /// .await?;
    /// assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM posts", &[]).await?, 0);
    /// # Ok::<(), noolara::Error>(())
    /// # }).unwrap();
    /// ```
    ///
    /// Requests of a [`TestClient`](crate::testing::TestClient) are part of it too. Transactions
    /// inside work as usual, and so does what is to happen after them. When one ends, the constraints
    /// that [wait](crate::record::Deferrable) for that are checked. MySQL can't undo changes to
    /// tables, only to rows.
    ///
    /// With a database on a server, [`TestClient::build`](crate::testing::TestClient::build) does
    /// this for the whole test.
    pub async fn rehearse<F: Future<Output = Result<T>>, T>(&self, future: F) -> Result<T> {
        if self.in_transaction() {
            return Err(Error::msg("there is a transaction already"));
        }
        let transaction = Arc::new(Transaction::begin(self, true).await?);
        let result = self.inside(&transaction, future).await;
        transaction.undo().await;
        result
    }

    /// A handle that stands for a rehearsal, which ends when it and its clones are gone.
    pub(crate) async fn for_rehearsals(&self) -> Result<Db> {
        Ok(self.belonging_to(&Arc::new(Transaction::begin(self, true).await?)))
    }

    /// End this rehearsal and close its connection, without leaving it to somebody in the
    /// background.
    pub(crate) async fn close_rehearsals(&self) {
        if let Some(rehearsal) = &self.transaction {
            rehearsal.undo().await;
        }
        self.close().await;
    }
}
