//! When recurring jobs run: `every day at 5am` or, as in a crontab, `0 5 * * *`.

use chrono::{DateTime, Datelike, Duration, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Timelike};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Schedule {
    /// At all multiples of this many seconds since 1970.
    Every(i64),
    /// Whenever one of them matches.
    At(Vec<Cron>),
}

const DAYS: [&str; 7] = ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];
const MONTHS: [&str; 12] =
    ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

impl Schedule {
    pub fn parse(text: &str) -> Result<Schedule, String> {
        let words = text.to_lowercase().replace(',', " , ");
        let words: Vec<&str> = words.split_whitespace().collect();
        let cron = |line: &str| Cron::parse(line).map(|cron| Schedule::At(vec![cron]));
        let schedule = match words.as_slice() {
            ["@hourly" | "hourly"] => cron("0 * * * *"),
            ["@daily" | "@midnight" | "daily"] => cron("0 0 * * *"),
            ["@weekly" | "weekly"] => cron("0 0 * * 0"),
            ["@monthly" | "monthly"] => cron("0 0 1 * *"),
            ["@yearly" | "@annually" | "yearly"] => cron("0 0 1 1 *"),
            [first, ..] if first.starts_with(|c: char| c.is_ascii_digit() || c == '*') => cron(&text.to_lowercase()),
            words => english(words),
        };
        schedule.map_err(|problem| {
            format!("{text:?} is no schedule: {problem}. Try \"every 10 minutes\", \"every monday at 9:30\" or \"0 5 * * *\"")
        })
    }

    /// The first time after this one.
    pub fn after<Z: TimeZone>(&self, time: &DateTime<Z>) -> Option<DateTime<Z>> {
        match self {
            Schedule::Every(seconds) => {
                let next = (time.timestamp().div_euclid(*seconds) + 1) * seconds;
                time.timezone().timestamp_opt(next, 0).single()
            }
            Schedule::At(crons) => crons.iter().filter_map(|cron| cron.after(time)).min(),
        }
    }
}

/// `every day at 5am`, `at 5am every day`, `every monday and friday at 9:30 and 17:00`.
fn english(words: &[&str]) -> Result<Schedule, String> {
    let words: Vec<&str> = words.iter().copied().filter(|word| ![",", "and", "on", "the"].contains(word)).collect();
    let every = words.iter().position(|word| *word == "every").ok_or("it doesn't say \"every\"")?;
    if !["every", "at"].contains(&words[0]) {
        return Err("it doesn't begin with \"every\" or \"at\"".into());
    }
    let (days, times) = match words.iter().position(|word| *word == "at") {
        None => (&words[every + 1..], &words[..0]),
        Some(at) if at < every => (&words[every + 1..], &words[at + 1..every]),
        Some(at) => (&words[every + 1..at], &words[at + 1..]),
    };

    let (count, unit) = match days {
        [count, unit] if count.parse::<i64>().is_ok() => (count.parse::<i64>().unwrap_or(1), unit.trim_end_matches('s')),
        [unit] => (1, *unit),
        _ => (1, ""),
    };
    let seconds = match unit {
        "second" => 1,
        "minute" => 60,
        "hour" => 3600,
        "day" if count > 1 && times.is_empty() => 86_400,
        _ => 0,
    };
    if seconds > 0 && times.is_empty() {
        if count < 1 {
            return Err("it has to be at least one".into());
        }
        return Ok(Schedule::Every(count * seconds));
    }
    if let ("hour", 1, ["minute", minute]) = (unit, count, times) {
        return Ok(Schedule::At(vec![Cron::parse(&format!("{minute} * * * *"))?]));
    }

    let days: Vec<String> = match days {
        ["day"] => vec!["* * *".into()],
        ["weekday"] => vec!["* * 1-5".into()],
        ["weekend"] => vec!["* * 0,6".into()],
        ["week"] => vec!["* * 1".into()],
        ["month"] => vec!["1 * *".into()],
        ["year"] => vec!["1 1 *".into()],
        days => days.iter().map(|day| name(day.trim_end_matches('s'), &DAYS).map(|day| format!("* * {day}"))).collect::<Result<_, _>>()?,
    };
    if days.is_empty() {
        return Err("it doesn't say which days".into());
    }
    let times = if times.is_empty() { &["midnight"][..] } else { times };
    let mut crons = Vec::new();
    for time in clock_times(times)? {
        for day in &days {
            crons.push(Cron::parse(&format!("{} {} {day}", time.minute(), time.hour()))?);
        }
    }
    Ok(Schedule::At(crons))
}

