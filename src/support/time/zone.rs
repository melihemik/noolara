//! What the clocks show where somebody is.

use super::TimeExt;
use crate::error::{Error, Result};
use crate::record::{FromValue, ListItem, ToValue, Value};
use crate::support::{current, similar};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Offset, TimeZone, Utc};
use chrono_tz::{GapInfo, OffsetComponents, TZ_VARIANTS, Tz};
use std::future::Future;

/// Two names for the same place. `Europe/Kyiv` was `Europe/Kiev`, for example.
const ALIASES: [&str; 71] = [
    "Africa/Asmera",
    "Africa/Timbuktu",
    "America/Argentina/ComodRivadavia",
    "America/Atka",
    "America/Buenos_Aires",
    "America/Catamarca",
    "America/Coral_Harbour",
    "America/Cordoba",
    "America/Ensenada",
    "America/Fort_Wayne",
    "America/Godthab",
    "America/Indianapolis",
    "America/Jujuy",
    "America/Knox_IN",
    "America/Louisville",
    "America/Mendoza",
    "America/Montreal",
    "America/Nipigon",
    "America/Pangnirtung",
    "America/Porto_Acre",
    "America/Rainy_River",
    "America/Rosario",
    "America/Santa_Isabel",
    "America/Shiprock",
    "America/Thunder_Bay",
    "America/Virgin",
    "America/Yellowknife",
    "Antarctica/South_Pole",
    "Asia/Ashkhabad",
    "Asia/Calcutta",
    "Asia/Choibalsan",
    "Asia/Chongqing",
    "Asia/Chungking",
    "Asia/Dacca",
    "Asia/Harbin",
    "Asia/Istanbul",
    "Asia/Kashgar",
    "Asia/Katmandu",
    "Asia/Macao",
    "Asia/Rangoon",
    "Asia/Saigon",
    "Asia/Tel_Aviv",
    "Asia/Thimbu",
    "Asia/Ujung_Pandang",
    "Asia/Ulan_Bator",
    "Atlantic/Faeroe",
    "Atlantic/Jan_Mayen",
    "Australia/ACT",
    "Australia/Canberra",
    "Australia/Currie",
    "Australia/LHI",
    "Australia/NSW",
    "Australia/North",
    "Australia/Queensland",
    "Australia/South",
    "Australia/Tasmania",
    "Australia/Victoria",
    "Australia/West",
    "Australia/Yancowinna",
    "Europe/Belfast",
    "Europe/Kiev",
    "Europe/Nicosia",
    "Europe/Tiraspol",
    "Europe/Uzhgorod",
    "Europe/Zaporozhye",
    "Pacific/Enderbury",
    "Pacific/Johnston",
    "Pacific/Ponape",
    "Pacific/Samoa",
    "Pacific/Truk",
    "Pacific/Yap",
];

/// Where people live, unlike `EST` or `Etc/GMT+5`.
const AREAS: [&str; 10] = ["Africa", "America", "Antarctica", "Arctic", "Asia", "Atlantic", "Australia", "Europe", "Indian", "Pacific"];

/// The time zone of the current request or job (`Time.zone`). It's that of
/// [`Context::set_time_zone`](crate::controller::Context::set_time_zone), or else the setting
/// `time_zone`, which is UTC if there is none.
pub fn zone() -> Tz {
    current::zone()
}

