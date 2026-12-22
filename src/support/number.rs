//! Writing numbers (`number_to_currency`, `number_with_delimiter`, ...) the way it is done in the
//! language of the current request or job.
//!
//! ```
//! use noolara::support::*;
//! assert_eq!(number_to_currency(1234.5, "$"), "$1,234.50");
//! assert_eq!(number_with_delimiter(1234567), "1,234,567");
//! assert_eq!(number_to_human_size(1_234_567), "1.18 MB");
//! ```

use super::current;
use crate::i18n::I18n;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::{Decimal, RoundingStrategy};
use std::str::FromStr;

/// A number to write: any integer, float or `Decimal`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Number {
    Exact(Decimal),
    /// One that is too large or too small for a `Decimal`.
    Float(f64),
}

macro_rules! numbers {
    ($($type:ty),*) => {$(
        impl From<$type> for Number {
            fn from(n: $type) -> Self {
                Number::Exact(Decimal::from(n))
            }
        }
    )*};
}
numbers!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, Decimal);

impl From<f64> for Number {
    fn from(n: f64) -> Self {
        // The digits that are written, not the closest binary fraction: 1.005 is 1.005.
        let written = format!("{n}");
        match Decimal::from_str(&written) {
            Ok(exact) if exact.to_f64() == Some(n) => Number::Exact(exact),
            _ => Number::Float(n),
        }
    }
}

impl From<f32> for Number {
    fn from(n: f32) -> Self {
        format!("{n}").parse().unwrap_or(Number::Float(n.into()))
    }
}

impl FromStr for Number {
    type Err = std::num::ParseFloatError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        Decimal::from_str(text).map(Number::Exact).or_else(|_| text.parse().map(Number::Float))
    }
}

impl Number {
    fn is_negative(self) -> bool {
        match self {
            Number::Exact(n) => n.is_sign_negative() && !n.is_zero(),
            Number::Float(n) => n < 0.0,
        }
    }

    fn abs(self) -> Self {
        match self {
            Number::Exact(n) => Number::Exact(n.abs()),
            Number::Float(n) => Number::Float(n.abs()),
        }
    }

    fn to_f64(self) -> f64 {
        match self {
            Number::Exact(n) => n.to_f64().unwrap_or_default(),
            Number::Float(n) => n,
        }
    }

    fn divide(self, by: f64) -> Self {
        match (self, Number::from(by)) {
            (Number::Exact(n), Number::Exact(by)) => n.checked_div(by).map_or(Number::Float(self.to_f64()), Number::Exact),
            _ => Number::Float(self.to_f64() / by),
        }
    }

    fn times(self, by: f64) -> Self {
        match (self, Number::from(by)) {
            (Number::Exact(n), Number::Exact(by)) => n.checked_mul(by).map_or(Number::Float(self.to_f64()), Number::Exact),
            _ => Number::Float(self.to_f64() * by),
        }
    }

    /// Its digits, with so many of them after the point; -3 rounds to thousands. Halves are
    /// rounded away from zero.
    fn digits(self, precision: Option<i32>) -> String {
        let Some(precision) = precision else {
            return match self {
                Number::Exact(n) => n.to_string(),
                Number::Float(n) => format!("{n}"),
            };
        };
        if precision < 0 {
            let unit = 10f64.powi(-precision);
            return match self.divide(unit) {
                Number::Exact(n) => Number::from(n.round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero)).times(unit),
                Number::Float(n) => Number::Float(n.round() * unit),
            }
            .digits(Some(0));
        }
        let places = precision as usize;
        match self {
            Number::Exact(n) => {
                let rounded = n.round_dp_with_strategy(precision as u32, RoundingStrategy::MidpointAwayFromZero);
                format!("{rounded:.places$}")
            }
            // It's too large to have a fraction, or too small to matter.
            Number::Float(n) if n.is_finite() && n.abs() > 1.0 && places > 0 => format!("{n}.{}", "0".repeat(places)),
            Number::Float(n) if n.is_finite() && n.abs() > 1.0 => format!("{n}"),
            Number::Float(n) => format!("{n:.places$}"),
        }
    }

    /// How many digits there are after the point if `significant` digits count: 2 for three
    /// digits of 1.2345, none for 123.45, and -1 for 1234.5.
    fn precision_for(self, significant: usize) -> i32 {
        let n = self.abs().to_f64();
        let whole = if n > 0.0 { n.log10().floor() as i32 + 1 } else { 1 };
        let precision = significant as i32 - whole;
        // Rounding may add a digit: 9.996 is 10.0.
        let rounded: f64 = self.abs().digits(Some(precision)).parse().unwrap_or(n);
        if precision > 0 && rounded >= 10f64.powi(whole) { precision - 1 } else { precision }
    }
}

