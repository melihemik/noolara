//! Runtime support for declarative validations (`#[validates(...)]`).
//!
//! The `Model` derive turns attribute declarations into calls to these helpers;
//! they can also be used directly from a custom `Model::validate`.

use super::errors::Errors;
use super::key::Id;
use super::value::{Json, ToValue, Value};
use crate::storage::{AttachedField, Blob};
use crate::support::time::{TimeExt, Tz};
use crate::support::{Blank, current, number_to_human_size};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use std::cmp::Ordering;
use std::net::IpAddr;
use uuid::Uuid;

macro_rules! never_blank {
    ($($t:ty),*) => {$(
        impl Blank for $t { fn is_blank(&self) -> bool { false } }
    )*};
}
never_blank!(DateTime<Utc>, NaiveDateTime, NaiveDate, NaiveTime, Tz, Decimal, Uuid, IpAddr);

impl<K> Blank for Id<K> {
    fn is_blank(&self) -> bool {
        self.is_none()
    }
}
impl<T: Blank> Blank for Json<T> {
    fn is_blank(&self) -> bool {
        self.0.is_blank()
    }
}

/// Values with a length (`length` validation).
pub trait Length {
    /// `None` means "absent" (skipped).
    fn length(&self) -> Option<usize>;

    /// Whether it is about a number of things, not of characters.
    fn is_number_of_things(&self) -> bool {
        false
    }
}

impl Length for String {
    fn length(&self) -> Option<usize> {
        Some(self.chars().count())
    }
}
impl Length for str {
    fn length(&self) -> Option<usize> {
        Some(self.chars().count())
    }
}
impl<T> Length for Vec<T> {
    fn length(&self) -> Option<usize> {
        Some(self.len())
    }
    fn is_number_of_things(&self) -> bool {
        true
    }
}
impl<T: Length> Length for Option<T> {
    fn length(&self) -> Option<usize> {
        self.as_ref().and_then(Length::length)
    }
    fn is_number_of_things(&self) -> bool {
        self.as_ref().is_some_and(Length::is_number_of_things)
    }
}

/// Result of reading a value as a number.
pub enum NumberValue {
    Absent,
    NotANumber,
    Number(f64),
}

/// Values that can be checked for numericality.
pub trait Numeric {
    fn as_number(&self) -> NumberValue;
}

macro_rules! numeric {
    ($($t:ty),*) => {$(
        impl Numeric for $t { fn as_number(&self) -> NumberValue { NumberValue::Number(*self as f64) } }
    )*};
}
numeric!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize, f32, f64);

impl Numeric for Decimal {
    fn as_number(&self) -> NumberValue {
        self.to_f64().map_or(NumberValue::NotANumber, NumberValue::Number)
    }
}
impl Numeric for String {
    fn as_number(&self) -> NumberValue {
        if self.trim().is_empty() {
            return NumberValue::Absent;
        }
        match self.trim().parse::<f64>() {
            Ok(n) => NumberValue::Number(n),
            Err(_) => NumberValue::NotANumber,
        }
    }
}
impl<T: Numeric> Numeric for Option<T> {
    fn as_number(&self) -> NumberValue {
        match self {
            Some(v) => v.as_number(),
            None => NumberValue::Absent,
        }
    }
}

/// Values that can be matched as text (`format`, `inclusion`, `exclusion`).
pub trait AsText {
    fn as_text(&self) -> Option<String>;
}

impl AsText for String {
    fn as_text(&self) -> Option<String> {
        Some(self.clone())
    }
}
impl AsText for str {
    fn as_text(&self) -> Option<String> {
        Some(self.to_string())
    }
}
impl<T: AsText> AsText for Option<T> {
    fn as_text(&self) -> Option<String> {
        self.as_ref().and_then(AsText::as_text)
    }
}
macro_rules! as_text {
    ($($t:ty),*) => {$(
        impl AsText for $t { fn as_text(&self) -> Option<String> { Some(self.to_string()) } }
    )*};
}
as_text!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize, f32, f64, bool, char, Decimal, Uuid, NaiveDate, Tz, IpAddr);

