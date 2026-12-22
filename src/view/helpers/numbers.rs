//! Numbers, in the language of the page.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, error, is_nothing, safe, text_of};
use super::functions_and_filters;
use crate::support::number::{Number, NumberFormat, phone};
use minijinja::value::{Kwargs, Value};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    functions_and_filters!(env,
        "number_to_currency" => to_currency,
        "currency" => to_currency,
        "number_with_delimiter" => with_delimiter,
        "delimiter" => with_delimiter,
        "number_with_precision" => with_precision,
        "number_to_percentage" => to_percentage,
        "number_to_human_size" => to_human_size,
        "human_size" => to_human_size,
        "number_to_human" => to_human,
        "number_to_phone" => to_phone,
    );
}

/// The number of a value. Decimals are text to templates.
pub(super) fn number_of(value: &Value) -> Result<Number, Error> {
    text_of(value).parse().map_err(|_| error(format!("{value} is not a number")))
}

/// Write a number in the format of the language, with changes from the named arguments:
/// `precision`, `delimiter`, `separator`, `significant`, `strip_insignificant_zeros`, `unit`,
/// `format` and `negative_format`.
fn write(
    state: &State,
    value: &Value,
    style: &str,
    kwargs: &Kwargs,
    change: impl FnOnce(&mut NumberFormat),
    write: impl FnOnce(&RenderState, Number, &NumberFormat) -> String,
) -> Result<Value, Error> {
    let page = RenderState::of(state)?;
    let mut format = page.services.i18n.number_format(&page.locale, style);
    change(&mut format);
    format.delimiter = kwargs.get::<Option<String>>("delimiter")?.unwrap_or(format.delimiter);
    format.separator = kwargs.get::<Option<String>>("separator")?.unwrap_or(format.separator);
    format.precision = kwargs.get::<Option<usize>>("precision")?.or(format.precision);
    format.significant = kwargs.get::<Option<bool>>("significant")?.unwrap_or(format.significant);
    let strip = kwargs.get::<Option<bool>>("strip_insignificant_zeros")?;
    format.strip_insignificant_zeros = strip.unwrap_or(format.strip_insignificant_zeros);
    format.unit = kwargs.get::<Option<String>>("unit")?.unwrap_or(format.unit);
    format.format = kwargs.get::<Option<String>>("format")?.unwrap_or(format.format);
    format.negative_format = kwargs.get::<Option<String>>("negative_format")?.or(format.negative_format);
    kwargs.assert_all_used()?;
    if is_nothing(value) {
        return Ok(Value::from(()));
    }
    Ok(write(&page, number_of(value)?, &format).into())
}

fn plainly(_: &RenderState, number: Number, format: &NumberFormat) -> String {
    format.write(number)
}

/// `number_to_currency(1234.5, unit="€")`, `price | currency("€")`
fn to_currency(state: &State, value: Value, unit: Option<String>, kwargs: Kwargs) -> Result<Value, Error> {
    let change = |format: &mut NumberFormat| {
        if let Some(unit) = unit {
            format.unit = unit;
        }
    };
    write(state, &value, "currency", &kwargs, change, plainly)
}

/// `number_with_delimiter(1234567)`: "1,234,567"
fn with_delimiter(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    write(state, &value, "", &kwargs, |format| format.precision = None, plainly)
}

/// `number_with_precision(3.14159, 2)`: "3.14"
fn with_precision(state: &State, value: Value, precision: Option<usize>, kwargs: Kwargs) -> Result<Value, Error> {
    let change = |format: &mut NumberFormat| format.precision = precision.or(format.precision);
    write(state, &value, "precision", &kwargs, change, plainly)
}

/// `number_to_percentage(45.678)`: "45.7%"
fn to_percentage(state: &State, value: Value, precision: Option<usize>, kwargs: Kwargs) -> Result<Value, Error> {
    let change = |format: &mut NumberFormat| format.precision = precision.or(format.precision);
    write(state, &value, "percentage", &kwargs, change, plainly)
}

/// `number_to_human_size(1234567)`: "1.18 MB"
fn to_human_size(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let size = |page: &RenderState, number, format: &NumberFormat| page.services.i18n.number_to_human_size(&page.locale, number, format);
    write(state, &value, "human", &kwargs, |_| {}, size)
}

/// `number_to_human(1234567)`: "1.23 Million"
fn to_human(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let words = |page: &RenderState, number, format: &NumberFormat| page.services.i18n.number_to_human(&page.locale, number, format);
    write(state, &value, "human", &kwargs, |_| {}, words)
}

/// `number_to_phone("5551234567")`: "555-123-4567". Groups of digits other than three, three and
/// four: `number_to_phone("05321234567", delimiter=" ", groups=[4, 3, 2, 2])`. With `link=true`
/// it can be called.
fn to_phone(value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let delimiter = kwargs.get::<Option<String>>("delimiter")?.unwrap_or_else(|| "-".into());
    let groups = kwargs.get::<Option<Vec<usize>>>("groups")?.filter(|groups| !groups.is_empty()).unwrap_or_else(|| vec![3, 3, 4]);
    let country: Option<Value> = kwargs.get("country_code")?;
    let extension: Option<Value> = kwargs.get("extension")?;
    let is_link = kwargs.get::<Option<bool>>("link")?.unwrap_or_default();
    kwargs.assert_all_used()?;
    if is_nothing(&value) {
        return Ok(Value::from(()));
    }
    let number = text_of(&value);
    let country = country.map(|code| format!("+{code}")).unwrap_or_default();
    let mut written = phone(&number, &delimiter, &groups);
    if !country.is_empty() {
        written = format!("{country}{delimiter}{written}");
    }
    if let Some(extension) = extension {
        written.push_str(&format!(" x {extension}"));
    }
    if !is_link {
        return Ok(written.into());
    }
    let link = Attributes::new([("href", format!("tel:{country}{number}"))]);
    Ok(safe(super::super::tags::element("a", &link, &crate::support::escape_html(&written))))
}
