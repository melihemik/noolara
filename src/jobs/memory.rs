//! Jobs in the memory of the process: for development, small apps and tests.

use super::queue::{Claimed, FailedJob, JobStats, NewJob, Outcome, Queues};
use crate::support::lock;
use crate::support::time::now;
use chrono::{DateTime, Utc};
use std::sync::{Mutex, MutexGuard};

/// More failed jobs than these aren't kept.
const MAX_FAILED: usize = 1000;

#[derive(Default)]
pub(super) struct Memory(Mutex<Jobs>);

#[derive(Default)]
struct Jobs {
    last_id: i64,
    entries: Vec<Entry>,
    finished: u64,
}

struct Entry {
    id: i64,
    job: NewJob,
    attempts: u32,
    progress: Option<String>,
    state: State,
}

#[derive(PartialEq)]
enum State {
    Waiting,
    Running,
    Failed { error: String, at: DateTime<Utc> },
}

impl Jobs {
    fn position(&self, id: i64) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// Whether enough jobs of the same kind are running.
    fn has_to_wait(&self, entry: &Entry) -> bool {
        entry.job.limit.as_ref().is_some_and(|(key, limit)| {
            let is_same = |other: &&Entry| other.state == State::Running && other.job.limit.as_ref().is_some_and(|(other, _)| other == key);
            self.entries.iter().filter(is_same).count() >= *limit as usize
        })
    }
}

impl Memory {
    fn lock(&self) -> MutexGuard<'_, Jobs> {
        lock(&self.0)
    }

    pub fn push(&self, jobs: Vec<NewJob>) {
        let mut all = self.lock();
        for job in jobs {
            all.last_id += 1;
            let id = all.last_id;
            all.entries.push(Entry { id, job, attempts: 0, progress: None, state: State::Waiting });
        }
    }

    pub fn claim(&self, queues: &Queues, limit: usize) -> Vec<Claimed> {
        let mut jobs = self.lock();
        let mut claimed = Vec::new();
        while claimed.len() < limit {
            let due = jobs.entries.iter().enumerate().filter(|(_, e)| e.state == State::Waiting && e.job.run_at <= now());
            let order = |(index, e): (usize, &Entry)| Some((queues.rank(&e.job.queue)?, e.job.priority, e.job.run_at, e.id, index));
            let Some((.., index)) = due.filter(|(_, entry)| !jobs.has_to_wait(entry)).filter_map(order).min() else { break };
            let entry = &mut jobs.entries[index];
            entry.state = State::Running;
            entry.attempts += 1;
            claimed.push(Claimed {
                id: entry.id,
                name: entry.job.name.clone(),
                queue: entry.job.queue.clone(),
                arguments: entry.job.arguments.clone(),
                region: entry.job.region.clone(),
                values: entry.job.values.clone(),
                attempt: entry.attempts,
                progress: entry.progress.clone(),
                was_lost: false,
                is_recurring: false,
            });
        }
        claimed
    }

    /// When there is something to do again.
    pub fn next_due(&self) -> Option<DateTime<Utc>> {
        self.lock().entries.iter().filter(|entry| entry.state == State::Waiting).map(|entry| entry.job.run_at).min()
    }

    pub fn finish(&self, id: i64, outcome: Outcome, progress: Option<String>) {
        let mut jobs = self.lock();
        let Some(index) = jobs.position(id) else { return };
        let entry = &mut jobs.entries[index];
        entry.progress = progress;
        entry.state = match outcome {
            Outcome::Done | Outcome::Discarded(_) => {
                jobs.entries.remove(index);
                jobs.finished += 1;
                return;
            }
            Outcome::Failed(error) => State::Failed { error, at: now() },
            Outcome::Retry { at, .. } => {
                entry.job.run_at = at;
                State::Waiting
            }
            Outcome::Interrupted => {
                entry.attempts -= 1;
                State::Waiting
            }
        };
        let is_failed = |entry: &Entry| matches!(entry.state, State::Failed { .. });
        if jobs.entries.iter().filter(|entry| is_failed(entry)).count() > MAX_FAILED
            && let Some(oldest) = jobs.entries.iter().position(is_failed)
        {
            jobs.entries.remove(oldest);
        }
    }

    pub fn stats(&self) -> JobStats {
        let jobs = self.lock();
        let mut stats = JobStats { finished: jobs.finished, ..Default::default() };
        for entry in &jobs.entries {
            *match entry.state {
                State::Waiting if entry.job.run_at <= now() => &mut stats.ready,
                State::Waiting => &mut stats.scheduled,
                State::Running => &mut stats.running,
                State::Failed { .. } => &mut stats.failed,
            } += 1;
        }
        stats
    }

    pub fn failed(&self) -> Vec<FailedJob> {
        let failed = |entry: &Entry| match &entry.state {
            State::Failed { error, at } => Some(FailedJob {
                id: entry.id,
                name: entry.job.name.clone(),
                queue: entry.job.queue.clone(),
                arguments: entry.job.arguments.clone(),
                attempts: entry.attempts,
                error: error.clone(),
                failed_at: *at,
            }),
            _ => None,
        };
        self.lock().entries.iter().rev().filter_map(failed).collect()
    }

    /// Try failed jobs again, or forget them.
    pub fn resolve_failed(&self, id: Option<i64>, again: bool) -> u64 {
        let mut jobs = self.lock();
        let is_meant = |entry: &Entry| matches!(entry.state, State::Failed { .. }) && id.is_none_or(|id| entry.id == id);
        let count = jobs.entries.iter().filter(|entry| is_meant(entry)).count();
        if again {
            for entry in jobs.entries.iter_mut().filter(|entry| is_meant(entry)) {
                (entry.state, entry.attempts, entry.job.run_at) = (State::Waiting, 0, now());
            }
        } else {
            jobs.entries.retain(|entry| !is_meant(entry));
        }
        count as u64
    }

    // For tests, which look at what is waiting instead of doing it.

    pub fn waiting(&self) -> Vec<NewJob> {
        self.lock().entries.iter().filter(|entry| entry.state == State::Waiting).map(|entry| entry.job.clone()).collect()
    }

    pub fn take_first(&self) -> Option<NewJob> {
        let mut jobs = self.lock();
        let index = jobs.entries.iter().position(|entry| entry.state == State::Waiting)?;
        Some(jobs.entries.remove(index).job)
    }

    pub fn clear(&self) {
        self.lock().entries.clear();
    }
}