/// How numbers are written. The formats of a language are in its translations, see
/// [`I18n::number_format`].
///
/// ```
/// use noolara::support::NumberFormat;
/// let lira = NumberFormat {
///     delimiter: ".".into(),
///     separator: ",".into(),
///     precision: Some(2),
///     unit: "₺".into(),
///     format: "%n %u".into(),
///     ..NumberFormat::default()
/// };
/// assert_eq!(lira.write(-1234.5), "-1.234,50 ₺");
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct NumberFormat {
    /// Between groups of three digits.
    pub delimiter: String,
    /// Between the whole number and the rest.
    pub separator: String,
    /// How many digits follow the separator; as many as there are if `None`.
    pub precision: Option<usize>,
    /// Whether `precision` is about all digits instead: 1.23 and 12.3 have three.
    pub significant: bool,
    pub strip_insignificant_zeros: bool,
    pub unit: String,
    /// Where the number (`%n`) and the unit (`%u`) go.
    pub format: String,
    /// The same for negative numbers: `-` and `format` when `None`, `(%n)` for accountants.
    pub negative_format: Option<String>,
}

impl Default for NumberFormat {
    fn default() -> Self {
        NumberFormat {
            delimiter: ",".into(),
            separator: ".".into(),
            precision: None,
            significant: false,
            strip_insignificant_zeros: false,
            unit: String::new(),
            format: "%n".into(),
            negative_format: None,
        }
    }
}

impl NumberFormat {
    pub fn write(&self, number: impl Into<Number>) -> String {
        let number = number.into();
        let precision = self.precision.map(|digits| if self.significant { number.precision_for(digits) } else { digits as i32 });
        let digits = number.abs().digits(precision);
        let is_negative = number.is_negative() && digits.bytes().any(|b| (b'1'..=b'9').contains(&b));

        let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
        let fraction = if self.strip_insignificant_zeros { fraction.trim_end_matches('0') } else { fraction };
        let mut written = String::new();
        for (i, digit) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 {
                written.push_str(&self.delimiter);
            }
            written.push(digit);
        }
        if !fraction.is_empty() {
            written.push_str(&self.separator);
            written.push_str(fraction);
        }
        let format = match &self.negative_format {
            _ if !is_negative => self.format.clone(),
            Some(format) => format.clone(),
            None => format!("-{}", self.format),
        };
        format.replace("%n", &written).replace("%u", &self.unit)
    }
}

/// With the translations and the language of the current request or job.
fn localized<T>(write: impl FnOnce(&I18n, &str) -> T) -> T {
    let (i18n, locale) = current::translations();
    write(&i18n, &locale)
}

/// `1234567.891` -> `"1,234,567.891"`
pub fn number_with_delimiter(n: impl Into<Number>) -> String {
    localized(|i18n, locale| NumberFormat { precision: None, ..i18n.number_format(locale, "") }.write(n))
}

/// `number_with_precision(3.14159, 2)` -> `"3.14"`
pub fn number_with_precision(n: impl Into<Number>, precision: usize) -> String {
    localized(|i18n, locale| NumberFormat { precision: Some(precision), ..i18n.number_format(locale, "precision") }.write(n))
}

/// `number_to_currency(1234.5, "$")` -> `"$1,234.50"`, or `"1.234,50 $"` in Turkish.
pub fn number_to_currency(n: impl Into<Number>, unit: &str) -> String {
    localized(|i18n, locale| NumberFormat { unit: unit.into(), ..i18n.number_format(locale, "currency") }.write(n))
}

/// `number_to_percentage(45.678, 1)` -> `"45.7%"`
pub fn number_to_percentage(n: impl Into<Number>, precision: usize) -> String {
    localized(|i18n, locale| NumberFormat { precision: Some(precision), ..i18n.number_format(locale, "percentage") }.write(n))
}

