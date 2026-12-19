//! Runtime support for declarative validations (`#[validates(...)]`).
//!
//! The `Model` derive turns attribute declarations into calls to these helpers;
//! they can also be used directly from a custom `Model::validate`.

use super::errors::Errors;
use crate::support::Blank;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};

impl Blank for DateTime<Utc> {
    fn is_blank(&self) -> bool {
        false
    }
}
impl Blank for NaiveDateTime {
    fn is_blank(&self) -> bool {
        false
    }
}
impl Blank for NaiveDate {
    fn is_blank(&self) -> bool {
        false
    }
}

/// Values with a length (`length` validation).
pub trait Length {
    /// `None` means "absent" (skipped).
    fn length(&self) -> Option<usize>;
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
}
impl<T: Length> Length for Option<T> {
    fn length(&self) -> Option<usize> {
        self.as_ref().and_then(Length::length)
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
as_text!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize, f32, f64, bool, char);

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
        errors.add_kind(attr, "blank", message.unwrap_or("can't be blank"));
    }
}

/// `validates :attr, absence: true`
pub fn absence<T: Blank + ?Sized>(errors: &mut Errors, attr: &str, value: &T, message: Option<&str>) {
    if value.is_present() {
        errors.add_kind(attr, "present", message.unwrap_or("must be blank"));
    }
}

/// `validates :attr, length: { minimum:, maximum:, is: }`
pub fn length<T: Length + ?Sized>(errors: &mut Errors, attr: &str, value: &T, opts: &LengthOptions) {
    let Some(len) = value.length() else {
        if let Some(min) = opts.min.filter(|m| *m > 0) {
            errors.add_kind(attr, "too_short", opts.message.map(String::from).unwrap_or_else(|| too_short(min)));
        }
        return;
    };
    if let Some(min) = opts.min {
        if len < min {
            errors.add_kind(attr, "too_short", opts.message.map(String::from).unwrap_or_else(|| too_short(min)));
        }
    }
    if let Some(max) = opts.max {
        if len > max {
            let msg = format!("is too long (maximum is {max} {})", if max == 1 { "character" } else { "characters" });
            errors.add_kind(attr, "too_long", opts.message.map(String::from).unwrap_or(msg));
        }
    }
    if let Some(is) = opts.is {
        if len != is {
            let msg = format!("is the wrong length (should be {is} {})", if is == 1 { "character" } else { "characters" });
            errors.add_kind(attr, "wrong_length", opts.message.map(String::from).unwrap_or(msg));
        }
    }
}

fn too_short(min: usize) -> String {
    format!("is too short (minimum is {min} {})", if min == 1 { "character" } else { "characters" })
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 { format!("{}", n as i64) } else { n.to_string() }
}

/// `validates :attr, numericality: { ... }`
pub fn numericality<T: Numeric + ?Sized>(errors: &mut Errors, attr: &str, value: &T, opts: &NumericalityOptions) {
    let n = match value.as_number() {
        NumberValue::Absent => return,
        NumberValue::NotANumber => {
            errors.add_kind(attr, "not_a_number", opts.message.unwrap_or("is not a number"));
            return;
        }
        NumberValue::Number(n) => n,
    };
    let mut fail = |kind: &str, msg: String| {
        errors.add_kind(attr, kind, opts.message.map(String::from).unwrap_or(msg));
    };
    if opts.only_integer && n.fract() != 0.0 {
        fail("not_an_integer", "must be an integer".into());
        return;
    }
    if let Some(x) = opts.greater_than {
        if n <= x {
            fail("greater_than", format!("must be greater than {}", fmt_num(x)));
        }
    }
    if let Some(x) = opts.greater_than_or_equal_to {
        if n < x {
            fail("greater_than_or_equal_to", format!("must be greater than or equal to {}", fmt_num(x)));
        }
    }
    if let Some(x) = opts.less_than {
        if n >= x {
            fail("less_than", format!("must be less than {}", fmt_num(x)));
        }
    }
    if let Some(x) = opts.less_than_or_equal_to {
        if n > x {
            fail("less_than_or_equal_to", format!("must be less than or equal to {}", fmt_num(x)));
        }
    }
    if let Some(x) = opts.equal_to {
        if n != x {
            fail("equal_to", format!("must be equal to {}", fmt_num(x)));
        }
    }
    if let Some(x) = opts.other_than {
        if n == x {
            fail("other_than", format!("must be other than {}", fmt_num(x)));
        }
    }
    if opts.odd && (n as i64) % 2 == 0 {
        fail("odd", "must be odd".into());
    }
    if opts.even && (n as i64) % 2 != 0 {
        fail("even", "must be even".into());
    }
}

/// `validates :attr, format: { with: /regex/ }`
pub fn format<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, re: &regex::Regex, message: Option<&str>) {
    if let Some(s) = value.as_text() {
        if !re.is_match(&s) {
            errors.add_kind(attr, "invalid", message.unwrap_or("is invalid"));
        }
    }
}

/// Regex used by `#[validates(email)]`.
pub const EMAIL_REGEX: &str = r"^[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}$";

/// `validates :attr, inclusion: { in: [...] }`
pub fn inclusion<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, list: &[&str], message: Option<&str>) {
    if let Some(s) = value.as_text() {
        if !list.contains(&s.as_str()) {
            errors.add_kind(attr, "inclusion", message.unwrap_or("is not included in the list"));
        }
    }
}

/// `validates :attr, exclusion: { in: [...] }`
pub fn exclusion<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, list: &[&str], message: Option<&str>) {
    if let Some(s) = value.as_text() {
        if list.contains(&s.as_str()) {
            errors.add_kind(attr, "exclusion", message.unwrap_or("is reserved"));
        }
    }
}

/// `validates :terms, acceptance: true`
pub fn acceptance<T: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, message: Option<&str>) {
    let accepted = matches!(value.as_text().as_deref(), Some("true" | "1" | "yes" | "on"));
    if !accepted {
        errors.add_kind(attr, "accepted", message.unwrap_or("must be accepted"));
    }
}

/// `validates :password, confirmation: true` – compare with the `<attr>_confirmation` value.
pub fn confirmation<T: AsText + ?Sized, U: AsText + ?Sized>(errors: &mut Errors, attr: &str, value: &T, confirmation: &U, message: Option<&str>) {
    let c = confirmation.as_text();
    if c.is_some() && value.as_text() != c {
        errors.add_kind(
            &format!("{attr}_confirmation"),
            "confirmation",
            message.map(String::from).unwrap_or_else(|| format!("doesn't match {}", crate::support::humanize(attr))),
        );
    }
}

/// Declared uniqueness constraint, checked against the database on save.
#[derive(Debug, Clone)]
pub struct UniquenessRule {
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
        confirmation(&mut e, "password", &"a".to_string(), &Some("b".to_string()), None);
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
            ]
        );
    }
}
