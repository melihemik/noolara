//! The choices of a `<select>`.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, block, error, html_of, is_nothing, safe, text_of};
use super::super::value::Unloaded;
use crate::support::time::{Tz, find_zone, zones};
use minijinja::value::{Kwargs, Value, ValueKind};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_function(
        "options_for_select",
        |state: &State, choices: Value, selected: Option<Value>, disabled: Option<Value>, kwargs: Kwargs| -> Result<Value, Error> {
            let selected = selected.or(kwargs.get("selected")?).unwrap_or_default();
            let disabled = disabled.or(kwargs.get("disabled")?).unwrap_or_default();
            kwargs.assert_all_used()?;
            Choices::of(state, Some(&choices), &kwargs)?.write(&selected, &disabled).map(safe)
        },
    );
    env.add_function("options_from_collection_for_select", |records: Value, value: String, text: String, selected: Option<Value>| {
        Choices::of_collection(&records, &value, &text)?.write(&selected.unwrap_or_default(), &Value::UNDEFINED).map(safe)
    });
}

/// Whether a value is this choice, or a list that has it.
pub(super) fn includes(value: &Value, choice: &Value) -> bool {
    match value.kind() {
        ValueKind::Undefined | ValueKind::None => false,
        ValueKind::Bool if !["true", "false"].contains(&text_of(choice).as_str()) => value.is_true(),
        ValueKind::Seq | ValueKind::Iterable => value.try_iter().is_ok_and(|mut all| all.any(|value| text_of(&value) == text_of(choice))),
        _ => text_of(value) == text_of(choice),
    }
}

/// The items of a list. Nothing isn't an error here: there is just nothing to choose from.
pub(super) fn collection(records: &Value) -> Result<Vec<Value>, Error> {
    Unloaded::check(records)?;
    if is_nothing(records) { Ok(Vec::new()) } else { Ok(records.try_iter()?.collect()) }
}

/// What an item has under a name, or under a path like `author.name`.
pub(super) fn pluck(item: &Value, path: &str) -> Result<Value, Error> {
    let mut value = item.clone();
    for name in path.split('.') {
        value = value.get_attr(name)?;
    }
    if value.is_undefined() { Err(error(format!("there is no {path:?} in {item}"))) } else { Ok(value) }
}

pub(super) enum Choice {
    /// The text, the value and further attributes.
    One(Value, Value, Attributes),
    Group(Value, Vec<Choice>),
}

pub(super) enum Choices {
    List(Vec<Choice>),
    /// Options that were written already.
    Html(String),
}

impl Choices {
    /// The choices of `["draft", "published"]`, `[["Draft", 0], ["Published", 1]]`,
    /// `{"Draft": 0}`, groups like `{"Europe": ["Denmark", "Germany"]}`, or a block.
    pub fn of(state: &State, choices: Option<&Value>, kwargs: &Kwargs) -> Result<Self, Error> {
        if let Some(html) = block(state, kwargs, &[])? {
            return Ok(Choices::Html(html));
        }
        match choices {
            Some(html) if html.is_safe() => Ok(Choices::Html(html.to_string())),
            Some(choices) => list_of(choices).map(Choices::List),
            None => Err(error("the choices are missing")),
        }
    }

    pub fn of_collection(records: &Value, value: &str, text: &str) -> Result<Self, Error> {
        choices_from(records, value, text).map(Choices::List)
    }

    pub fn of_groups(groups: &Value, items: &str, label: &str, value: &str, text: &str) -> Result<Self, Error> {
        let group = |group: Value| Ok(Choice::Group(pluck(&group, label)?, choices_from(&pluck(&group, items)?, value, text)?));
        Ok(Choices::List(collection(groups)?.into_iter().map(group).collect::<Result<_, Error>>()?))
    }

    /// The days of the week in the language of the page, starting with Monday or `start`
    /// (Sunday is 0).
    pub fn of_weekdays(page: &RenderState, kwargs: &Kwargs) -> Result<Self, Error> {
        let start = kwargs.get::<Option<usize>>("start")?.unwrap_or(1);
        let names = page.services.i18n.lookup_value(&page.locale, "date.day_names").and_then(|names| names.as_array());
        let name = |day: usize| names.and_then(|names| names.get(day)?.as_str()).unwrap_or_default().to_string();
        let days = (0..7).map(|i| (start + i) % 7).map(|day| Choice::One(name(day).into(), day.into(), Attributes::default()));
        Ok(Choices::List(days.collect()))
    }