/// The zone with this name from the [IANA database](https://www.iana.org/time-zones), such as
/// `Europe/Istanbul`. Browsers have it in `Intl.DateTimeFormat().resolvedOptions().timeZone`.
///
/// ```
/// use noolara::support::time::find_zone;
///
/// assert!(find_zone("europe/istanbul").is_ok());
/// let problem = find_zone("Istanbul").unwrap_err();
/// assert_eq!(problem.to_string(), "there is no time zone \"Istanbul\", did you mean \"Europe/Istanbul\"?");
/// ```
pub fn find_zone(name: &str) -> Result<Tz> {
    let name = name.trim();
    let named = |name: &str| TZ_VARIANTS.iter().find(|zone| zone.name().eq_ignore_ascii_case(name)).copied();
    name.parse().ok().or_else(|| named(name)).ok_or_else(|| {
        let word = name.replace(' ', "_").to_lowercase();
        let names: Vec<String> = places().map(|zone| zone.name().to_lowercase()).collect();
        let city = names.iter().find(|name| name.rsplit('/').next() == Some(&word)).map(String::as_str);
        let meant = city.or_else(|| similar(&word, names.iter())).and_then(named);
        let hint = meant.map(|zone| format!(", did you mean {:?}?", zone.name())).unwrap_or_default();
        Error::msg(format!("there is no time zone {name:?}{hint}"))
    })
}

/// The zones that people may choose from, without old names, and UTC.
fn places() -> impl Iterator<Item = Tz> {
    let is_place = |zone: &Tz| {
        let area = zone.name().split_once('/').map(|(area, _)| area);
        area.is_some_and(|area| AREAS.contains(&area)) && ALIASES.binary_search(&zone.name()).is_err()
    };
    TZ_VARIANTS.iter().copied().filter(move |zone| *zone == Tz::UTC || is_place(zone))
}

/// All zones that people may choose from, from west to east, each with a text such as
/// `(GMT+03:00) Europe/Istanbul`. The offset is that without daylight saving time.
///
/// Templates have `time_zone_select` for this.
pub fn zones() -> Vec<(Tz, String)> {
    let now = Utc::now();
    let mut zones: Vec<_> = places().map(|zone| (zone.offset_from_utc_datetime(&now.naive_utc()).base_utc_offset(), zone)).collect();
    zones.sort_by_key(|(offset, zone)| (*offset, zone.name()));
    let text = |(offset, zone): (chrono::Duration, Tz)| {
        let minutes = offset.num_minutes();
        let sign = if minutes < 0 { '-' } else { '+' };
        let (hours, minutes) = (minutes.abs() / 60, minutes.abs() % 60);
        (zone, format!("(GMT{sign}{hours:02}:{minutes:02}) {}", zone.name().replace('_', " ")))
    };
    zones.into_iter().map(text).collect()
}

/// Run something with the clocks of another time zone (`Time.use_zone`), for example to write to
/// somebody who lives elsewhere.
///
/// ```
/// use noolara::prelude::*;
/// use noolara::support::time;
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
///
/// let noon = "2026-12-24T12:00:00Z".parse::<DateTime<Utc>>()?;
/// time::with_zone(Tz::Asia__Tokyo, async {
///     assert_eq!(noon.in_time_zone().to_string(), "2026-12-24 21:00:00 JST");
/// })
/// .await;
/// assert_eq!(time::zone(), Tz::UTC);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # }).unwrap();
/// ```
pub async fn with_zone<F: Future>(zone: Tz, work: F) -> F::Output {
    current::with_zone(zone, work).await
}

/// The same as [`with_zone`] for code that isn't async, such as the functions of a mailer.
///
/// ```
/// use noolara::prelude::*;
/// use noolara::support::time;
///
/// let opening = NaiveDate::from_ymd_opt(2026, 7, 1).unwrap();
/// let midnight = time::in_zone(Tz::Europe__Istanbul, || opening.beginning_of_day());
/// assert_eq!(midnight.to_rfc3339(), "2026-06-30T21:00:00+00:00");
/// ```
pub fn in_zone<T>(zone: Tz, work: impl FnOnce() -> T) -> T {
    current::in_zone(zone, work)
}

/// When the clocks of the current time zone show this (`Time.zone.local`).
///
/// Some times don't exist because clocks are set forward: then it's as much later as they skip.
/// Of times that clocks show twice, it's the first.
pub fn local(time: NaiveDateTime) -> DateTime<Utc> {
    local_in(zone(), time).to_utc()
}

