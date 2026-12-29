//! Times, dates and durations: `2.days().ago()`, `today().all_month()`, `time_ago_in_words(time)`.
//!
//! ```
//! use noolara::support::time::*;
//!
//! assert!(2.days().ago() < now());
//! assert!(3.hours().from_now() > now());
//! assert_eq!(90.minutes().num_seconds(), 5400);
//! ```
//!
//! # Time zones
//!
//! A `DateTime<Utc>` is a point in time, and so is what the database keeps. What clocks show then
//! depends on where somebody is. The setting `time_zone = "Europe/Istanbul"` is for the whole app,
//! and requests can have one of their own:
//!
//! ```no_run
//! use noolara::prelude::*;
//! # #[derive(Clone)] struct User { time_zone: Tz }
//! # fn current_user(c: &Context) -> Option<User> { None }
//!
//! async fn before_action(c: &mut Context) -> Result<()> {
//!     if let Some(user) = current_user(c) {
//!         c.set_time_zone(user.time_zone.name());
//!     }
//!     Ok(())
//! }
//! ```
//!
//! It goes for all that people see and type: `l(post.published_at)` and the fields of forms in
//! templates, parameters without a zone (`2026-12-24T09:00`) when they become fields of records,
//! [`today`] and [the calendar](TimeExt). Jobs have the zone of whoever has enqueued them, as they
//! have the language. [`zone`] tells which one it is, and [`with_zone`] is for another one.

mod calendar;
mod clock;
mod pieces;
mod zone;

pub use calendar::*;
pub use chrono_tz::Tz;
pub use clock::now;
pub(crate) use clock::{Clock, instant};
pub(crate) use pieces::{PIECES, Pieces};
pub use zone::*;

use super::current;
use crate::i18n::I18n;
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};

/// Numeric duration constructors: `5.minutes()`, `2.weeks()`.
pub trait NumericDuration {
    fn seconds(self) -> Duration;
    fn minutes(self) -> Duration;
    fn hours(self) -> Duration;
    fn days(self) -> Duration;
    fn weeks(self) -> Duration;
    /// Thirty days, matching ActiveSupport's approximation for durations.
    fn months(self) -> Duration;
    /// 365.2425 days.
    fn years(self) -> Duration;

    fn second(self) -> Duration
    where
        Self: Sized,
    {
        self.seconds()
    }
    fn minute(self) -> Duration
    where
        Self: Sized,
    {
        self.minutes()
    }
    fn hour(self) -> Duration
    where
        Self: Sized,
    {
        self.hours()
    }
    fn day(self) -> Duration
    where
        Self: Sized,
    {
        self.days()
    }
    fn week(self) -> Duration
    where
        Self: Sized,
    {
        self.weeks()
    }
}

macro_rules! impl_numeric_duration {
    ($($t:ty),*) => {$(
        impl NumericDuration for $t {
            fn seconds(self) -> Duration { Duration::seconds(self as i64) }
            fn minutes(self) -> Duration { Duration::minutes(self as i64) }
            fn hours(self) -> Duration { Duration::hours(self as i64) }
            fn days(self) -> Duration { Duration::days(self as i64) }
            fn weeks(self) -> Duration { Duration::weeks(self as i64) }
            fn months(self) -> Duration { Duration::days(30 * self as i64) }
            fn years(self) -> Duration { Duration::seconds((31_556_952.0 * self as f64) as i64) }
        }
    )*};
}
impl_numeric_duration!(i32, i64, u32, u64, usize);

/// `duration.ago()`, `duration.from_now()`, `duration.since(t)`.
pub trait DurationExt {
    fn ago(&self) -> DateTime<Utc>;
    fn from_now(&self) -> DateTime<Utc>;
    fn since(&self, time: DateTime<Utc>) -> DateTime<Utc>;
    fn before(&self, time: DateTime<Utc>) -> DateTime<Utc>;
    /// Convert to a `std::time::Duration` (negative durations become zero).
    fn to_std_duration(&self) -> std::time::Duration;
}

impl DurationExt for Duration {
    fn ago(&self) -> DateTime<Utc> {
        now() - *self
    }
    fn from_now(&self) -> DateTime<Utc> {
        now() + *self
    }
    fn since(&self, time: DateTime<Utc>) -> DateTime<Utc> {
        time + *self
    }
    fn before(&self, time: DateTime<Utc>) -> DateTime<Utc> {
        time - *self
    }
    fn to_std_duration(&self) -> std::time::Duration {
        self.to_std().unwrap_or_default()
    }
}

/// Format used for persisted timestamps: sortable, timezone-explicit ISO-8601.
pub const DB_TIMESTAMP_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.6fZ";

/// Serialize a timestamp for storage.
pub fn format_db_timestamp(t: &DateTime<Utc>) -> String {
    t.format(DB_TIMESTAMP_FORMAT).to_string()
}

/// Read a time as databases write it. Unlike [`parse`], it takes one without a zone for UTC.
pub fn parse_timestamp(s: &str) -> Option<DateTime<Utc>> {
    Written::parse(s).map(Written::in_utc)
}

