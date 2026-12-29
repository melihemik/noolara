//! Ranges in one column: `during: Range<NaiveDate>` for a `daterange` of PostgreSQL. SQLite and
//! MySQL keep the same text.

use super::db::lexer::in_quotes;
use super::value::{FromValue, ListItem, ToValue, Value};
use crate::error::{Error, Result};
use crate::support::Blank;
use std::ops::{Bound, Range};

/// The two ends of what a database says, or nothing if no value is in the range.
type Ends = Option<(Bound<Value>, Bound<Value>)>;

fn written<T: ToValue>(from: Bound<&T>, to: Bound<&T>) -> Value {
    let end = |value: &T| {
        let text = match value.to_value().to_json() {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        };
        let is_plain = !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || "-+.:".contains(c));
        if is_plain { text } else { in_quotes(&text) }
    };
    let (open, from) = match from {
        Bound::Included(value) => ('[', end(value)),
        Bound::Excluded(value) => ('(', end(value)),
        Bound::Unbounded => ('(', String::new()),
    };
    let (to, close) = match to {
        Bound::Included(value) => (end(value), ']'),
        Bound::Excluded(value) => (end(value), ')'),
        Bound::Unbounded => (String::new(), ')'),
    };
    Value::Text(format!("{open}{from},{to}{close}"))
}

/// Read `[1,5)`, `("a b",]` or `empty`.
fn read(text: &str) -> Option<Ends> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("empty") {
        return Some(None);
    }
    let (starts_with, ends_with) = (text.chars().next()?, text.chars().next_back()?);
    let inner = text.strip_prefix(['[', '('])?.strip_suffix([']', ')'])?;
    // Nothing between the commas is no end, and "" is an empty text.
    let (mut ends, mut is_quoted, mut letters) = (vec![None::<String>], false, inner.chars().peekable());
    while let Some(letter) = letters.next() {
        let letter = match letter {
            '"' if is_quoted && letters.next_if_eq(&'"').is_some() => '"',
            '"' => {
                is_quoted = !is_quoted;
                ends.last_mut()?.get_or_insert_default();
                continue;
            }
            '\\' => letters.next()?,
            ',' if !is_quoted => {
                ends.push(None);
                continue;
            }
            letter => letter,
        };
        ends.last_mut()?.get_or_insert_default().push(letter);
    }
    let [from, to] = <[Option<String>; 2]>::try_from(ends).ok().filter(|_| !is_quoted)?;
    let bound = |end: Option<String>, is_included: bool| match end {
        Some(text) if is_included => Bound::Included(Value::Text(text)),
        Some(text) => Bound::Excluded(Value::Text(text)),
        None => Bound::Unbounded,
    };
    Some(Some((bound(from, starts_with == '['), bound(to, ends_with == ']'))))
}

fn ends(value: &Value) -> Result<Ends> {
    value.as_str().and_then(read).ok_or_else(|| Error::msg(format!("cannot convert {value:?} into a range")))
}

/// From the first value to the last one, which isn't in it any more: `[2026-12-28,2026-12-31)`.
impl<T: ToValue> ToValue for Range<T> {
    fn to_value(&self) -> Value {
        written(Bound::Included(&self.start), Bound::Excluded(&self.end))
    }
}
impl<T: FromValue + Default> FromValue for Range<T> {
    fn from_value(value: Value) -> Result<Self> {
        match ends(&value)? {
            Some((Bound::Included(from), Bound::Excluded(to))) => Ok(T::from_value(from)?..T::from_value(to)?),
            None => Ok(T::default()..T::default()),
            Some(_) => Err(Error::msg(format!(
                "{value} isn't a range with a first value that is in it and a last one that isn't: use a pair of `Bound`s"
            ))),
        }
    }
}