/// `5am`, `5:30 pm`, `17:00`, `noon`.
fn clock_times(words: &[&str]) -> Result<Vec<NaiveTime>, String> {
    let mut times = Vec::new();
    let mut words = words.iter().peekable();
    while let Some(word) = words.next() {
        let mut word = word.to_string();
        if let Some(half) = words.next_if(|next| ["am", "pm"].contains(next)) {
            word.push_str(half);
        }
        let (clock, half) = match (word.strip_suffix("am"), word.strip_suffix("pm")) {
            (Some(clock), _) => (clock, Some(0)),
            (_, Some(clock)) => (clock, Some(12)),
            _ => (word.as_str(), None),
        };
        let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
        let time = match (word.as_str(), hour.parse::<u32>(), minute.parse::<u32>()) {
            ("noon", ..) => NaiveTime::from_hms_opt(12, 0, 0),
            ("midnight", ..) => NaiveTime::from_hms_opt(0, 0, 0),
            (_, Ok(hour), Ok(minute)) => match half {
                Some(half) if (1..=12).contains(&hour) => NaiveTime::from_hms_opt(hour % 12 + half, minute, 0),
                Some(_) => None,
                None if clock.contains(':') => NaiveTime::from_hms_opt(hour, minute, 0),
                None => None,
            },
            _ => None,
        };
        times.push(time.ok_or_else(|| format!("{word:?} is no time"))?);
    }
    Ok(times)
}

/// A line of a crontab: minute, hour, day of the month, month and day of the week. Each is a set
/// of numbers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// If both the day of the month and that of the week are restricted, one of them is enough.
    either_day: bool,
}

impl Cron {
    fn parse(line: &str) -> Result<Cron, String> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [minutes, hours, days, months, weekdays] = fields.as_slice() else {
            return Err(format!("it has {} of 5 fields", fields.len()));
        };
        let seventh_is_sunday = |set: u64| if set & 1 << 7 != 0 { set & !(1 << 7) | 1 } else { set };
        Ok(Cron {
            minutes: set(minutes, 0, 59, &[])?,
            hours: set(hours, 0, 23, &[])?,
            days: set(days, 1, 31, &[])?,
            months: set(months, 1, 12, &MONTHS)?,
            weekdays: seventh_is_sunday(set(weekdays, 0, 7, &DAYS)?),
            either_day: !days.starts_with('*') && !weekdays.starts_with('*'),
        })
    }

    fn is_on(&self, date: NaiveDate) -> bool {
        let day = self.days & 1 << date.day() != 0;
        let weekday = self.weekdays & 1 << date.weekday().num_days_from_sunday() != 0;
        if self.either_day { day || weekday } else { day && weekday }
    }

    fn after<Z: TimeZone>(&self, time: &DateTime<Z>) -> Option<DateTime<Z>> {
        let zone = time.timezone();
        let mut next = minute_after(time.naive_local());
        // Some days are rare, such as February 29, and some don't exist.
        let end = next.checked_add_months(Months::new(12 * 8 + 1))?;
        while next < end {
            let date = next.date();
            next = if self.months & 1 << date.month() == 0 {
                NaiveDate::from_ymd_opt(date.year(), date.month(), 1)?.checked_add_months(Months::new(1))?.into()
            } else if !self.is_on(date) {
                date.succ_opt()?.into()
            } else if self.hours & 1 << next.hour() == 0 {
                next.with_minute(0)? + Duration::hours(1)
            } else if self.minutes & 1 << next.minute() == 0 {
                minute_after(next)
            } else {
                // When clocks are set forward some times are left out: then it's an hour later.
                let found = zone.from_local_datetime(&next).earliest();
                let found = found.or_else(|| zone.from_local_datetime(&(next + Duration::hours(1))).earliest());
                match found.filter(|found| found > time) {
                    Some(found) => return Some(found),
                    None => minute_after(next),
                }
            };
        }
        None
    }
}

