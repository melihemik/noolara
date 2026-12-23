//! What time it is, also for tests that don't want to wait.

use crate::support::current;
use chrono::{DateTime, Duration, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

/// The current time (`Time.current`), in microseconds as the databases store it. In tests it's
/// that of [`TestClient::travel_to`](crate::testing::TestClient::travel_to), unlike `Utc::now()`.
pub fn now() -> DateTime<Utc> {
    travelled().map_or_else(|| in_microseconds(Utc::now()), |(time, _)| time)
}

/// The same for measuring how long something has been kept.
pub(crate) fn instant() -> Instant {
    travelled().map_or_else(Instant::now, |(_, instant)| instant)
}

fn in_microseconds(time: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(time.timestamp_micros()).unwrap_or(time)
}

/// Whether any test of this process has travelled. Others needn't look for the clock of their app.
static IS_USED: AtomicBool = AtomicBool::new(false);

fn travelled() -> Option<(DateTime<Utc>, Instant)> {
    if !IS_USED.load(Ordering::Relaxed) {
        return None;
    }
    let app = current::app().or_else(current::app_of_test)?;
    *app.clock().lock()
}

/// The clock of an app, which tests can set. It stands still from then on.
#[derive(Default)]
pub(crate) struct Clock(Mutex<Option<(DateTime<Utc>, Instant)>>);

impl Clock {
    fn lock(&self) -> MutexGuard<'_, Option<(DateTime<Utc>, Instant)>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn now(&self) -> DateTime<Utc> {
        self.lock().map_or_else(|| in_microseconds(Utc::now()), |(time, _)| time)
    }

    pub fn set(&self, time: DateTime<Utc>) {
        let time = in_microseconds(time);
        let mut clock = self.lock();
        let (now, instant) = clock.unwrap_or_else(|| (Utc::now(), Instant::now()));
        let distance = (time - now).abs().to_std().unwrap_or_default();
        // The past ends when the computer was started.
        let instant = if time < now { instant.checked_sub(distance) } else { instant.checked_add(distance) }.unwrap_or(instant);
        *clock = Some((time, instant));
        IS_USED.store(true, Ordering::Relaxed);
    }

    pub fn advance(&self, distance: Duration) {
        self.set(self.now() + distance);
    }

    pub fn reset(&self) {
        *self.lock() = None;
    }
}