    /// All time zones from west to east, after those in `priority`: `["Europe/Istanbul"]`.
    pub fn of_time_zones(kwargs: &Kwargs) -> Result<Self, Error> {
        let names: Vec<String> = kwargs.get::<Option<Vec<String>>>("priority")?.unwrap_or_default();
        let first = names.iter().map(|name| find_zone(name)).collect::<Result<Vec<_>, _>>().map_err(|e| error(e.to_string()))?;
        let zones = zones();
        let choice = |(zone, text): &(Tz, String)| Choice::One(text.into(), zone.name().into(), Attributes::default());
        let mut choices: Vec<Choice> = first.iter().filter_map(|name| zones.iter().find(|(zone, _)| zone == name)).map(choice).collect();
        if !choices.is_empty() {
            let line = Attributes::new([("disabled", true)]);
            choices.push(Choice::One("─────────────".into(), "".into(), line));
        }
        choices.extend(zones.iter().filter(|(zone, _)| !first.contains(zone)).map(choice));
        Ok(Choices::List(choices))
    }

    pub fn write(&self, selected: &Value, disabled: &Value) -> Result<String, Error> {
        match self {
            Choices::Html(html) => Ok(html.clone()),
            Choices::List(choices) => write(choices, selected, disabled),
        }
    }
}

fn choices_from(records: &Value, value: &str, text: &str) -> Result<Vec<Choice>, Error> {
    let choice = |record: Value| Ok(Choice::One(pluck(&record, text)?, pluck(&record, value)?, Attributes::default()));
    collection(records)?.into_iter().map(choice).collect()
}

fn list_of(choices: &Value) -> Result<Vec<Choice>, Error> {
    if choices.kind() == ValueKind::Map {
        return choices.try_iter()?.map(|text| choice(text.clone(), choices.get_item(&text)?, None)).collect();
    }
    let pair = |item: Value| match item.kind() {
        ValueKind::Seq | ValueKind::Iterable => match item.try_iter()?.collect::<Vec<_>>().as_slice() {
            [text, value] => choice(text.clone(), value.clone(), None),
            [text, value, attributes] => choice(text.clone(), value.clone(), Some(attributes)),
            [text] => choice(text.clone(), text.clone(), None),
            _ => Err(error(format!("a choice is a text, or a text and a value, not {item}"))),
        },
        ValueKind::Map => Err(error("to choose from records, use collection_select(attribute, records, \"id\", \"name\")")),
        _ => choice(item.clone(), item, None),
    };
    collection(choices)?.into_iter().map(pair).collect()
}

fn choice(text: Value, value: Value, attributes: Option<&Value>) -> Result<Choice, Error> {
    if [ValueKind::Seq, ValueKind::Iterable, ValueKind::Map].contains(&value.kind()) {
        return Ok(Choice::Group(text, list_of(&value)?));
    }
    let mut own = Attributes::default();
    if let Some(attributes) = attributes {
        own.set_all(attributes)?;
    }
    Ok(Choice::One(text, value, own))
}

fn write(choices: &[Choice], selected: &Value, disabled: &Value) -> Result<String, Error> {
    let mut html = String::new();
    for choice in choices {
        match choice {
            Choice::Group(label, choices) => {
                let mut group = Attributes::default();
                group.set_text("label", label);
                html.push_str(&format!("<optgroup{group}>{}</optgroup>", write(choices, selected, disabled)?));
            }
            Choice::One(text, value, attributes) => {
                let mut option = Attributes::default();
                option.set_text("value", value);
                option.set("selected", &is_selected(selected, value).into())?;
                option.set("disabled", &is_selected(disabled, value).into())?;
                html.push_str(&format!("<option{}>{}</option>", option.and(attributes), html_of(text)));
            }
        }
    }
    Ok(html)
}

/// `true` and `false` are choices like any others here.
fn is_selected(value: &Value, choice: &Value) -> bool {
    if value.kind() == ValueKind::Bool { text_of(value) == text_of(choice) } else { includes(value, choice) }
}