pub(crate) fn local_in(zone: Tz, time: NaiveDateTime) -> DateTime<Tz> {
    zone.from_local_datetime(&time).earliest().unwrap_or_else(|| {
        let before = GapInfo::new(&time, &zone).and_then(|gap| gap.begin).map(|(_, offset)| offset.fix());
        let offset = before.unwrap_or_else(|| zone.offset_from_utc_datetime(&time).fix());
        zone.from_utc_datetime(&(time - offset))
    })
}

/// A time as somebody has typed it, on the clocks of the current time zone unless it says
/// otherwise (`Time.zone.parse`).
///
/// ```
/// use noolara::prelude::*;
/// use noolara::support::time;
///
/// time::in_zone(Tz::Europe__Istanbul, || {
///     let nine = time::parse("2026-12-24T06:00:00Z");
///     assert_eq!(time::parse("2026-12-24 09:00"), nine);
///     assert_eq!(time::parse("2026-12-24T07:00+01:00"), nine);
///     assert_eq!(time::parse("tomorrow"), None);
/// });
/// ```
pub fn parse(text: &str) -> Option<DateTime<Utc>> {
    Some(match Written::parse(text)? {
        Written::Exact(time) => time,
        Written::Local(time) => local(time),
        Written::Date(date) => date.beginning_of_day(),
    })
}

/// A time or date in one of the formats of databases and browsers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Written {
    /// It says how far away from UTC it is.
    Exact(DateTime<Utc>),
    /// What a clock shows, somewhere.
    Local(NaiveDateTime),
    Date(NaiveDate),
}

impl Written {
    pub fn parse(text: &str) -> Option<Written> {
        let text = text.trim();
        if let Ok(time) = DateTime::parse_from_rfc3339(text) {
            return Some(Written::Exact(time.to_utc()));
        }
        // Browsers leave out the seconds if they are zero.
        for format in ["%Y-%m-%dT%H:%M%#z", "%Y-%m-%d %H:%M:%S%.f%#z", "%Y-%m-%d %H:%M:%S%.f %Z"] {
            if let Ok(time) = DateTime::parse_from_str(text, format) {
                return Some(Written::Exact(time.to_utc()));
            }
        }
        for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"] {
            if let Ok(time) = NaiveDateTime::parse_from_str(text, format) {
                return Some(Written::Local(time));
            }
        }
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok().map(Written::Date)
    }

    /// As databases mean it, which know no time zone but UTC.
    pub fn in_utc(self) -> DateTime<Utc> {
        match self {
            Written::Exact(time) => time,
            Written::Local(time) => time.and_utc(),
            Written::Date(date) => date.and_time(NaiveTime::MIN).and_utc(),
        }
    }
}

/// Zones are columns like any others: `pub time_zone: Tz` keeps the name, and other names than
/// those of zones are a validation error.
impl ToValue for Tz {
    fn to_value(&self) -> Value {
        self.name().into()
    }
}

impl ListItem for Tz {}
impl FromValue for Tz {
    fn from_value(value: Value) -> Result<Self> {
        let name = value.as_str().filter(|name| !name.trim().is_empty());
        find_zone(name.ok_or_else(|| Error::msg(format!("{value:?} is no time zone")))?)
    }

    fn refusal(_value: &Value) -> &'static str {
        "inclusion"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::time::{today, yesterday};

