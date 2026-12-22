//! Transactions: all or nothing.
//!
//! Whatever runs inside of [`Db::transaction`] belongs to the transaction, also code that has
//! the database from somewhere else (`c.db()`, `app.db()`) rather than from the closure. Only
//! tasks started with `tokio::spawn` have connections of their own.

use super::Db;
use super::driver::Tx;
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

type Hook = Box<dyn FnOnce(Db) -> BoxFuture<'static, Result<()>> + Send>;

/// An open transaction.
pub(super) struct Transaction {
    /// Gone once the transaction is finished.
    pub connection: tokio::sync::Mutex<Option<Tx>>,
    /// Work to do once everything is committed.
    hooks: Mutex<Vec<Hook>>,
    /// How many savepoints there have been, and how many are open.
    savepoints: AtomicU32,
    depth: AtomicU32,
    /// See [`Db::rehearse`].
    is_rehearsal: bool,
}

impl Transaction {
    fn new(connection: Tx, is_rehearsal: bool) -> Self {
        let (savepoints, depth) = (AtomicU32::new(0), AtomicU32::new(0));
        Transaction { connection: Some(connection).into(), hooks: Mutex::default(), savepoints, depth, is_rehearsal }
    }

    /// Nobody is supposed to notice a rehearsal, so it doesn't count.
    fn counts(&self) -> bool {
        !self.is_rehearsal || self.depth.load(Relaxed) > 0
    }

    fn hooks(&self) -> MutexGuard<'_, Vec<Hook>> {
        self.hooks.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn finish(&self) -> Result<Tx> {
        self.connection.lock().await.take().ok_or_else(finished)
    }
}

pub(super) fn finished() -> Error {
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
        self.transaction.clone().or_else(|| around(&self.url))
    }

    /// Whether statements belong to a transaction.
    pub fn in_transaction(&self) -> bool {
        self.open_transaction().is_some_and(|transaction| transaction.counts())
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
    pub async fn transaction<F, Fut, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(open) = self.open_transaction() {
            return self.savepoint(&open, f).await;
        }
        let transaction = Arc::new(Transaction::new(self.pool.begin().await?, false));
        let result = self.inside(&transaction, async { f(self.belonging_to(&transaction)).await }).await;
        let connection = transaction.finish().await?;
        let value = match result {
            Ok(value) => value,
            Err(e) => {
                roll_back(connection).await;
                return Err(e);
            }
        };
        connection.commit().await?;
        let hooks = std::mem::take(&mut *transaction.hooks());
        self.run_hooks(hooks).await?;
        Ok(value)
    }

    fn belonging_to(&self, transaction: &Arc<Transaction>) -> Db {
        Db { transaction: Some(transaction.clone()), ..self.clone() }
    }

    async fn savepoint<F, Fut, T>(&self, transaction: &Arc<Transaction>, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        /// Also when the future is dropped.
        struct Leave<'a>(&'a Transaction);
        impl Drop for Leave<'_> {
            fn drop(&mut self) {
                self.0.depth.fetch_sub(1, Relaxed);
            }
        }
        let name = format!("noolara_{}", transaction.savepoints.fetch_add(1, Relaxed) + 1);
        let earlier = transaction.hooks().len();
        self.execute_batch(&format!("SAVEPOINT {name}")).await?;
        transaction.depth.fetch_add(1, Relaxed);
        let open = Leave(transaction);
        let result = self.inside(transaction, async { f(self.belonging_to(transaction)).await }).await;
        if result.is_err() {
            transaction.hooks().truncate(earlier);
            self.execute_batch(&format!("ROLLBACK TO SAVEPOINT {name}")).await?;
        }
        self.execute_batch(&format!("RELEASE SAVEPOINT {name}")).await?;
        drop(open);
        if !transaction.counts() {
            let hooks = std::mem::take(&mut *transaction.hooks());
            self.run_hooks(hooks).await?;
        }
        result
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
        match self.open_transaction() {
            Some(transaction) if transaction.counts() => {
                transaction.hooks().push(Box::new(move |db| Box::pin(f(db))));
                Ok(())
            }
            _ => f(self.clone()).await,
        }
    }

    /// Run every hook, then report the first failure.
    async fn run_hooks(&self, hooks: Vec<Hook>) -> Result<()> {
        let mut outcome = Ok(());
        for hook in hooks {
            if let Err(e) = hook(self.clone()).await {
                log::error!("after_commit hook failed: {e}");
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
    /// inside work as usual, and so does what is to happen after them. MySQL can't undo changes
    /// to tables, only to rows.
    pub async fn rehearse<F: Future<Output = Result<T>>, T>(&self, future: F) -> Result<T> {
        if self.open_transaction().is_some() {
            return Err(Error::msg("there is a transaction already"));
        }
        let transaction = Arc::new(Transaction::new(self.pool.begin().await?, true));
        let result = self.inside(&transaction, future).await;
        roll_back(transaction.finish().await?).await;
        result
    }
}

async fn roll_back(connection: Tx) {
    if let Err(e) = connection.rollback().await {
        log::error!("rollback failed: {e}");
    }
}
