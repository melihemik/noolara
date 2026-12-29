//! Dates and times that are chosen piece by piece: `date_select`, `time_select`, `datetime_select`.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, error, hidden_input, html_of, text_of};
use super::dates::Moment;
use super::form::select;
use super::options::{Choice, Choices};
use crate::support::time::{PIECES, Pieces, Tz, now};
use chrono::{Datelike, Timelike};
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Error, State};
use std::ops::Range;

// The numbers of the pieces.
const YEAR: usize = 0;
const MONTH: usize = 1;
const DAY: usize = 2;
const HOUR: usize = 3;
const MINUTE: usize = 4;
const SECOND: usize = 5;

/// What the helpers use themselves. All other arguments are for each `<select>`.
const OPTIONS: [&str; 21] = [
    "selected",
    "default",
    "prompt",
    "order",
    "start_year",
    "end_year",
    "discard_year",
    "discard_month",
    "discard_day",
    "use_month_numbers",
    "use_short_month",
    "add_month_numbers",
    "start_hour",
    "end_hour",
    "minute_step",
    "include_seconds",
    "ignore_date",
    "ampm",
    "date_separator",
    "time_separator",
    "datetime_separator",
];

/// Which pieces a helper is for.
pub(super) fn pieces_of(helper: &str) -> Option<Range<usize>> {
    match helper {
        "date_select" => Some(YEAR..HOUR),
        "time_select" => Some(HOUR..PIECES.len()),
        "datetime_select" => Some(YEAR..PIECES.len()),
        _ => None,
    }
}

/// A `<select>` for each of the pieces. The first one has the `id`, so that a label leads to it, and
/// the others go on from there. `about` is what the date is about, for those who only hear the page.
pub(super) fn date_selects(
    state: &State,
    pieces: Range<usize>,
    (name, id, about): (&str, &str, &str),
    value: &Value,
    kwargs: &Kwargs,
) -> Result<String, Error> {
    let page = RenderState::of(state)?;
    let flag = |name: &str| Ok::<bool, Error>(kwargs.get::<Option<Value>>(name)?.is_some_and(|value| value.is_true()));
    let mut value = kwargs.get::<Option<Value>>("selected")?.unwrap_or_else(|| value.clone());
    if text_of(&value).is_empty() {
        // Without an empty choice, browsers would send the first ones of the lists.
        let may_be_empty = flag("include_blank")? || flag("prompt")? || flag("required")?;
        value = match kwargs.get::<Option<Value>>("default")? {
            None if !may_be_empty => now().to_rfc3339().into(),
            default => default.unwrap_or_default(),
        };
    }
    let selects = Selects { page: &page, kwargs, chosen: numbers_of(&value, page.zone) };
    let (shown, implied) = selects.divide(pieces)?;

    let mut html = String::new();
    for (piece, number) in implied {
        html.push_str(&hidden_input(&Pieces::param(name, piece, true), &number.to_string()));
    }
    for (i, piece) in shown.iter().copied().enumerate() {
        html.push_str(&selects.separator(i.checked_sub(1).map(|i| shown[i]), piece)?);
        let id = if i == 0 { id.to_string() } else { format!("{id}_{}i", piece + 1) };
        let text = page.translate(&format!("datetime.prompts.{}", PIECES[piece]), &[]);
        let prompt = match kwargs.get::<Option<Value>>("prompt")? {
            Some(prompt) if prompt.kind() == ValueKind::Bool => prompt.is_true().then(|| text.clone().into()),
            Some(prompts) if prompts.kind() == ValueKind::Map => prompts.get_attr(PIECES[piece]).ok().filter(|text| !text.is_undefined()),
            prompt => prompt,
        };
        let own = [("prompt", prompt.unwrap_or_default()), ("aria_label", format!("{about}: {text}").into())];
        let others = kwargs.args().filter(|name| !OPTIONS.contains(name)).map(|name| Ok((name, kwargs.get::<Value>(name)?)));
        let kwargs: Kwargs = own.into_iter().chain(others.collect::<Result<Vec<_>, Error>>()?).collect();
        let (choices, chosen) = selects.choices(piece)?;
        html.push_str(&select(state, &Pieces::param(name, piece, false), &id, choices, &chosen, &kwargs)?);
    }
    Ok(html)
}

/// The pieces of a date or time on the clocks of the page, and those of a text that is none.
fn numbers_of(value: &Value, zone: Tz) -> [Option<u32>; 6] {
    let Ok(Some(moment)) = Moment::of(value) else { return Pieces::split(&text_of(value)) };
    let time = moment.in_zone(zone);
    let mut numbers = [time.year().unsigned_abs(), time.month(), time.day(), time.hour(), time.minute(), time.second()].map(Some);
    if matches!(moment, Moment::Clock(_)) {
        numbers[..HOUR].fill(None);
    }
    numbers
}

struct Selects<'a> {
    page: &'a RenderState,
    kwargs: &'a Kwargs,
    chosen: [Option<u32>; 6],
}

