//! Dates and times, in the language of the page.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, block, element, error, html_of, is_nothing, safe, text_of};
use super::functions_and_filters;
use crate::i18n::format_time;
use crate::support::time::parse_timestamp;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use minijinja::value::{Kwargs, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    functions_and_filters!(env,
        "l" => localize,
        "localize" => localize,
        "time_ago_in_words" => time_ago_in_words,
        "time_ago" => time_ago_in_words,
    );
    env.add_function("distance_of_time_in_words", distance_of_time_in_words);
    env.add_function("time_tag", time_tag);
    env.add_filter("strftime", |value: Value, pattern: String| -> Result<String, Error> {
        match Moment::of(&value)? {
            None => Ok(String::new()),
            Some(moment) => {
                format_time(&moment.time(), &pattern).ok_or_else(|| error(format!("{pattern:?} is not a pattern for dates and times")))
            }
        }
    });
}

/// What templates get for dates and times.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Moment {
    Time(DateTime<Utc>),
    Date(NaiveDate),
    /// A time of day.
    Clock(NaiveTime),
}

impl Moment {
    /// None for `none`, and an error for what isn't a date or time.
    pub fn of(value: &Value) -> Result<Option<Moment>, Error> {
        if is_nothing(value) {
            return Ok(None);
        }
        let text = value.to_string();
        let moment = match value.kind() {
            ValueKind::Number => i64::try_from(value.clone()).ok().and_then(|n| DateTime::from_timestamp(n, 0)).map(Moment::Time),
            _ => Moment::parse(&text),
        };
        moment.map(Some).ok_or_else(|| error(format!("{text:?} is not a date or time")))
    }

    pub fn parse(text: &str) -> Option<Moment> {
        let text = text.trim();
        NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .map(Moment::Date)
            .ok()
            .or_else(|| parse_timestamp(text).map(Moment::Time))
            .or_else(|| ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|format| NaiveTime::parse_from_str(text, format).ok()).map(Moment::Clock))
    }

    /// As a point in time: a date starts at midnight.
    pub fn time(self) -> DateTime<Utc> {
        match self {
            Moment::Time(time) => time,
            Moment::Date(date) => date.and_time(NaiveTime::MIN).and_utc(),
            Moment::Clock(time) => DateTime::<Utc>::UNIX_EPOCH.date_naive().and_time(time).and_utc(),
        }
    }
}

fn write(page: &RenderState, moment: Moment, format: Option<&str>) -> String {
    let (i18n, locale, time) = (&page.services.i18n, &page.locale, moment.time());
    match (moment, format) {
        (Moment::Date(_), format) => i18n.localize_date(locale, &time, format.unwrap_or("default")),
        (Moment::Clock(_), None) => i18n.localize(locale, &time, "%H:%M"),
        (_, format) => i18n.localize(locale, &time, format.unwrap_or("default")),
    }
}

/// The format of `l(date, "short")` or `l(date, format="short")`.
fn format_of(positional: Option<String>, kwargs: &Kwargs) -> Result<Option<String>, Error> {
    Ok(positional.or(kwargs.get("format")?))
}

/// `l(post.created_at, format="short")`, with formats from `time.formats` and `date.formats` or
/// patterns like `"%d %B"`.
fn localize(state: &State, value: Value, format: Option<String>, kwargs: Kwargs) -> Result<Value, Error> {
    let format = format_of(format, &kwargs)?;
    kwargs.assert_all_used()?;
    let Some(moment) = Moment::of(&value)? else { return Ok(Value::from(())) };
    Ok(write(&*RenderState::of(state)?, moment, format.as_deref()).into())
}

/// `time_ago_in_words(post.created_at)`: "3 minutes".
fn time_ago_in_words(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    distance(state, &value, None, &kwargs)
}

/// `distance_of_time_in_words(post.created_at, post.updated_at)`
fn distance_of_time_in_words(state: &State, from: Value, to: Option<Value>, kwargs: Kwargs) -> Result<Value, Error> {
    distance(state, &from, to.as_ref(), &kwargs)
}

fn distance(state: &State, from: &Value, to: Option<&Value>, kwargs: &Kwargs) -> Result<Value, Error> {
    let include_seconds = kwargs.get::<Option<bool>>("include_seconds")?.unwrap_or_default();
    kwargs.assert_all_used()?;
    let to = to.map_or_else(|| Ok(Some(Moment::Time(Utc::now()))), Moment::of)?;
    let (Some(from), Some(to)) = (Moment::of(from)?, to) else { return Ok(Value::from(())) };
    let page = RenderState::of(state)?;
    Ok(page.services.i18n.distance_of_time_in_words(&page.locale, from.time(), to.time(), include_seconds).into())
}

/// `<time datetime="2026-12-22T10:00:00Z">December 22, 2026 10:00</time>`, with a text or block of
/// your own or a `format`.
fn time_tag(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (value, text, kwargs): (Value, Option<Value>, Kwargs) = from_args(&args)?;
    let Some(moment) = Moment::of(&value)? else { return Ok(Value::from(())) };
    let page = RenderState::of(state)?;
    let format = format_of(None, &kwargs)?;
    let content = match (block(state, &kwargs, &[])?, &text) {
        (Some(content), _) => content,
        (None, Some(text)) => html_of(text),
        (None, None) => html_of(&write(&page, moment, Some(format.as_deref().unwrap_or("long"))).into()),
    };
    let datetime = match moment {
        Moment::Time(time) => time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        _ => text_of(&value),
    };
    let attributes = Attributes::new([("datetime", datetime)]).with(&kwargs, &["format"])?;
    Ok(safe(element("time", &attributes, &content)))
}