/// Options for a `length` validation.
#[derive(Debug, Default, Clone)]
pub struct LengthOptions {
    pub min: Option<usize>,
    pub max: Option<usize>,
    pub is: Option<usize>,
    pub message: Option<&'static str>,
}

/// Options for a `numericality` validation.
#[derive(Debug, Default, Clone)]
pub struct NumericalityOptions {
    pub only_integer: bool,
    pub greater_than: Option<f64>,
    pub greater_than_or_equal_to: Option<f64>,
    pub less_than: Option<f64>,
    pub less_than_or_equal_to: Option<f64>,
    pub equal_to: Option<f64>,
    pub other_than: Option<f64>,
    pub odd: bool,
    pub even: bool,
    pub message: Option<&'static str>,
}

/// `validates :attr, presence: true`
pub fn presence<T: Blank + ?Sized>(errors: &mut Errors, attr: &str, value: &T, message: Option<&str>) {
    if value.is_blank() {
        errors.report(attr, "blank", message, &[]);
    }
}

/// `validates :attr, absence: true`
pub fn absence<T: Blank + ?Sized>(errors: &mut Errors, attr: &str, value: &T, message: Option<&str>) {
    if value.is_present() {
        errors.report(attr, "present", message, &[]);
    }
}

/// `validates :attr, length: { minimum:, maximum:, is: }`. A missing value counts as empty.
pub fn length<T: Length + ?Sized>(errors: &mut Errors, attr: &str, value: &T, options: &LengthOptions) {
    let length = value.length();
    let mut check = |kind: &str, limit: Option<usize>, fails: fn(usize, usize) -> bool| {
        if let Some(limit) = limit
            && fails(length.unwrap_or(0), limit)
        {
            errors.report(attr, kind, options.message, &[("count", &limit.to_string())]);
        }
    };
    let [short, long, wrong] =
        if value.is_number_of_things() { ["too_few", "too_many", "wrong_number"] } else { ["too_short", "too_long", "wrong_length"] };
    check(short, options.min, |length, min| length < min);
    check(long, options.max, |length, max| length > max);
    check(wrong, options.is, |length, is| length != is);
}

/// `#[validates(content_type(in = ["image/png", "image/*"]))]`: what new files may be, judging by
/// their content.
pub fn content_type<T: AttachedField + ?Sized>(errors: &mut Errors, attr: &str, files: &T, types: &[&str], message: Option<&str>) {
    let is_allowed = |blob: &Blob| {
        let fits = |allowed: &&str| match allowed.strip_suffix('*') {
            Some(kind) => blob.content_type.starts_with(kind),
            None => blob.content_type == *allowed,
        };
        types.iter().any(fits)
    };
    if !files.state().new_files().all(is_allowed) {
        errors.report(attr, "content_type", message, &[("types", &types.join(", "))]);
    }
}

/// `#[validates(size(max = "5 MB"))]`: how many bytes new files may have.
pub fn size<T: AttachedField + ?Sized>(
    errors: &mut Errors,
    attr: &str,
    files: &T,
    min: Option<u64>,
    max: Option<u64>,
    message: Option<&str>,
) {
    let sizes: Vec<u64> = files.state().new_files().map(|blob| blob.byte_size.max(0) as u64).collect();
    for (kind, limit, fails) in [("too_small", min, u64::lt as fn(&u64, &u64) -> bool), ("too_large", max, u64::gt)] {
        if let Some(limit) = limit.filter(|limit| sizes.iter().any(|size| fails(size, limit))) {
            errors.report(attr, kind, message, &[("size", &number_to_human_size(limit))]);
        }
    }
}