impl Selects<'_> {
    fn flag(&self, name: &str) -> Result<bool, Error> {
        Ok(self.kwargs.get::<Option<Value>>(name)?.is_some_and(|value| value.is_true()))
    }

    fn number(&self, name: &str, default: u32) -> Result<u32, Error> {
        Ok(self.kwargs.get::<Option<u32>>(name)?.unwrap_or(default))
    }

    /// The pieces to choose, in the order of the language, and what the others are.
    fn divide(&self, pieces: Range<usize>) -> Result<(Vec<usize>, Vec<(usize, u32)>), Error> {
        let today = now().with_timezone(&self.page.zone);
        let (mut shown, mut implied) = (Vec::new(), Vec::new());
        if pieces.contains(&YEAR) {
            shown = self.order()?;
            // Not all months have the day that it was.
            let others =
                [(YEAR, self.chosen[YEAR].unwrap_or(today.year().unsigned_abs())), (MONTH, self.chosen[MONTH].unwrap_or(1)), (DAY, 1)];
            implied.extend(others.into_iter().filter(|(piece, _)| !shown.contains(piece)));
        } else if !self.flag("ignore_date")? {
            let day = match self.chosen {
                [Some(year), Some(month), Some(day), ..] => [year, month, day],
                _ => [today.year().unsigned_abs(), today.month(), today.day()],
            };
            implied.extend(day.into_iter().enumerate());
        }
        if pieces.contains(&HOUR) {
            shown.extend([HOUR, MINUTE]);
            shown.extend(self.flag("include_seconds")?.then_some(SECOND));
        }
        Ok((shown, implied))
    }

    /// `order=["day", "month", "year"]`, or what `date.order` says in the translations.
    fn order(&self) -> Result<Vec<usize>, Error> {
        let names: Vec<String> = match self.kwargs.get::<Option<Vec<String>>>("order")? {
            Some(names) => names,
            None => {
                let order = self.page.i18n().lookup_value(&self.page.locale, "date.order").and_then(|order| order.as_array());
                order.into_iter().flatten().filter_map(|name| name.as_str().map(String::from)).collect()
            }
        };
        let mut order = Vec::new();
        for name in &names {
            let piece = PIECES[..HOUR].iter().position(|piece| piece == name);
            let piece = piece.ok_or_else(|| error(format!("the order is one of \"year\", \"month\" and \"day\", not {name:?}")))?;
            if !self.flag(&format!("discard_{name}"))? && !order.contains(&piece) {
                order.push(piece);
            }
        }
        Ok(order)
    }

    fn separator(&self, before: Option<usize>, piece: usize) -> Result<String, Error> {
        let (name, usual) = match (before, piece) {
            (None, _) => return Ok(String::new()),
            (Some(_), HOUR) => ("datetime_separator", " — "),
            (Some(_), MINUTE | SECOND) => ("time_separator", " : "),
            _ => ("date_separator", "\n"),
        };
        Ok(self.kwargs.get::<Option<Value>>(name)?.map_or_else(|| usual.to_string(), |text| html_of(&text)))
    }

    /// What can be chosen for a piece, and what is.
    fn choices(&self, piece: usize) -> Result<(Choices, Value), Error> {
        let chosen = self.chosen[piece];
        let mut numbers: Vec<u32> = match piece {
            YEAR => {
                let middle = chosen.unwrap_or(now().with_timezone(&self.page.zone).year().unsigned_abs());
                let (start, end) = (self.number("start_year", middle.saturating_sub(5))?, self.number("end_year", middle + 5)?);
                if start <= end { (start..=end).collect() } else { (end..=start).rev().collect() }
            }
            MONTH => (1..=12).collect(),
            DAY => (1..=31).collect(),
            HOUR => (self.number("start_hour", 0)?..=self.number("end_hour", 23)?.min(23)).collect(),
            MINUTE => (0..60).step_by(self.number("minute_step", 1)?.max(1) as usize).collect(),
            _ => (0..60).collect(),
        };
        // Otherwise, saving the form would change it.
        if let Some(chosen) = chosen.filter(|chosen| !numbers.contains(chosen)) {
            let is_descending = numbers.first() > numbers.last();
            let place = numbers.iter().position(|number| (*number > chosen) != is_descending).unwrap_or(numbers.len());
            numbers.insert(place, chosen);
        }
        let value = |number: u32| if piece < HOUR { number.to_string() } else { format!("{number:02}") };
        let choice = |number: u32| Ok(Choice::One(self.text(piece, number)?.into(), value(number).into(), Attributes::default()));
        let choices = numbers.into_iter().map(choice).collect::<Result<_, Error>>()?;
        Ok((Choices::List(choices), chosen.map(value).unwrap_or_default().into()))
    }

    fn text(&self, piece: usize, number: u32) -> Result<String, Error> {
        Ok(match piece {
            MONTH if (1..=12).contains(&number) && !self.flag("use_month_numbers")? => {
                let names = if self.flag("use_short_month")? { "abbr_month_names" } else { "month_names" };
                let name = self.page.translate(&format!("date.{names}.{number}"), &[]);
                if self.flag("add_month_numbers")? { format!("{number} - {name}") } else { name }
            }
            HOUR if self.flag("ampm")? => {
                let half = self.page.translate(if number < 12 { "time.am" } else { "time.pm" }, &[]);
                format!("{:02} {half}", if number % 12 == 0 { 12 } else { number % 12 })
            }
            HOUR | MINUTE | SECOND => format!("{number:02}"),
            _ => number.to_string(),
        })
    }
}