/// Any range, also one without an end.
impl<T: ToValue> ToValue for (Bound<T>, Bound<T>) {
    fn to_value(&self) -> Value {
        written(self.0.as_ref(), self.1.as_ref())
    }
}
impl<T: FromValue + Default> FromValue for (Bound<T>, Bound<T>) {
    fn from_value(value: Value) -> Result<Self> {
        let read = |end: Bound<Value>| {
            Ok::<_, Error>(match end {
                Bound::Included(value) => Bound::Included(T::from_value(value)?),
                Bound::Excluded(value) => Bound::Excluded(T::from_value(value)?),
                Bound::Unbounded => Bound::Unbounded,
            })
        };
        match ends(&value)? {
            Some((from, to)) => Ok((read(from)?, read(to)?)),
            None => Ok((Bound::Excluded(T::default()), Bound::Excluded(T::default()))),
        }
    }
}

impl<T: ToValue> ListItem for Range<T> {}
impl<T: ToValue> ListItem for (Bound<T>, Bound<T>) {}

impl<T: PartialOrd> Blank for Range<T> {
    fn is_blank(&self) -> bool {
        self.is_empty()
    }
}
impl<T: PartialOrd> Blank for (Bound<T>, Bound<T>) {
    fn is_blank(&self) -> bool {
        match self {
            (Bound::Included(from), Bound::Included(to)) => from > to,
            (Bound::Included(from) | Bound::Excluded(from), Bound::Included(to) | Bound::Excluded(to)) => from >= to,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, NaiveDate, Utc};

    #[test]
    fn ranges_are_texts() {
        let day = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
        let stay = day(28)..day(31);
        assert_eq!(stay.to_value(), "[2026-12-28,2026-12-31)".into());
        assert_eq!(Range::<NaiveDate>::from_value(stay.to_value()).unwrap(), stay);
        assert_eq!(Range::<i64>::from_value(" [1,5) ".into()).unwrap(), 1..5);
        assert_eq!(Range::<i32>::from_value("empty".into()).unwrap(), 0..0);
        let at = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
        let meeting = at("2026-12-28T10:00:00Z")..at("2026-12-28T11:30:00Z");
        assert_eq!(meeting.to_value(), "[2026-12-28T10:00:00Z,2026-12-28T11:30:00Z)".into());
        assert_eq!(Range::from_value("[\"2026-12-28 10:00:00+00\",\"2026-12-28 11:30:00+00\")".into()).unwrap(), meeting);
        assert_eq!(Vec::from([1..2, 5..9]).to_value().to_string(), "[\"[1,2)\",\"[5,9)\"]");
        assert!((3..3).is_blank() && !(3..4).is_blank());

        for wrong in ["", "1,5", "[1,5", "[1)", "[1,2,3)", "[a,b)", "[\"1,5)", "(1,5]", "[1,)"] {
            assert!(Range::<i64>::from_value(wrong.into()).is_err(), "{wrong}");
        }
        assert!(Range::<i64>::from_value(Value::Null).is_err());
    }

    #[test]
    fn ranges_without_an_end() {
        type Open<T> = (Bound<T>, Bound<T>);
        for text in ["[1,5)", "(1,5]", "(,5)", "[1,)", "(,)"] {
            assert_eq!(Open::<i64>::from_value(text.into()).unwrap().to_value(), text.into());
        }
        let words: Open<String> = (Bound::Included("a, \"b\" \\".into()), Bound::Excluded(String::new()));
        assert_eq!(words.to_value(), r#"["a, \"b\" \\","")"#.into());
        assert_eq!(Open::from_value(words.to_value()).unwrap(), words);
        assert_eq!(
            Open::<String>::from_value(r#"["x""y",z)"#.into()).unwrap(),
            (Bound::Included("x\"y".into()), Bound::Excluded("z".into()))
        );
        let empty = Open::<i64>::from_value("empty".into()).unwrap();
        assert_eq!(empty, (Bound::Excluded(0), Bound::Excluded(0)));
        assert!(empty.is_blank() && (Bound::Included(1), Bound::Excluded(1)).is_blank());
        assert!(!(Bound::Included(1), Bound::Included(1)).is_blank() && !(Bound::Unbounded, Bound::Included(1)).is_blank());
    }
}
