//! Jobs in the table `noolara_jobs`, shared by all processes (`Solid Queue`).
//!
//! A worker takes a job by writing its name into the row, and it renews the time next to it for
//! as long as it's working. If a worker vanishes that stops, and after a while others take over.

use super::queue::{Claimed, FailedJob, JobStats, NewJob, Outcome, Queues};
use crate::error::{Error, Result};
use crate::record::{ColumnType, Db, Dialect, FromRow, Migration, Query, Row, Schema, ToValue, Value};
use crate::support::current::Region;
use crate::support::time::{Tz, now};
use crate::values;
use chrono::Duration;
use std::sync::Arc;

const TABLE: &str = "noolara_jobs";

/// After this time without a sign of life, a job is up for grabs again.
const LEASE: Duration = Duration::minutes(5);
/// How often workers give one.
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(60);

fn jobs() -> Query<()> {
    Query::table(TABLE)
}

fn unfinished() -> Query<()> {
    jobs().where_null("finished_at").where_null("failed_at")
}

#[derive(Clone)]
pub(super) struct Database {
    pub db: Db,
    /// How long finished jobs are kept.
    pub keep_finished: Duration,
}

impl Database {
    /// If there is an open transaction, the jobs are a part of it.
    pub async fn push(&self, new: Vec<NewJob>) -> Result<()> {
        const COLUMNS: [&str; 13] = [
            "job_class",
            "queue",
            "priority",
            "arguments",
            "run_at",
            "locale",
            "time_zone",
            "current_values",
            "concurrency_key",
            "concurrency_limit",
            "occasion",
            "attempts",
            "created_at",
        ];
        let created_at = now();
        let is_recurring = new.iter().any(|job| job.occasion.is_some());
        let row = |job: NewJob| {
            let (key, limit) = job.limit.unzip();
            let (locale, zone) = job.region.map(|region| (region.locale, region.zone)).unzip();
            let who = values![locale, zone, job.values, key, limit, job.occasion, 0, created_at];
            [values![job.name, job.queue, job.priority, job.arguments, job.run_at], who].concat()
        };
        let rows: Vec<Vec<Value>> = new.into_iter().map(row).collect();
        match jobs().insert_rows(&self.db, &COLUMNS, &rows).await {
            // Another process was faster.
            Err(Error::RecordNotUnique(_)) if is_recurring => Ok(()),
            result => result,
        }
    }

    pub async fn claim(&self, worker: &str, queues: &Queues, limit: usize) -> Result<(Vec<Claimed>, bool)> {
        let (now, expired) = (now(), now() - LEASE);
        let mut due = unfinished().where_lte("run_at", now).filter("locked_at IS NULL OR locked_at < ?", [expired]).filter(
            "concurrency_key IS NULL OR concurrency_limit > (SELECT COUNT(*) FROM noolara_jobs busy \
                 WHERE busy.slot IS NOT NULL AND busy.concurrency_key = noolara_jobs.concurrency_key AND busy.id <> noolara_jobs.id)",
            (),
        );
        if !queues.0.is_empty() {
            let matches = |name: &String| match name.strip_suffix('*') {
                Some(prefix) => (format!("SUBSTR(queue, 1, {}) = ?", prefix.chars().count()), Value::from(prefix)),
                None => ("queue = ?".to_string(), Value::from(name.as_str())),
            };
            let (sql, params): (Vec<String>, Vec<Value>) = queues.0.iter().map(matches).unzip();
            let cases = sql.iter().enumerate().map(|(rank, sql)| format!("WHEN {sql} THEN {rank}")).collect::<Vec<_>>().join(" ");
            due = due.filter(&sql.join(" OR "), params.clone()).order_sql(&format!("CASE {cases} END"), params);
        }
        let columns = "id, job_class, queue, arguments, attempts, locale, time_zone, current_values, progress, locked_at, concurrency_key, \
                       concurrency_limit, occasion";
        let rows = due.order("priority, run_at, id").limit(limit as i64).select(columns).rows(&self.db).await?;
        let may_be_more = rows.len() == limit;
        let mut claimed = Vec::new();
        for row in rows {
            claimed.extend(self.take(worker, row).await?);
        }
        Ok((claimed, may_be_more))
    }