/// Roughly how far apart two times are, in the language of the current request or job
/// (`distance_of_time_in_words`): `"about 2 hours"`.
pub fn distance_of_time_in_words(from: DateTime<Utc>, to: DateTime<Utc>) -> String {
    let (i18n, locale) = current::translations();
    i18n.distance_of_time_in_words(&locale, from, to, false)
}

/// `time_ago_in_words(3.minutes().ago())` -> `"3 minutes"`.
pub fn time_ago_in_words(time: DateTime<Utc>) -> String {
    distance_of_time_in_words(time, now())
}

/// The translation for a distance, and the number in it.
fn distance(from: DateTime<Utc>, to: DateTime<Utc>, include_seconds: bool) -> (&'static str, i64) {
    const YEAR: i64 = 525_600;
    let (from, to) = (from.min(to), from.max(to));
    let seconds = (to - from).num_seconds();
    let rounded = |unit: i64| (seconds + unit * 30) / (unit * 60);
    let minutes = rounded(1);
    match minutes {
        0 | 1 if include_seconds => match seconds {
            0..=4 => ("less_than_x_seconds", 5),
            5..=9 => ("less_than_x_seconds", 10),
            10..=19 => ("less_than_x_seconds", 20),
            20..=39 => ("half_a_minute", 1),
            40..=59 => ("less_than_x_minutes", 1),
            _ => ("x_minutes", 1),
        },
        0 => ("less_than_x_minutes", 1),
        1..=44 => ("x_minutes", minutes),
        45..=89 => ("about_x_hours", 1),
        90..=1439 => ("about_x_hours", rounded(60)),
        1440..=2519 => ("x_days", 1),
        2520..=43199 => ("x_days", rounded(1440)),
        43200..=86399 => ("about_x_months", rounded(43200)),
        86400..YEAR => ("x_months", rounded(43200)),
        _ => {
            // Years are 365 days here, so leap days don't count.
            let first = from.year() + i32::from(from.month() >= 3);
            let last = to.year() - i32::from(to.month() < 3);
            let leap_days = (first..=last).filter(|year| NaiveDate::from_ymd_opt(*year, 2, 29).is_some()).count();
            let minutes = minutes - leap_days as i64 * 1440;
            let years = minutes / YEAR;
            match minutes % YEAR {
                rest if rest < YEAR / 4 => ("about_x_years", years),
                rest if rest < YEAR * 3 / 4 => ("over_x_years", years),
                _ => ("almost_x_years", years + 1),
            }
        }
    }
}

impl I18n {
    /// Roughly how far apart two times are, optionally also below a minute.
    pub fn distance_of_time_in_words(&self, locale: &str, from: DateTime<Utc>, to: DateTime<Utc>, include_seconds: bool) -> String {
        let (key, count) = distance(from, to, include_seconds);
        self.t(locale, &format!("datetime.distance_in_words.{key}"), &[("count", &count.to_string())])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ymd(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 0, 0, 0).unwrap()
    }

    #[test]
    fn durations() {
        assert_eq!(90.seconds(), 1.minutes() + 30.seconds());
        assert_eq!(1.week(), 7.days());
        let t = ymd(2024, 2, 10);
        assert_eq!(2.days().since(t), ymd(2024, 2, 12));
    }

    #[test]
    fn words() {
        let base = ymd(2023, 1, 1);
        let distances = [
            (10.seconds(), "less than a minute"),
            (30.seconds(), "1 minute"),
            (3.minutes(), "3 minutes"),
            (50.minutes(), "about 1 hour"),
            (5.hours(), "about 5 hours"),
            (30.hours(), "1 day"),
            (3.days(), "3 days"),
            (40.days(), "about 1 month"),
            (59.days(), "about 2 months"),
            (100.days(), "3 months"),
            (365.days(), "about 1 year"),
            (500.days(), "over 1 year"),
            (700.days(), "almost 2 years"),
            (1461.days(), "about 4 years"),
        ];
        for (distance, words) in distances {
            assert_eq!(distance_of_time_in_words(base, base + distance), words);
            assert_eq!(distance_of_time_in_words(base + distance, base), words);
        }
        let i18n = I18n::new("en");
        let precisely = |seconds: i64, locale| i18n.distance_of_time_in_words(locale, base, base + seconds.seconds(), true);
        assert_eq!((precisely(7, "en"), precisely(25, "tr")), ("less than 10 seconds".into(), "yarım dakika".into()));
        assert_eq!(precisely(7200, "tr"), "2 saat civarı");
    }

    #[test]
    fn parsing() {
        let t = ymd(2024, 5, 6) + 7.hours();
        assert_eq!(parse_timestamp(&format_db_timestamp(&t)), Some(t));
        assert_eq!(parse_timestamp("2024-05-06 07:00:00"), Some(t));
        assert_eq!(parse_timestamp("2024-05-06"), Some(ymd(2024, 5, 6)));
        assert_eq!(parse_timestamp("nope"), None);
    }
}