/// `validates :attr, numericality: { ... }`
pub fn numericality<T: Numeric + ?Sized>(errors: &mut Errors, attr: &str, value: &T, options: &NumericalityOptions) {
    let n = match value.as_number() {
        NumberValue::Absent => return,
        NumberValue::NotANumber => return errors.report(attr, "not_a_number", options.message, &[]),
        NumberValue::Number(n) => n,
    };
    if options.only_integer && n.fract() != 0.0 {
        return errors.report(attr, "not_an_integer", options.message, &[]);
    }
    let limits: [(&str, Option<f64>, fn(&f64, &f64) -> bool); 6] = [
        ("greater_than", options.greater_than, f64::gt),
        ("greater_than_or_equal_to", options.greater_than_or_equal_to, f64::ge),
        ("less_than", options.less_than, f64::lt),
        ("less_than_or_equal_to", options.less_than_or_equal_to, f64::le),
        ("equal_to", options.equal_to, f64::eq),
        ("other_than", options.other_than, f64::ne),
    ];
    for (kind, limit, holds) in limits {
        if let Some(limit) = limit.filter(|limit| !holds(&n, limit)) {
            errors.report(attr, kind, options.message, &[("count", &limit.to_string())]);
        }
    }
    for (kind, wanted, remainder) in [("odd", options.odd, 1), ("even", options.even, 0)] {
        if wanted && (n as i64).rem_euclid(2) != remainder {
            errors.report(attr, kind, options.message, &[]);
        }
    }
}

/// `validates :end_date, comparison: { greater_than: :start_date }`. `kind` is one of the names
/// `greater_than`, `greater_than_or_equal_to`, `less_than`, `less_than_or_equal_to`, `equal_to`
/// and `other_than`. Skipped if one of the values is missing.
pub fn comparison<A: ToValue + ?Sized, B: ToValue + ?Sized>(
    errors: &mut Errors,
    attr: &str,
    kind: &str,
    value: &A,
    other: &B,
    message: Option<&str>,
) {
    let (value, other) = (value.to_value(), other.to_value());
    let Some(order) = compare(&value, &other) else { return };
    let holds = match kind {
        "greater_than" => order.is_gt(),
        "greater_than_or_equal_to" => order.is_ge(),
        "less_than" => order.is_lt(),
        "less_than_or_equal_to" => order.is_le(),
        "equal_to" => order.is_eq(),
        _ => order.is_ne(),
    };
    if !holds {
        errors.report(attr, kind, message, &[("count", &readable(&other))]);
    }
}

/// For people, who read times in their language and on their clocks.
fn readable(value: &Value) -> String {
    let (i18n, locale) = current::translations();
    match value {
        Value::DateTime(time) => i18n.localize(&locale, &time.in_time_zone(), "long"),
        Value::Date(date) => i18n.localize_date(&locale, &date.in_time_zone(), "default"),
        Value::Time(time) => time.format("%H:%M").to_string(),
        value => value.to_string(),
    }
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
        (Value::Decimal(a), Value::Decimal(b)) => Some(a.cmp(b)),
        (Value::DateTime(a), Value::DateTime(b)) => Some(a.cmp(b)),
        (Value::DateTime(a), Value::Date(b)) => Some(a.to_date().cmp(b)),
        (Value::Date(a), Value::DateTime(b)) => Some(a.cmp(&b.to_date())),
        (Value::Date(a), Value::Date(b)) => Some(a.cmp(b)),
        (Value::Time(a), Value::Time(b)) => Some(a.cmp(b)),
        (Value::Text(a), Value::Text(b)) => Some(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        _ => a.as_f64()?.partial_cmp(&b.as_f64()?),
    }
}

/// `validates :attr, format: { with: /regex/ }`
pub fn format<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, re: &regex::Regex, message: Option<&str>) {
    if let Some(s) = value.as_text()
        && !re.is_match(&s)
    {
        errors.report(attr, "invalid", message, &[("value", &s)]);
    }
}

/// Regex used by `#[validates(email)]`.
pub const EMAIL_REGEX: &str = r"^[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}$";