    /// None if another worker was faster.
    async fn take(&self, worker: &str, mut row: Row) -> Result<Option<Claimed>> {
        let (id, attempts): (i64, u32) = (row.take("id")?, row.take("attempts")?);
        let mine =
            unfinished().where_eq("id", id).where_eq("attempts", attempts).filter("locked_at IS NULL OR locked_at < ?", [now() - LEASE]);
        let mut changes = vec![("locked_at", now().to_value()), ("locked_by", worker.into()), ("attempts", (attempts as i64 + 1).into())];
        let taken = match row.take::<Option<String>>("concurrency_key")? {
            None => mine.update_all(&self.db, &changes).await? > 0,
            Some(key) => {
                // Only one job can have a slot, because there is a unique index.
                let mut taken = false;
                for slot in 1..=row.take::<Option<u32>>("concurrency_limit")?.unwrap_or(1) {
                    changes.push(("slot", format!("{key} {slot}").into()));
                    match mine.update_all(&self.db, &changes).await {
                        Err(Error::RecordNotUnique(_)) => changes.pop(),
                        result => {
                            taken = result? > 0;
                            break;
                        }
                    };
                }
                taken
            }
        };
        if !taken {
            return Ok(None);
        }
        let (locale, zone) = (row.take::<Option<String>>("locale")?, row.take::<Option<Tz>>("time_zone")?.unwrap_or_default());
        Ok(Some(Claimed {
            id,
            name: row.take("job_class")?,
            queue: row.take("queue")?,
            arguments: row.take("arguments")?,
            region: locale.map(|locale| Region { locale, zone }),
            values: row.take("current_values")?,
            attempt: attempts + 1,
            progress: row.take("progress")?,
            was_lost: !row.take::<Value>("locked_at")?.is_null(),
            is_recurring: !row.take::<Value>("occasion")?.is_null(),
        }))
    }

    pub async fn finish(&self, worker: &str, job: &Claimed, outcome: Outcome, progress: Option<String>) -> Result<()> {
        let mine = jobs().where_eq("id", job.id).where_eq("locked_by", worker);
        let mut changes = vec![("locked_at", Value::Null), ("locked_by", Value::Null), ("slot", Value::Null)];
        changes.push(("progress", progress.to_value()));
        let now = now().to_value();
        let found = match outcome {
            // Those that are recurring show other processes that they were done.
            Outcome::Done if self.keep_finished.is_zero() && !job.is_recurring => mine.delete_all(&self.db).await?,
            outcome => {
                match outcome {
                    Outcome::Done => changes.push(("finished_at", now)),
                    Outcome::Discarded(error) => changes.extend([("finished_at", now), ("last_error", error.into())]),
                    Outcome::Failed(error) => changes.extend([("failed_at", now), ("last_error", error.into())]),
                    Outcome::Retry { at, error } => changes.extend([("run_at", at.into()), ("last_error", error.into())]),
                    Outcome::Interrupted => changes.push(("attempts", (job.attempt as i64 - 1).into())),
                }
                mine.update_all(&self.db, &changes).await?
            }
        };
        if found == 0 {
            log::warn!("Another worker has taken over {} #{}", job.name, job.id);
        }
        Ok(())
    }

    /// Show that somebody is still working on the job.
    pub async fn keep(self, worker: Arc<str>, id: i64) {
        let mine = jobs().where_eq("id", id).where_eq("locked_by", &*worker);
        loop {
            tokio::time::sleep(HEARTBEAT).await;
            if let Err(e) = mine.update_all(&self.db, &[("locked_at", now().to_value())]).await {
                log::warn!("Others may take over job #{id}, because it can't be locked again: {e}");
            }
        }
    }

    pub async fn save_progress(&self, worker: &str, id: i64, progress: &str) -> Result<()> {
        let mine = jobs().where_eq("id", id).where_eq("locked_by", worker);
        mine.update_all(&self.db, &[("progress", progress.into()), ("locked_at", now().to_value())]).await.map(|_| ())
    }

    /// Leave what the worker hasn't finished to others.
    pub async fn release(&self, worker: &str) -> Result<u64> {
        let set = "locked_at = NULL, locked_by = NULL, slot = NULL, attempts = attempts - 1";
        jobs().where_eq("locked_by", worker).update_sql(&self.db, set, ()).await
    }

    pub async fn clear_finished(&self, all: bool) -> Result<u64> {
        // A bit longer, so that other processes know which recurring jobs were done.
        let keep = if all { Duration::zero() } else { self.keep_finished.max(Duration::hours(1)) };
        jobs().where_lte("finished_at", now() - keep).delete_all(&self.db).await
    }

