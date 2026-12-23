//! Copies of a database that answer questions, so that the database itself has less to do.

use super::driver::{Command, Pool, PoolOptions, Reply};
use super::{Dialect, redact_url};
use crate::error::{Error, Result};
use crate::record::value::Value;
use crate::support::current;
use crate::support::time::instant;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long nobody asks a replica that wasn't there.
const PAUSE: Duration = Duration::from_secs(10);
/// How long a question may wait for a connection. The primary database is always there as well.
const PATIENCE: Duration = Duration::from_secs(1);

/// Where the statements of a handle go.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) enum Role {
    /// Questions of requests that only read go to replicas.
    #[default]
    Automatic,
    Primary,
    /// The same, for tables of noolara. It doesn't matter to a request whether it has changed them.
    Unnoticed,
    Replica,
}

struct Replica {
    pool: Pool,
    name: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// When it wasn't there.
    missed: Option<Instant>,
    /// How many questions it has answered.
    answered: u64,
}

impl Replica {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether to ask it. After a pause a single question finds out whether it is there again.
    fn may_be_there(&self) -> bool {
        let (mut state, now) = (self.state(), instant());
        match state.missed {
            None => true,
            Some(time) if now.saturating_duration_since(time) > PAUSE => {
                state.missed = Some(now);
                true
            }
            Some(_) => false,
        }
    }
}

pub(super) struct Replicas {
    all: Vec<Replica>,
    next: AtomicUsize,
}

impl Replicas {
    /// Nobody connects to them before there is a question.
    pub fn new(dialect: Dialect, urls: &[impl AsRef<str>], options: &PoolOptions) -> Result<Self> {
        let replica = |url: &str| {
            if Dialect::from_url(url)? != dialect {
                return Err(Error::Config(format!("{} can't be a replica of a {} database", redact_url(url), dialect.as_str())));
            }
            let options = PoolOptions { acquire_timeout: options.acquire_timeout.min(PATIENCE), ..options.clone() };
            Ok(Replica { pool: Pool::prepare(dialect, url, &options)?, name: redact_url(url), state: Mutex::default() })
        };
        let all = urls.iter().map(|url| replica(url.as_ref())).collect::<Result<_>>()?;
        Ok(Replicas { all, next: AtomicUsize::new(0) })
    }

    /// Ask one of them, each in turn. `None` if there is none that can answer.
    pub async fn ask(&self, command: Command, sql: &str, params: &[Value]) -> Option<Result<Reply>> {
        let first = self.next.fetch_add(1, Ordering::Relaxed);
        for i in 0..self.all.len() {
            let replica = &self.all[(first.wrapping_add(i)) % self.all.len()];
            if !replica.may_be_there() {
                continue;
            }
            let answered = replica.state().answered;
            let answer = replica.pool.run(command, sql, params).await;
            let mut state = replica.state();
            match answer {
                // It only has too much to do.
                Err(Error::Database(sqlx::Error::PoolTimedOut)) if state.answered != answered => {}
                Err(error) if is_absent(&error) => {
                    if state.missed.is_none() {
                        log::warn!("{} doesn't answer: {error}. It's left out until it does", replica.name);
                    }
                    state.missed = Some(instant());
                }
                answer => {
                    if state.missed.is_some() {
                        log::info!("{} answers again", replica.name);
                    }
                    *state = State { missed: None, answered: state.answered.wrapping_add(1) };
                    match &answer {
                        // A function that is called has something to change.
                        Err(error) if is_change(error) => current::note_change(),
                        Err(error) if has_given_up(error) => {}
                        _ => return Some(answer),
                    }
                    return None;
                }
            }
        }
        None
    }

    pub async fn close(&self) {
        for replica in &self.all {
            replica.pool.close().await;
        }
    }
}

/// Whether the replica is the problem, and not the statement.
fn is_absent(error: &Error) -> bool {
    use sqlx::Error::*;
    match error {
        Error::Database(Io(_) | Tls(_) | Protocol(_) | PoolTimedOut | PoolClosed | WorkerCrashed) => true,
        Error::Database(Database(error)) => {
            let code = error.code().unwrap_or_default();
            // No connection, no permission, no such database, shutting down, too many connections.
            let is_about_server = ["08", "28", "3D", "57P", "53300"].iter().any(|start| code.starts_with(start));
            // SQLite: there is no such file.
            let has_no_file = code.len() < 5 && code.parse::<u32>().is_ok_and(|code| code & 0xff == 14);
            is_about_server || has_no_file || error.message().starts_with("Unknown database")
        }
        _ => false,
    }
}

/// Whether the statement needs more than reading.
fn is_change(error: &Error) -> bool {
    let Error::Database(sqlx::Error::Database(error)) = error else { return false };
    error.code().as_deref() == Some("25006") || error.message().contains("read-only option")
}

/// Whether the replica has preferred the changes that it receives to a question that is in their
/// way.
fn has_given_up(error: &Error) -> bool {
    let Error::Database(sqlx::Error::Database(error)) = error else { return false };
    error.code().as_deref() == Some("40001")
}

/// Whether a statement is a question and nothing else. When in doubt it isn't.
pub(super) fn is_question(command: Command, sql: &str) -> bool {
    const CHANGES: &[&str] = &[
        "INSERT",
        "UPDATE",
        "DELETE",
        "MERGE",
        "REPLACE",
        "INTO",
        "SHARE",
        "LOCK",
        "NEXTVAL",
        "SETVAL",
        "LASTVAL",
        "CURRVAL",
        "CALL",
        "PG_NOTIFY",
        "GET_LOCK",
        "RELEASE_LOCK",
        "LAST_INSERT_ID",
        "LAST_INSERT_ROWID",
        "SET_CONFIG",
    ];
    if !matches!(command, Command::FetchAll | Command::FetchOptional) {
        return false;
    }
    let mut words = sql.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|word| !word.is_empty());
    let is_select = words.next().is_some_and(|word| ["SELECT", "WITH"].iter().any(|start| word.eq_ignore_ascii_case(start)));
    is_select && !words.any(|word| CHANGES.iter().any(|change| word.eq_ignore_ascii_case(change)) || is_advisory(word))
}

/// `pg_advisory_lock`, `pg_try_advisory_xact_lock`...
fn is_advisory(word: &str) -> bool {
    word.len() > 3 && word.is_char_boundary(3) && word[..3].eq_ignore_ascii_case("pg_") && word.to_ascii_lowercase().contains("advisory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions() {
        let is_question = |sql: &str| is_question(Command::FetchAll, sql);
        for sql in [
            "SELECT * FROM \"posts\"",
            "  select 1",
            "WITH recent AS (SELECT * FROM posts) SELECT * FROM recent",
            "SELECT \"updated_at\", `deleted` FROM posts",
            "SELECT * FROM posts /* the index */",
        ] {
            assert!(is_question(sql), "{sql}");
        }
        for sql in [
            "INSERT INTO posts (title) VALUES ('x') RETURNING id",
            "UPDATE posts SET x = 1 RETURNING id",
            "WITH gone AS (DELETE FROM posts RETURNING *) SELECT * FROM gone",
            "SELECT * FROM posts WHERE id = 1 FOR UPDATE",
            "SELECT * FROM posts LOCK IN SHARE MODE",
            "SELECT * INTO copy FROM posts",
            "SELECT nextval('posts_id_seq')",
            "SELECT pg_try_advisory_lock(1)",
            "PRAGMA foreign_keys = ON",
            "",
        ] {
            assert!(!is_question(sql), "{sql}");
        }
        assert!(!super::is_question(Command::Execute, "SELECT 1"));
    }
}
