//! Days, weeks, months, quarters and years.

use super::{local, local_in, now, zone};
use chrono::{DateTime, Datelike, Duration, Months, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use std::ops::RangeInclusive;

/// Today's date in the current time zone (`Date.current`).
pub fn today() -> NaiveDate {
    now().to_date()
}

/// `Date.yesterday`
pub fn yesterday() -> NaiveDate {
    today().plus_days(-1)
}

/// `Date.tomorrow`
pub fn tomorrow() -> NaiveDate {
    today().plus_days(1)
}

/// The databases keep times in microseconds.
const TICK: Duration = Duration::microseconds(1);

/// The calendar around a time or date: `time.beginning_of_day()`, `date.all_month()`,
/// `time.plus_months(1)`. Days begin when they do in the current [time zone](super::zone).
///
/// ```
/// use noolara::prelude::*;
/// use noolara::support::time;
///
/// # #[derive(Model, Clone, Default)] struct Order { id: Id, created_at: DateTime<Utc> }
/// # impl Model for Order {}
/// // SELECT * FROM orders WHERE created_at BETWEEN ...
/// let of_today = Order::query().where_range("created_at", today().all_day());
///
/// let date = NaiveDate::from_ymd_opt(2024, 1, 31).unwrap();
/// assert_eq!(date.plus_months(1).to_string(), "2024-02-29");
/// assert_eq!(date.beginning_of_week().to_string(), "2024-01-29");
///
/// time::in_zone(Tz::America__New_York, || {
///     let evening = "2024-03-09T23:30:00Z".parse::<DateTime<Utc>>().unwrap();
///     assert_eq!(evening.beginning_of_day().to_rfc3339(), "2024-03-09T05:00:00+00:00");
///     // The same time on the clock, which is an hour less because it's summer from then on.
///     assert_eq!(evening.plus_days(1) - evening, 23.hours());
/// });
/// ```
pub trait TimeExt: Sized + Copy {
    /// The day, as the calendars of the current time zone show it.
    fn to_date(&self) -> NaiveDate;

    /// The same time of another day.
    fn on(&self, date: NaiveDate) -> Self;

    /// The first moment of a day, or for dates the day itself.
    #[doc(hidden)]
    fn first_of(date: NaiveDate) -> Self;

    /// The last one.
    #[doc(hidden)]
    fn last_of(date: NaiveDate) -> Self;

    fn is_past(&self) -> bool;
    fn is_future(&self) -> bool;

    fn is_today(&self) -> bool {
        self.to_date() == today()
    }
    fn is_yesterday(&self) -> bool {
        self.to_date() == yesterday()
    }
    fn is_tomorrow(&self) -> bool {
        self.to_date() == tomorrow()
    }
    fn is_on_weekend(&self) -> bool {
        self.to_date().weekday().num_days_from_monday() >= 5
    }

    /// What the clocks of the current time zone show then (`time.in_time_zone`), or when the day
    /// begins. For another zone, there is `time.with_timezone(&Tz::Asia__Tokyo)`.
    fn in_time_zone(&self) -> DateTime<Tz>;

    /// Usually at midnight. In some places clocks are set forward at that time.
    fn beginning_of_day(&self) -> DateTime<Utc> {
        DateTime::first_of(self.to_date())
    }
    fn end_of_day(&self) -> DateTime<Utc> {
        DateTime::last_of(self.to_date())
    }
    /// For [`where_range`](crate::record::Query::where_range), as the others.
    fn all_day(&self) -> RangeInclusive<DateTime<Utc>> {
        self.beginning_of_day()..=self.end_of_day()
    }

    /// Weeks begin on Monday.
    fn beginning_of_week(&self) -> Self {
        Self::first_of(week(self.to_date()))
    }
    fn end_of_week(&self) -> Self {
        Self::last_of(week(self.to_date()) + Duration::days(6))
    }
    fn all_week(&self) -> RangeInclusive<Self> {
        self.beginning_of_week()..=self.end_of_week()
    }

    fn beginning_of_month(&self) -> Self {
        Self::first_of(months(self.to_date(), 1))
    }
    fn end_of_month(&self) -> Self {
        Self::last_of(last_of_months(self.to_date(), 1))
    }
    fn all_month(&self) -> RangeInclusive<Self> {
        self.beginning_of_month()..=self.end_of_month()
    }

    fn beginning_of_quarter(&self) -> Self {
        Self::first_of(months(self.to_date(), 3))
    }
    fn end_of_quarter(&self) -> Self {
        Self::last_of(last_of_months(self.to_date(), 3))
    }
    fn all_quarter(&self) -> RangeInclusive<Self> {
        self.beginning_of_quarter()..=self.end_of_quarter()
    }

    fn beginning_of_year(&self) -> Self {
        Self::first_of(months(self.to_date(), 12))
    }
    fn end_of_year(&self) -> Self {
        Self::last_of(last_of_months(self.to_date(), 12))
    }
    fn all_year(&self) -> RangeInclusive<Self> {
        self.beginning_of_year()..=self.end_of_year()
    }

    /// The same time some days later, or earlier. `time + 1.day()` is 24 hours later instead.
    fn plus_days(&self, days: i64) -> Self {
        self.on(self.to_date().checked_add_signed(Duration::days(days)).unwrap_or(self.to_date()))
    }

    /// The same time and day some months later, or earlier. If the month is too short, it's the
    /// last day.
    fn plus_months(&self, months: i32) -> Self {
        let (date, count) = (self.to_date(), Months::new(months.unsigned_abs()));
        let found = if months < 0 { date.checked_sub_months(count) } else { date.checked_add_months(count) };
        self.on(found.unwrap_or(date))
    }

    fn plus_years(&self, years: i32) -> Self {
        self.plus_months(years.saturating_mul(12))
    }
}

/// Monday of this week.
fn week(date: NaiveDate) -> NaiveDate {
    date - Duration::days(date.weekday().num_days_from_monday() as i64)
}

/// The first day of a period with this many months.
fn months(date: NaiveDate, count: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month0() / count * count + 1, 1).unwrap_or(date)
}