    pub async fn stats(&self) -> Result<JobStats> {
        let states = [
            "locked_at IS NULL AND run_at <= ? AND finished_at IS NULL AND failed_at IS NULL",
            "locked_at IS NULL AND run_at > ? AND finished_at IS NULL AND failed_at IS NULL",
            "locked_at IS NOT NULL",
            "failed_at IS NOT NULL",
            "finished_at IS NOT NULL",
        ];
        let sums = states.map(|state| format!("COALESCE(SUM(CASE WHEN {state} THEN 1 ELSE 0 END), 0)")).join(", ");
        let row = self.db.fetch_one(&format!("SELECT {sums} FROM noolara_jobs"), &values![now(), now()]).await?;
        let (ready, scheduled, running, failed, finished) = FromRow::from_row(row)?;
        Ok(JobStats { ready, scheduled, running, failed, finished })
    }

    pub async fn failed(&self) -> Result<Vec<FailedJob>> {
        let rows = jobs().where_not_null("failed_at").order("failed_at DESC, id DESC").rows(&self.db).await?;
        let failed = |mut row: Row| {
            Ok(FailedJob {
                id: row.take("id")?,
                name: row.take("job_class")?,
                queue: row.take("queue")?,
                arguments: row.take("arguments")?,
                attempts: row.take("attempts")?,
                error: row.take::<Option<String>>("last_error")?.unwrap_or_default(),
                failed_at: row.take("failed_at")?,
            })
        };
        rows.into_iter().map(failed).collect()
    }

    pub async fn resolve_failed(&self, id: Option<i64>, again: bool) -> Result<u64> {
        let failed = jobs().where_not_null("failed_at").scope_some(id, |jobs, id| jobs.where_eq("id", id));
        if again {
            failed.update_all(&self.db, &[("failed_at", Value::Null), ("attempts", 0.into()), ("run_at", now().to_value())]).await
        } else {
            failed.delete_all(&self.db).await
        }
    }
}

struct CreateNoolaraJobs;

impl Migration for CreateNoolaraJobs {
    fn version(&self) -> &'static str {
        "00000000000002"
    }
    fn name(&self) -> &'static str {
        "CreateNoolaraJobs"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table(TABLE, |t| {
            t.string("job_class").not_null();
            t.string("queue").not_null().default("default");
            t.text("arguments").not_null();
            t.integer("attempts").not_null().default(0);
            t.text("last_error");
            t.datetime("run_at").not_null();
            t.datetime("locked_at");
            t.string("locked_by");
            t.datetime("finished_at");
            t.datetime("failed_at");
            t.datetime("created_at").not_null();
            t.index(&["run_at"], false);
        });
    }
}

/// Priorities, limits, recurring jobs and progress.
struct ExtendNoolaraJobs;

impl Migration for ExtendNoolaraJobs {
    fn version(&self) -> &'static str {
        "00000000000003"
    }
    fn name(&self) -> &'static str {
        "ExtendNoolaraJobs"
    }
    fn change(&self, s: &mut Schema) {
        s.change_table(TABLE, |t| {
            t.integer("priority").not_null().default(0);
            t.string("locale");
            t.string("time_zone");
            t.string("concurrency_key").index();
            t.integer("concurrency_limit");
            t.string("slot").unique();
            t.string("occasion").unique();
            t.text("progress");
            t.index(&["priority", "run_at"], false)
                .filter("finished_at IS NULL AND failed_at IS NULL")
                .name("index_noolara_jobs_unfinished");
            t.index(&["finished_at"], false);
        });
        s.up_only(|s| {
            s.only(Dialect::Postgres, |s| {
                // Times were texts in version 0.2.
                for column in ["run_at", "locked_at", "finished_at", "failed_at", "created_at"] {
                    s.change_column(TABLE, column, ColumnType::DateTime);
                }
            });
        });
    }
}

/// What the request that has enqueued a job knew.
struct AddCurrentValuesToNoolaraJobs;

impl Migration for AddCurrentValuesToNoolaraJobs {
    fn version(&self) -> &'static str {
        "00000000000009"
    }
    fn name(&self) -> &'static str {
        "AddCurrentValuesToNoolaraJobs"
    }
    fn change(&self, s: &mut Schema) {
        s.add_column(TABLE, "current_values", ColumnType::Text);
    }
}

/// The framework's migrations for the queue.
pub fn migrations() -> &'static [&'static dyn Migration] {
    static LIST: [&'static dyn Migration; 3] = [&CreateNoolaraJobs, &ExtendNoolaraJobs, &AddCurrentValuesToNoolaraJobs];
    &LIST
}