/// `number_to_human_size(1_234_567)` -> `"1.18 MB"`
pub fn number_to_human_size(bytes: impl Into<Number>) -> String {
    localized(|i18n, locale| i18n.number_to_human_size(locale, bytes, &i18n.number_format(locale, "human")))
}

/// `number_to_human(1_234_567)` -> `"1.23 Million"`
pub fn number_to_human(n: impl Into<Number>) -> String {
    localized(|i18n, locale| i18n.number_to_human(locale, n, &i18n.number_format(locale, "human")))
}

/// `number_to_phone("5551234567")` -> `"555-123-4567"`
pub fn number_to_phone(number: impl ToString) -> String {
    phone(&number.to_string(), "-", &[3, 3, 4])
}

/// Put a delimiter between groups of digits, which are counted from the end.
pub(crate) fn phone(number: &str, delimiter: &str, groups: &[usize]) -> String {
    let digits: Vec<char> = number.trim().chars().collect();
    let mut parts = Vec::new();
    let mut end = digits.len();
    for (i, size) in groups.iter().enumerate().rev() {
        let start = if i == 0 { 0 } else { end.saturating_sub(*size) };
        parts.push(digits[start..end].iter().collect::<String>());
        end = start;
        if end == 0 {
            break;
        }
    }
    parts.reverse();
    parts.join(delimiter)
}

const STORAGE_UNITS: [&str; 7] = ["byte", "kb", "mb", "gb", "tb", "pb", "eb"];
const DECIMAL_UNITS: [(i32, &str); 6] =
    [(15, "quadrillion"), (12, "trillion"), (9, "billion"), (6, "million"), (3, "thousand"), (0, "unit")];

impl I18n {
    /// How numbers are written in a language: `number.format`, with what `number.<style>.format`
    /// says differently. Styles are `currency`, `percentage`, `precision` and `human`.
    pub fn number_format(&self, locale: &str, style: &str) -> NumberFormat {
        let mut format = NumberFormat::default();
        for key in ["number.format".to_string(), format!("number.{style}.format")] {
            // Each value by itself: a language may leave out what is the same as in the default.
            let value = |name: &str| self.lookup_value(locale, &format!("{key}.{name}"));
            let text = |name: &str| value(name).and_then(|text| text.as_str()).map(String::from);
            let flag = |name: &str| value(name).and_then(|flag| flag.as_bool());
            format.delimiter = text("delimiter").unwrap_or(format.delimiter);
            format.separator = text("separator").unwrap_or(format.separator);
            format.precision = value("precision").and_then(|n| n.as_u64()).map(|n| n as usize).or(format.precision);
            format.significant = flag("significant").unwrap_or(format.significant);
            format.strip_insignificant_zeros = flag("strip_insignificant_zeros").unwrap_or(format.strip_insignificant_zeros);
            format.unit = text("unit").unwrap_or(format.unit);
            format.format = text("format").unwrap_or(format.format);
            format.negative_format = text("negative_format").or(format.negative_format);
        }
        format
    }

    pub(crate) fn number_to_human_size(&self, locale: &str, bytes: impl Into<Number>, format: &NumberFormat) -> String {
        let bytes = bytes.into();
        let mut power = 0;
        while power + 1 < STORAGE_UNITS.len() && bytes.abs().to_f64() >= 1024f64.powi(power as i32 + 1) {
            power += 1;
        }
        let (size, format) = match power {
            0 => (bytes, NumberFormat { precision: Some(0), significant: false, ..format.clone() }),
            _ => (bytes.divide(1024f64.powi(power as i32)), format.clone()),
        };
        let written = format.write(size);
        let key = format!("number.human.storage_units.units.{}", STORAGE_UNITS[power]);
        self.with_unit(locale, &written, &key, "number.human.storage_units.format")
    }

    pub(crate) fn number_to_human(&self, locale: &str, n: impl Into<Number>, format: &NumberFormat) -> String {
        let n = n.into();
        // 999,999 is a million when it is rounded.
        let rounded =
            NumberFormat { delimiter: String::new(), separator: ".".into(), format: "%n".into(), ..format.clone() }.write(n.abs());
        let size: f64 = rounded.parse().unwrap_or_default();
        let (power, unit) = DECIMAL_UNITS.into_iter().find(|(power, _)| size >= 10f64.powi(*power)).unwrap_or((0, "unit"));
        let written = format.write(n.divide(10f64.powi(power)));
        self.with_unit(locale, &written, &format!("number.human.decimal_units.units.{unit}"), "number.human.decimal_units.format")
    }

