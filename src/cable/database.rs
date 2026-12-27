//! Messages between processes, through the table `noolara_cable_messages` (`Solid Cable`).

use super::hub::Hub;
use crate::app::App;
use crate::error::Result;
use crate::monitoring::fault;
use crate::record::{Db, Migration, Query, Schema, ToValue, Value};
use crate::support::lock;
use crate::support::time::now;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::sleep;

const TABLE: &str = "noolara_cable_messages";

/// How long messages stay in the table. They are read within a moment.
const KEEP: chrono::Duration = chrono::Duration::hours(1);
/// How often this process removes old ones, at most.
const CLEANING: Duration = Duration::from_secs(60);

/// Messages get their numbers before others can see them, so they don't always appear in the order
/// of the numbers. For this long, those that were skipped are looked for.
const PATIENCE: Duration = Duration::from_secs(10);
const MOST_MISSING: i64 = 100;

/// How many messages are read at a time.
const BATCH: usize = 500;

fn messages() -> Query<()> {
    Query::table(TABLE)
}

/// Reads the messages of all processes for the listeners of this one, as long as there are any.
pub(super) struct Reader {
    hub: Arc<Hub>,
    every: Duration,
    runtime: OnceLock<Handle>,
    reading: Arc<tokio::sync::Mutex<Option<Reading>>>,
    /// There is a new message for sure.
    wake: Arc<Notify>,
    cleaned: Mutex<Option<Instant>>,
}

struct Reading {
    position: Position,
    task: JoinHandle<()>,
}

impl Reader {
    pub fn new(hub: Arc<Hub>, every: Duration) -> Self {
        let every = every.max(Duration::from_millis(1));
        Reader { hub, every, runtime: OnceLock::new(), reading: Arc::default(), wake: Arc::default(), cleaned: Mutex::default() }
    }

    /// Read in this runtime from now on, instead of the one of whoever listens first.
    pub fn stay_here(&self) {
        let _ = self.runtime.set(Handle::current());
    }

    /// Send a message to all processes.
    pub async fn publish(&self, db: &Db, stream: &str, message: &str) -> Result<()> {
        let row = [("stream", stream.into()), ("message", message.into()), ("created_at", now().to_value())];
        messages().insert(db, &row).await?;
        self.wake.notify_one();
        let is_due = {
            let mut cleaned = lock(&self.cleaned);
            let is_due = cleaned.is_none_or(|last| last.elapsed() > CLEANING);
            if is_due {
                *cleaned = Some(Instant::now());
            }
            is_due
        };
        if is_due && let Err(error) = messages().where_lt("created_at", now() - KEEP).delete_all(db).await {
            log::warn!("[ActionCable] old messages can't be removed: {error}");
        }
        Ok(())
    }

    /// Make sure that the listeners get what is sent from now on.
    pub async fn start(&self, db: &Db) -> Result<()> {
        let mut reading = self.reading.lock().await;
        if reading.as_ref().is_some_and(|reading| !reading.task.is_finished()) {
            return Ok(());
        }
        let db = db.clone().quiet();
        let position = Position::now(&db).await?;
        let (hub, wake, shared, every) = (self.hub.clone(), self.wake.clone(), self.reading.clone(), self.every);
        let runtime = self.runtime.get().cloned().unwrap_or_else(Handle::current);
        let task = runtime.spawn(async move {
            let mut last_problem = String::new();
            loop {
                tokio::select! {
                    _ = sleep(every) => {}
                    _ = wake.notified() => {}
                }
                let mut reading = shared.lock().await;
                if hub.is_empty() {
                    *reading = None;
                }
                let Some(Reading { position, .. }) = &mut *reading else { return };
                match position.read(&db, &hub).await {
                    Ok(()) => last_problem.clear(),
                    Err(error) => {
                        drop(reading);
                        let problem = error.to_string();
                        if problem != last_problem {
                            fault(App::of(&db).ok(), "cable", "[ActionCable] messages of other processes can't be read", &error);
                        }
                        last_problem = problem;
                        sleep(Duration::from_secs(1)).await;
                    }
                }
            }
        });
        *reading = Some(Reading { position, task });
        Ok(())
    }
}

/// Which messages were read.
#[derive(Debug, Default)]
struct Position {
    last: i64,
    missing: BTreeMap<i64, Instant>,
}

impl Position {
    /// After all that can be seen now.
    async fn now(db: &Db) -> Result<Self> {
        let last = messages().maximum::<i64>(db, "id").await?.unwrap_or(0);
        let first = (last - MOST_MISSING).max(0) + 1;
        let known: Vec<i64> = messages().where_gte("id", first).pluck(db, "id").await?;
        let missing = (first..last).filter(|id| !known.contains(id)).map(|id| (id, Instant::now())).collect();
        Ok(Position { last, missing })
    }

    async fn read(&mut self, db: &Db, hub: &Hub) -> Result<()> {
        loop {
            self.missing.retain(|_, since| since.elapsed() < PATIENCE);
            let marks = vec!["?"; self.missing.len()].join(", ");
            let new = if marks.is_empty() { "id > ?".to_string() } else { format!("id > ? OR id IN ({marks})") };
            let params: Vec<Value> = std::iter::once(self.last).chain(self.missing.keys().copied()).map(Value::from).collect();
            let new = messages().filter(&new, params).order("id").limit(BATCH as i64);
            let new: Vec<(i64, String)> = new.pluck(db, "id, stream").await?;
            // Most are likely for others.
            let ours: Vec<i64> = new.iter().filter(|(_, stream)| hub.listeners(stream) > 0).map(|(id, _)| *id).collect();
            if !ours.is_empty() {
                let ours: Vec<(String, String)> = messages().where_in("id", ours).order("id").pluck(db, "stream, message").await?;
                ours.iter().for_each(|(stream, message)| hub.deliver(stream, message));
            }
            new.iter().for_each(|(id, _)| self.pass(*id));
            if new.len() < BATCH {
                return Ok(());
            }
        }
    }

    fn pass(&mut self, id: i64) {
        self.missing.remove(&id);
        if id > self.last {
            let skipped = (self.last + 1).max(id - MOST_MISSING)..id;
            self.missing.extend(skipped.map(|id| (id, Instant::now())));
            self.last = id;
        }
    }
}

struct CreateNoolaraCableMessages;

impl Migration for CreateNoolaraCableMessages {
    fn version(&self) -> &'static str {
        "00000000000004"
    }
    fn name(&self) -> &'static str {
        "CreateNoolaraCableMessages"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table(TABLE, |t| {
            t.text("stream").not_null();
            t.text("message").not_null();
            t.datetime("created_at").not_null().index();
        });
    }
}

pub(crate) fn migrations() -> &'static [&'static dyn Migration] {
    &[&CreateNoolaraCableMessages]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_that_were_skipped_are_looked_for() {
        let mut position = Position { last: 5, ..Default::default() };
        let missing = |position: &Position| position.missing.keys().copied().collect::<Vec<_>>();
        position.pass(6);
        position.pass(9);
        assert_eq!((position.last, missing(&position)), (9, vec![7, 8]));
        position.pass(7);
        assert_eq!((position.last, missing(&position)), (9, vec![8]));
        position.pass(5000);
        assert_eq!((position.last, position.missing.len()), (5000, 1 + MOST_MISSING as usize - 1 + 1));
    }
}