fn minute_after(time: NaiveDateTime) -> NaiveDateTime {
    time.with_second(0).and_then(|time| time.with_nanosecond(0)).unwrap_or(time) + Duration::minutes(1)
}

/// `*/15`, `1,3-5` or `mon-fri`, as bits.
fn set(field: &str, min: u32, max: u32, names: &[&str]) -> Result<u64, String> {
    let number = |text: &str| match text.parse::<u32>() {
        Ok(number) if (min..=max).contains(&number) => Ok(number),
        Ok(number) => Err(format!("{number} is not between {min} and {max}")),
        Err(_) => name(text, names).map(|index| index + min),
    };
    let mut set = 0;
    for part in field.split(',') {
        let (range, step) = part.split_once('/').map_or((part, None), |(range, step)| (range, Some(step)));
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (min, max),
            Some((from, to)) => (number(from)?, number(to)?),
            None if step.is_some() => (number(range)?, max),
            None => (number(range)?, number(range)?),
        };
        let step = step.map_or(Ok(1), |step| step.parse::<usize>().ok().filter(|step| *step > 0).ok_or(format!("{step:?} is no step")))?;
        if from > to {
            return Err(format!("{range:?} is empty"));
        }
        (from..=to).step_by(step).for_each(|number| set |= 1 << number);
    }
    Ok(set)
}