/// The last one.
fn last_of_months(date: NaiveDate, count: u32) -> NaiveDate {
    months(date, count).checked_add_months(Months::new(count)).and_then(|next| next.pred_opt()).unwrap_or(date)
}

impl TimeExt for DateTime<Utc> {
    fn to_date(&self) -> NaiveDate {
        self.in_time_zone().date_naive()
    }
    fn on(&self, date: NaiveDate) -> Self {
        local(date.and_time(self.in_time_zone().time()))
    }
    fn first_of(date: NaiveDate) -> Self {
        local(date.and_time(NaiveTime::MIN))
    }
    fn last_of(date: NaiveDate) -> Self {
        date.succ_opt().map_or(DateTime::<Utc>::MAX_UTC, Self::first_of) - TICK
    }
    fn is_past(&self) -> bool {
        *self < now()
    }
    fn is_future(&self) -> bool {
        *self > now()
    }
    fn in_time_zone(&self) -> DateTime<Tz> {
        self.with_timezone(&zone())
    }
}

impl TimeExt for NaiveDate {
    fn to_date(&self) -> NaiveDate {
        *self
    }
    fn on(&self, date: NaiveDate) -> Self {
        date
    }
    fn first_of(date: NaiveDate) -> Self {
        date
    }
    fn last_of(date: NaiveDate) -> Self {
        date
    }
    fn is_past(&self) -> bool {
        *self < today()
    }
    fn is_future(&self) -> bool {
        *self > today()
    }
    fn in_time_zone(&self) -> DateTime<Tz> {
        local_in(zone(), self.and_time(NaiveTime::MIN))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NumericDuration, in_zone};
    use super::*;

    #[test]
    fn periods() {
        let time = "2024-02-10T21:30:00.5Z".parse::<DateTime<Utc>>().unwrap();
        let shown =
            |range: RangeInclusive<DateTime<Utc>>| [range.start(), range.end()].map(|time| time.format("%m-%d %H:%M:%S%.f").to_string());
        assert_eq!(shown(time.all_day()), ["02-10 00:00:00", "02-10 23:59:59.999999"]);
        assert_eq!(shown(time.all_week()), ["02-05 00:00:00", "02-11 23:59:59.999999"]);
        assert_eq!(shown(time.all_month()), ["02-01 00:00:00", "02-29 23:59:59.999999"]);
        assert_eq!(shown(time.all_quarter()), ["01-01 00:00:00", "03-31 23:59:59.999999"]);
        assert_eq!(shown(time.all_year()), ["01-01 00:00:00", "12-31 23:59:59.999999"]);
        let date = time.to_date();
        assert_eq!(date.all_quarter(), date.plus_days(-40)..=NaiveDate::from_ymd_opt(2024, 3, 31).unwrap());
        assert_eq!((date.beginning_of_year().to_string(), date.end_of_year().to_string()), ("2024-01-01".into(), "2024-12-31".into()));
        assert!(date.is_on_weekend() && date.is_past() && !date.is_today() && !time.is_future());
        // It's the 11th already, and so a day of another week in Kiritimati, where it's 14 hours later.
        in_zone(Tz::Pacific__Kiritimati, || {
            assert_eq!(shown(time.all_day()), ["02-10 10:00:00", "02-11 09:59:59.999999"]);
            assert_eq!(shown((time + 1.day()).all_week()), ["02-11 10:00:00", "02-18 09:59:59.999999"]);
            assert_eq!(date.all_day(), (time - 1.day()).all_day());
        });
    }

    #[test]
    fn steps() {
        let time = "2024-01-31T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let shown = |time: DateTime<Utc>| time.format("%Y-%m-%d %H:%M").to_string();
        assert_eq!(shown(time.plus_months(1)), "2024-02-29 12:00");
        assert_eq!(shown(time.plus_months(-2)), "2023-11-30 12:00");
        assert_eq!(shown(time.plus_years(-1)), "2023-01-31 12:00");
        assert_eq!(shown(time.plus_days(30)), "2024-03-01 12:00");
        in_zone(Tz::Europe__Berlin, || {
            assert_eq!(shown(time.plus_months(6)), "2024-07-31 11:00", "it's summer");
            // Clocks are set back on this day, which has 25 hours.
            let day = NaiveDate::from_ymd_opt(2024, 10, 27).unwrap();
            assert_eq!(day.end_of_day() - day.beginning_of_day(), 25.hours() - TICK);
        });
        assert!(today().is_today() && yesterday().is_yesterday() && tomorrow().is_tomorrow());
        assert!(now().is_today() && (now() - 1.minute()).is_past() && (now() + 1.minute()).is_future());
        assert_eq!(NaiveDate::MAX.plus_months(1), NaiveDate::MAX);
    }
}