    fn with_unit(&self, locale: &str, written: &str, unit_key: &str, format_key: &str) -> String {
        let count = if written == "1" { "1" } else { "2" };
        let unit = self.translate(locale, unit_key, &[("count", count)]).unwrap_or_default();
        let format = self.translate(locale, format_key, &[]).unwrap_or_else(|| "%n %u".into());
        format.replace("%n", written).replace("%u", &unit).trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(number_with_delimiter(1234567), "1,234,567");
        assert_eq!(number_with_delimiter(-1234.5), "-1,234.5");
        assert_eq!(number_with_delimiter(12345678901234567890.123456789), "12,345,678,901,234,567,000");
        assert_eq!(number_with_delimiter("1234567890123456789.12".parse::<Decimal>().unwrap()), "1,234,567,890,123,456,789.12");
        assert_eq!(number_with_precision(1.23456, 2), "1.23");
        assert_eq!(number_with_precision(1.005, 2), "1.01", "halves are rounded up, whatever floats look like inside");
        assert_eq!(number_with_precision(1e40, 1), format!("1{}.0", "0".repeat(40)));
        assert_eq!((number_with_precision(1e-40, 2), number_with_precision(f64::NAN, 2)), ("0.00".into(), "NaN".into()));
        assert_eq!(number_to_currency(1234.5, "$"), "$1,234.50");
        assert_eq!(number_to_currency(-5, "$"), "-$5.00");
        assert_eq!(number_to_currency(-0.001, "$"), "$0.00");
        assert_eq!(number_to_percentage(45.678, 1), "45.7%");
        assert_eq!(number_to_phone(5551234567u64), "555-123-4567");
        assert_eq!(number_to_phone("1234567"), "123-4567");
        assert_eq!(number_to_phone("05551234567"), "0555-123-4567");
        assert_eq!(phone("05321234567", " ", &[4, 3, 2, 2]), "0532 123 45 67");
        let significant = |digits| NumberFormat { precision: Some(digits), significant: true, ..NumberFormat::default() };
        assert_eq!((significant(1).write(111.2345), significant(3).write(123456)), ("100".into(), "123,000".into()));
        assert_eq!((significant(4).write(389.32314), significant(5).write(13)), ("389.3".into(), "13.000".into()));
        assert_eq!((significant(3).write(1e40), significant(2).write(0.00096)), (number_with_delimiter(1e40), "0.00096".into()));
        let accountant = NumberFormat { negative_format: Some("(%u%n)".into()), unit: "€".into(), ..NumberFormat::default() };
        assert_eq!(accountant.write(-3), "(€3)");
    }

    #[test]
    fn for_people() {
        let sizes = [(0, "0 Bytes"), (1, "1 Byte"), (1023, "1023 Bytes"), (2048, "2 KB"), (1_234_567, "1.18 MB"), (123_456, "121 KB")];
        for (bytes, words) in sizes {
            assert_eq!(number_to_human_size(bytes), words);
        }
        assert_eq!(number_to_human_size(u64::MAX), "16 EB");
        let numbers = [
            (500.0, "500"),
            (0.5, "0.5"),
            (1234.0, "1.23 Thousand"),
            (999_999.0, "1 Million"),
            (1_234_567.0, "1.23 Million"),
            (-2.5e9, "-2.5 Billion"),
            (1e18, "1000 Quadrillion"),
        ];
        for (n, words) in numbers {
            assert_eq!(number_to_human(n), words);
        }
    }

    #[tokio::test]
    async fn in_turkish() {
        current::scope_with(current::Surroundings { app: None, i18n: I18n::new("en").into(), locale: "tr".into(), id: None }, async {
            assert_eq!(number_with_delimiter(1234567.891), "1.234.567,891");
            assert_eq!(number_to_currency(1234.5, "₺"), "1.234,50 ₺");
            assert_eq!(number_to_percentage(45.678, 1), "%45,7");
            assert_eq!(number_to_human_size(1_234_567), "1,18 MB");
            assert_eq!(number_to_human(1_234_567), "1,23 Milyon");
        })
        .await;
    }
}