    #[test]
    fn names() {
        assert!(ALIASES.is_sorted());
        assert_eq!(ALIASES.iter().filter(|name| name.parse::<Tz>().is_err()).count(), 0);
        let zones = zones();
        let text = |name: &str| zones.iter().find(|(zone, _)| zone.name() == name).map(|(_, text)| text.as_str());
        assert_eq!(text("Europe/Istanbul"), Some("(GMT+03:00) Europe/Istanbul"));
        assert_eq!(text("America/New_York"), Some("(GMT-05:00) America/New York"));
        assert_eq!(text("Asia/Kolkata"), Some("(GMT+05:30) Asia/Kolkata"));
        assert_eq!(text("America/St_Johns"), Some("(GMT-03:30) America/St Johns"));
        assert_eq!(text("UTC"), Some("(GMT+00:00) UTC"));
        assert_eq!([text("Europe/Kiev"), text("EST"), text("Etc/GMT+5"), text("US/Pacific")], [None; 4]);
        assert!(zones.len() > 400);
        for (wrong, hint) in [("new york", "America/New_York"), ("Europe/Istambul", "Europe/Istanbul"), ("Kyiv", "Europe/Kyiv")] {
            let message = find_zone(wrong).unwrap_err().to_string();
            assert!(message.ends_with(&format!("did you mean {hint:?}?")), "{message}");
        }
        assert_eq!(find_zone("Atlantis").unwrap_err().to_string(), "there is no time zone \"Atlantis\"");
    }

    #[test]
    fn clocks_that_are_set() {
        let at = |zone: Tz, text: &str| local_in(zone, NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()).to_rfc3339();
        assert_eq!(at(Tz::Europe__Berlin, "2026-03-29 02:30"), "2026-03-29T03:30:00+02:00");
        assert_eq!(at(Tz::Europe__Berlin, "2026-10-25 02:30"), "2026-10-25T02:30:00+02:00");
        assert_eq!(at(Tz::Australia__Lord_Howe, "2026-10-04 02:10"), "2026-10-04T02:40:00+11:00", "they skip half an hour");
        // Some do it at midnight, and Samoa has skipped a whole day.
        assert_eq!(at(Tz::Africa__Cairo, "2026-04-24 00:00"), "2026-04-24T01:00:00+03:00");
        assert_eq!(at(Tz::Pacific__Apia, "2011-12-30 00:00"), "2011-12-31T00:00:00+14:00");
    }

    #[test]
    fn days_depend_on_the_place() {
        let (kiritimati, pago_pago) = (in_zone(Tz::Pacific__Kiritimati, today), in_zone(Tz::Pacific__Pago_Pago, today));
        assert_eq!((kiritimati - pago_pago).num_days(), 1, "they are 25 hours apart");
        assert!(in_zone(Tz::Pacific__Kiritimati, yesterday) >= pago_pago);
    }

    #[test]
    fn what_is_written() {
        let exact = "2024-05-06T07:08:00Z".parse().unwrap();
        for text in ["2024-05-06T07:08:00Z", "2024-05-06T10:08+03:00", " 2024-05-06 07:08:00.000+00", "2024-05-06 07:08:00 +0000"] {
            assert_eq!(Written::parse(text), Some(Written::Exact(exact)), "{text}");
        }
        for text in ["2024-05-06T07:08", "2024-05-06 07:08", "2024-05-06 07:08:00", "2024-05-06T07:08:00.000"] {
            assert_eq!(Written::parse(text), Some(Written::Local(exact.naive_utc())), "{text}");
        }
        assert_eq!(Written::parse("2024-05-06"), Some(Written::Date(exact.date_naive())));
        assert_eq!(Written::parse("nope"), None);
    }

    #[tokio::test]
    async fn as_columns_and_parameters() {
        assert_eq!(Tz::from_value("Asia/Tokyo".into()).unwrap().to_value(), Value::from("Asia/Tokyo"));
        assert!(Tz::from_value(Value::Null).is_err() && Tz::from_value("Nowhere".into()).is_err());
        let typed = |text: &str| DateTime::<Utc>::from_param(text.into()).unwrap().to_rfc3339();
        with_zone(Tz::Europe__Istanbul, async {
            assert_eq!(typed("2026-12-24T09:00"), "2026-12-24T06:00:00+00:00");
            assert_eq!(typed("2026-12-24T09:00:00Z"), "2026-12-24T09:00:00+00:00");
            let nothing = Option::<DateTime<Utc>>::from_param(Value::Null).unwrap();
            assert_eq!(nothing, None);
        })
        .await;
    }
}