/// The position of a day or month, which may be cut to three letters.
fn name(text: &str, names: &[&str]) -> Result<u32, String> {
    let found = names.iter().position(|name| *name == text || name[..3] == *text);
    found.map(|index| index as u32).ok_or_else(|| format!("{text:?} is unknown"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    /// The next times after Tuesday, 2026-12-22 10:20:30.
    fn next(schedule: &str, count: usize) -> String {
        let schedule = Schedule::parse(schedule).unwrap();
        let mut time = "2026-12-22T10:20:30Z".parse::<DateTime<Utc>>().unwrap();
        let next = (0..count).map(|_| {
            time = schedule.after(&time).unwrap();
            time.format("%m-%d %H:%M").to_string()
        });
        next.collect::<Vec<_>>().join(", ")
    }

    #[test]
    fn crontabs() {
        assert_eq!(next("0 5 * * *", 2), "12-23 05:00, 12-24 05:00");
        assert_eq!(next("*/20 9-10 * * *", 4), "12-22 10:40, 12-23 09:00, 12-23 09:20, 12-23 09:40");
        assert_eq!(next("30 8 * * mon-fri", 4), "12-23 08:30, 12-24 08:30, 12-25 08:30, 12-28 08:30");
        assert_eq!(next("0 0 1 jan,JUL *", 2), "01-01 00:00, 07-01 00:00");
        assert_eq!(next("0 0 13 * 5", 3), "12-25 00:00, 01-01 00:00, 01-08 00:00", "Fridays, and each 13th");
        assert_eq!(next("0 12 * * 7", 1), "12-27 12:00");
        assert_eq!(next("0 0 29 2 *", 2), "02-29 00:00, 02-29 00:00");
        assert_eq!(next("5/25 * * * *", 3), "12-22 10:30, 12-22 10:55, 12-22 11:05");
        assert_eq!(next("@weekly", 1), "12-27 00:00");
        assert_eq!(Schedule::parse("0 0 31 2 *").unwrap().after(&Utc::now()), None);
    }

    #[test]
    fn phrases() {
        assert_eq!(next("every minute", 2), "12-22 10:21, 12-22 10:22");
        assert_eq!(next("every 7 minutes", 2), next("Every 7 minutes", 2));
        assert_eq!(next("every 15 minutes", 3), "12-22 10:30, 12-22 10:45, 12-22 11:00");
        assert_eq!(next("every hour", 2), "12-22 11:00, 12-22 12:00");
        assert_eq!(next("every hour at minute 12", 2), "12-22 11:12, 12-22 12:12");
        assert_eq!(next("every 6 hours", 2), "12-22 12:00, 12-22 18:00");
        assert_eq!(next("every day at 5am", 1), "12-23 05:00");
        assert_eq!(next("at 5:30 pm every day", 1), "12-22 17:30");
        assert_eq!(next("every day at noon and midnight", 3), "12-22 12:00, 12-23 00:00, 12-23 12:00");
        assert_eq!(next("every day at 12am", 1), "12-23 00:00");
        assert_eq!(next("every monday, wednesday and friday at 9:30, 17:45", 3), "12-23 09:30, 12-23 17:45, 12-25 09:30");
        assert_eq!(next("every weekday at 08:00", 1), "12-23 08:00");
        assert_eq!(next("every tuesday", 1), "12-29 00:00");
        assert_eq!(next("every month", 1), "01-01 00:00");
        assert_eq!(next("daily", 1), "12-23 00:00");
        let (half, seconds) = (Schedule::parse("every 30 seconds").unwrap(), |t: DateTime<Utc>| t.format("%H:%M:%S").to_string());
        assert_eq!(seconds(half.after(&"2026-12-22T10:20:30Z".parse().unwrap()).unwrap()), "10:21:00");
    }

    #[test]
    fn mistakes() {
        for (text, problem) in [
            ("0 5 * *", "it has 4 of 5 fields"),
            ("61 * * * *", "61 is not between 0 and 59"),
            ("0 0 * * funday", "\"funday\" is unknown"),
            ("*/0 * * * *", "\"0\" is no step"),
            ("9-5 * * * *", "\"9-5\" is empty"),
            ("sometimes", "it doesn't say \"every\""),
            ("every day at 25:00", "\"25:00\" is no time"),
            ("every day at 13pm", "\"13pm\" is no time"),
            ("every day at 5", "\"5\" is no time"),
            ("every full moon", "\"full\" is unknown"),
            ("every 0 minutes", "it has to be at least one"),
            ("every", "it doesn't say which days"),
            ("maybe every day", "it doesn't begin with \"every\" or \"at\""),
        ] {
            let error = Schedule::parse(text).unwrap_err();
            assert!(error.starts_with(&format!("{text:?} is no schedule: {problem}")), "{text}: {error}");
        }
    }

    /// Clocks go from 02:00 to 03:00 on the last Sunday of March, and from 03:00 back to 02:00 on
    /// that of October.
    #[derive(Clone, Copy, Debug)]
    struct Berlin;
    impl TimeZone for Berlin {
        type Offset = chrono::FixedOffset;
        fn from_offset(_: &Self::Offset) -> Self {
            Berlin
        }
        fn offset_from_local_date(&self, local: &NaiveDate) -> chrono::LocalResult<Self::Offset> {
            self.offset_from_local_datetime(&local.and_time(NaiveTime::MIN))
        }
        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> chrono::LocalResult<Self::Offset> {
            let fits = |hours: i32| {
                let offset = chrono::FixedOffset::east_opt(hours * 3600).unwrap();
                (self.offset_from_utc_datetime(&(*local - Duration::hours(hours as i64))) == offset).then_some(offset)
            };
            match (fits(2), fits(1)) {
                (Some(a), Some(b)) => chrono::LocalResult::Ambiguous(a, b),
                (Some(a), None) | (None, Some(a)) => chrono::LocalResult::Single(a),
                (None, None) => chrono::LocalResult::None,
            }
        }
        fn offset_from_utc_date(&self, utc: &NaiveDate) -> Self::Offset {
            self.offset_from_utc_datetime(&utc.and_time(NaiveTime::MIN))
        }
        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> Self::Offset {
            let at = |month, day| NaiveDate::from_ymd_opt(2026, month, day).unwrap().and_hms_opt(1, 0, 0).unwrap();
            let is_summer = (at(3, 29)..at(10, 25)).contains(utc);
            chrono::FixedOffset::east_opt(if is_summer { 2 } else { 1 } * 3600).unwrap()
        }
    }

    #[test]
    fn when_clocks_change() {
        let schedule = Schedule::parse("30 2 * * *").unwrap();
        let run = |start: &str| {
            let mut time = start.parse::<DateTime<Utc>>().unwrap().with_timezone(&Berlin);
            let mut next = || {
                time = schedule.after(&time).unwrap();
                time.format("%d %H:%M %z").to_string()
            };
            [next(), next(), next()]
        };
        assert_eq!(run("2026-03-27T12:00:00Z"), ["28 02:30 +0100", "29 03:30 +0200", "30 02:30 +0200"]);
        assert_eq!(run("2026-10-23T12:00:00Z"), ["24 02:30 +0200", "25 02:30 +0200", "26 02:30 +0100"]);
    }
}