/// `validates :attr, inclusion: { in: [...] }`
pub fn inclusion<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, list: &[&str], message: Option<&str>) {
    if let Some(s) = value.as_text()
        && !list.contains(&s.as_str())
    {
        errors.report(attr, "inclusion", message, &[("value", &s)]);
    }
}

/// `validates :attr, exclusion: { in: [...] }`
pub fn exclusion<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, list: &[&str], message: Option<&str>) {
    if let Some(s) = value.as_text()
        && list.contains(&s.as_str())
    {
        errors.report(attr, "exclusion", message, &[("value", &s)]);
    }
}

/// `validates :terms, acceptance: true`. `None` stands for a form without the question.
pub fn acceptance<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, message: Option<&str>) {
    if !matches!(value.as_text().as_deref(), None | Some("true" | "1" | "yes" | "on")) {
        errors.report(attr, "accepted", message, &[]);
    }
}

/// `validates :password, confirmation: true` – compare with the `<attr>_confirmation` value.
pub fn confirmation<T: AsText + ?Sized, U: AsText + ?Sized>(
    errors: &mut Errors,
    attr: &str,
    value: &T,
    confirmation: &U,
    message: Option<&str>,
) {
    let confirmation = confirmation.as_text();
    if confirmation.is_some() && value.as_text() != confirmation {
        let attribute = errors.human_attribute_name(attr);
        errors.report(&format!("{attr}_confirmation"), "confirmation", message, &[("attribute", &attribute)]);
    }
}

/// Declared uniqueness constraint, checked against the database on save.
#[derive(Debug, Clone)]
pub struct UniquenessRule {
    pub attribute: &'static str,
    pub column: &'static str,
    pub scope: &'static [&'static str],
    pub case_sensitive: bool,
    pub message: Option<&'static str>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validators() {
        let mut e = Errors::new();
        presence(&mut e, "title", &String::new(), None);
        presence(&mut e, "body", &Some("x".to_string()), None);
        length(&mut e, "name", &"ab".to_string(), &LengthOptions { min: Some(3), ..Default::default() });
        length(&mut e, "code", &"abcd".to_string(), &LengthOptions { max: Some(3), ..Default::default() });
        numericality(&mut e, "age", &"x".to_string(), &NumericalityOptions::default());
        numericality(&mut e, "price", &0, &NumericalityOptions { greater_than: Some(0.0), ..Default::default() });
        numericality(&mut e, "qty", &1.5, &NumericalityOptions { only_integer: true, ..Default::default() });
        let re = regex::Regex::new(EMAIL_REGEX).unwrap();
        format(&mut e, "email", &"nope".to_string(), &re, None);
        format(&mut e, "email2", &"a@b.co".to_string(), &re, None);
        inclusion(&mut e, "size", &"xl".to_string(), &["s", "m"], None);
        acceptance(&mut e, "terms", &false, None);
        acceptance(&mut e, "terms", &None::<bool>, None);
        confirmation(&mut e, "password", &"a".to_string(), &Some("b".to_string()), None);
        comparison(&mut e, "ends", "greater_than", &3, &4.5, None);
        comparison(&mut e, "ends", "greater_than", &3, &None::<i64>, None);
        comparison(&mut e, "day", "less_than", &NaiveDate::MAX, &NaiveDate::from_ymd_opt(2026, 1, 2), None);
        assert_eq!(
            e.full_messages(),
            vec![
                "Title can't be blank",
                "Name is too short (minimum is 3 characters)",
                "Code is too long (maximum is 3 characters)",
                "Age is not a number",
                "Price must be greater than 0",
                "Qty must be an integer",
                "Email is invalid",
                "Size is not included in the list",
                "Terms must be accepted",
                "Password confirmation doesn't match Password",
                "Ends must be greater than 4.5",
                "Day must be less than 2026-01-02",
            ]
        );
    }
}
