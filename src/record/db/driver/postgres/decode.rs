//! Reading what PostgreSQL sends: values in the binary form of their types.

use super::name::plain;
use crate::error::{Error, Result};
use crate::record::db::lexer::in_quotes;
use crate::record::value::Value;
use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use rust_decimal::Decimal;
use serde_json::{Map, Value as Json};
use sqlx::TypeInfo;
use sqlx::postgres::{PgTypeInfo, PgTypeKind};
use std::fmt::Write;
use std::net::IpAddr;
use uuid::Uuid;

/// The first day of PostgreSQL's calendar, 2000-01-01, in microseconds of UNIX.
pub(super) const FIRST_DAY: i64 = 946_684_800_000_000;

/// Bytes that are read from their start.
struct Data<'a>(&'a [u8]);

impl<'a> Data<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(count).ok_or_else(|| Error::msg("PostgreSQL has sent only a part of a value"))?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut array = [0; N];
        array.copy_from_slice(self.bytes(N)?);
        Ok(array)
    }

    fn i16(&mut self) -> Result<i16> {
        self.array().map(i16::from_be_bytes)
    }

    fn i32(&mut self) -> Result<i32> {
        self.array().map(i32::from_be_bytes)
    }

    fn i64(&mut self) -> Result<i64> {
        self.array().map(i64::from_be_bytes)
    }

    fn f64(&mut self) -> Result<f64> {
        self.array().map(f64::from_be_bytes)
    }

    /// Something with its length before it. That's -1 for a NULL.
    fn item(&mut self) -> Result<Option<&'a [u8]>> {
        usize::try_from(self.i32()?).ok().map(|length| self.bytes(length)).transpose()
    }
}

pub fn value(kind: &PgTypeInfo, bytes: &[u8]) -> Result<Value> {
    let mut data = Data(bytes);
    Ok(match kind.kind() {
        PgTypeKind::Enum(_) => Value::Text(text(bytes)?),
        PgTypeKind::Domain(kind) => value(kind, bytes)?,
        PgTypeKind::Array(kind) => Value::Json(array(kind, &mut data)?),
        PgTypeKind::Range(kind) => Value::Text(range(kind, &mut data)?),
        PgTypeKind::Composite(fields) => Value::Json(record(fields, &mut data)?),
        PgTypeKind::Simple | PgTypeKind::Pseudo => match plain(kind.name()) {
            "BOOL" => Value::Bool(data.array()? != [0]),
            "INT2" => Value::Int(data.i16()?.into()),
            "INT4" => Value::Int(data.i32()?.into()),
            "INT8" => Value::Int(data.i64()?),
            "OID" => Value::Int(u32::from_be_bytes(data.array()?).into()),
            "FLOAT4" => Value::Float(f32::from_be_bytes(data.array()?).into()),
            "FLOAT8" => Value::Float(data.f64()?),
            "NUMERIC" => numeric(&mut data)?,
            "MONEY" => Value::Decimal(Decimal::new(data.i64()?, 2)),
            "TEXT" | "VARCHAR" | "CHAR" | "NAME" | "UNKNOWN" | "\"CHAR\"" | "citext" | "xml" => Value::Text(text(bytes)?),
            "BYTEA" => Value::Bytes(bytes.to_vec()),
            "TIMESTAMPTZ" | "TIMESTAMP" => Value::DateTime(datetime(data.i64()?)),
            "DATE" => Value::Date(date(data.i32()?)),
            // A day can end at 24:00 there.
            "TIME" => Value::Time(NaiveTime::MIN.overflowing_add_signed(TimeDelta::microseconds(data.i64()?)).0),
            "INTERVAL" => {
                let (microseconds, days, months) = (data.i64()?, data.i32()?, data.i32()?);
                Value::Text(interval(months, days, microseconds))
            }
            "UUID" => Value::Uuid(Uuid::from_bytes(data.array()?)),
            "JSON" => Value::Json(serde_json::from_slice(bytes)?),
            // These begin with the version of their form.
            "JSONB" => Value::Json(serde_json::from_slice(&bytes[data.array::<1>()?.len()..])?),
            "ltree" => Value::Text(text(&bytes[data.array::<1>()?.len()..])?),
            "INET" | "CIDR" => Value::Text(address(&mut data)?),
            "MACADDR" | "MACADDR8" => Value::Text(bytes.iter().map(|byte| format!("{byte:02x}")).collect::<Vec<_>>().join(":")),
            "BIT" | "VARBIT" => Value::Text(bits(&mut data)?),
            "POINT" => Value::Text(format!("({},{})", data.f64()?, data.f64()?)),
            "hstore" => Value::Json(hstore(&mut data)?),
            "vector" => Value::Json(vector(&mut data)?),
            "VOID" => Value::Null,
            // Others (tsvector, geometry, ...) don't get in the way of `SELECT *`. Cast them to
            // text to use them.
            _ => Value::Bytes(bytes.to_vec()),
        },
    })
}

fn text(bytes: &[u8]) -> Result<String> {
    String::from_utf8(bytes.to_vec()).map_err(|error| Error::msg(error.to_string()))
}

/// Infinity is the last moment that there is in Rust.
fn datetime(microseconds: i64) -> DateTime<Utc> {
    let moment = microseconds.checked_add(FIRST_DAY).filter(|_| microseconds != i64::MIN);
    let nearest = if microseconds > 0 { DateTime::<Utc>::MAX_UTC } else { DateTime::<Utc>::MIN_UTC };
    moment.and_then(DateTime::from_timestamp_micros).unwrap_or(nearest)
}

pub(super) fn date(days: i32) -> NaiveDate {
    let first = DateTime::UNIX_EPOCH.date_naive() + TimeDelta::microseconds(FIRST_DAY);
    let nearest = if days > 0 { NaiveDate::MAX } else { NaiveDate::MIN };
    first.checked_add_signed(TimeDelta::days(days.into())).unwrap_or(nearest)
}

/// Groups of four digits. The first of them counts `10000^weight`.
fn numeric(data: &mut Data) -> Result<Value> {
    let (count, weight, sign, scale) = (data.i16()?, i32::from(data.i16()?), data.array()?, data.i16()?);
    let mut number = match sign {
        [0xc0, 0] => return Ok("NaN".into()),
        [0xd0, 0] => return Ok("Infinity".into()),
        [0xf0, 0] => return Ok("-Infinity".into()),
        [0x40, 0] => "-".to_string(),
        _ => String::new(),
    };
    let groups = (0..count).map(|_| data.i16()).collect::<Result<Vec<_>>>()?;
    let group = |power: i32| usize::try_from(weight - power).ok().and_then(|at| groups.get(at)).copied().unwrap_or(0);
    let _ = write!(number, "{}", group(weight.max(0)));
    for power in (0..weight).rev() {
        let _ = write!(number, "{:04}", group(power));
    }
    if let Ok(scale @ 1..) = usize::try_from(scale) {
        number.push('.');
        let end = number.len() + scale;
        for power in 1..=scale.div_ceil(4) as i32 {
            let _ = write!(number, "{:04}", group(-power));
        }
        number.truncate(end);
    }
    // PostgreSQL knows larger numbers than Rust does.
    Ok(number.parse().map_or(Value::Text(number), Value::Decimal))
}

/// `1 year 2 mons 3 days 04:05:06.789`, like psql.
fn interval(months: i32, days: i32, microseconds: i64) -> String {
    let mut parts = Vec::new();
    let mut unit = |n: i32, one: &str, many: &str| {
        if n != 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    };
    unit(months / 12, "year", "years");
    unit(months % 12, "mon", "mons");
    unit(days, "day", "days");
    if microseconds != 0 || parts.is_empty() {
        let us = microseconds.unsigned_abs();
        let (secs, fraction) = (us / 1_000_000, us % 1_000_000);
        let mut time = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
        if fraction != 0 {
            time.push_str(format!(".{fraction:06}").trim_end_matches('0'));
        }
        parts.push(format!("{}{time}", if microseconds < 0 { "-" } else { "" }));
    }
    parts.join(" ")
}

/// `192.168.0.1`, or `10.0.0.0/8`.
fn address(data: &mut Data) -> Result<String> {
    let [_family, bits, is_network, length] = data.array()?;
    let address = match length {
        4 => IpAddr::from(data.array::<4>()?),
        _ => IpAddr::from(data.array::<16>()?),
    };
    let is_one = is_network == 0 && u32::from(bits) == u32::from(length) * 8;
    Ok(if is_one { address.to_string() } else { format!("{address}/{bits}") })
}

fn bits(data: &mut Data) -> Result<String> {
    let count = usize::try_from(data.i32()?).unwrap_or(0);
    let bytes = data.bytes(count.div_ceil(8))?;
    Ok((0..count).map(|at| if bytes[at / 8] & (0x80 >> (at % 8)) == 0 { '0' } else { '1' }).collect())
}

/// Lists can be nested, as long as all have the same length.
fn array(kind: &PgTypeInfo, data: &mut Data) -> Result<Json> {
    fn items(kind: &PgTypeInfo, lengths: &[i32], data: &mut Data) -> Result<Json> {
        match lengths {
            [] => Ok(data.item()?.map(|bytes| value(kind, bytes)).transpose()?.unwrap_or_default().to_json()),
            [length, inner @ ..] => (0..*length).map(|_| items(kind, inner, data)).collect(),
        }
    }
    let (dimensions, _has_nulls, _type) = (data.i32()?, data.i32()?, data.i32()?);
    let mut lengths = Vec::new();
    for _ in 0..dimensions {
        let (length, _first) = (data.i32()?, data.i32()?);
        lengths.push(length);
    }
    if lengths.is_empty() { Ok(Json::Array(Vec::new())) } else { items(kind, &lengths, data) }
}

/// `[1,5)`: from 1 to 4.
fn range(kind: &PgTypeInfo, data: &mut Data) -> Result<String> {
    let [flags] = data.array()?;
    let is = |flag: u8| flags & flag != 0;
    if is(1) {
        return Ok("empty".into());
    }
    let mut end = |is_open: bool| -> Result<String> {
        let bytes = if is_open { None } else { data.item()? };
        let value = bytes.map(|bytes| value(kind, bytes)).transpose()?.unwrap_or_default();
        Ok(match value.to_json() {
            Json::Null => String::new(),
            Json::String(text) if text.is_empty() || text.contains([',', '(', ')', '[', ']', '"', '\\']) => in_quotes(&text),
            Json::String(text) => text,
            other => other.to_string(),
        })
    };
    let (from, to) = (end(is(8))?, end(is(16))?);
    Ok(format!("{}{from},{to}{}", if is(2) { '[' } else { '(' }, if is(4) { ']' } else { ')' }))
}

/// The columns of a composite type.
fn record(fields: &[(String, PgTypeInfo)], data: &mut Data) -> Result<Json> {
    let _count = data.i32()?;
    let mut record = Map::new();
    for (name, kind) in fields {
        let _type = data.i32()?;
        let field = data.item()?.map(|bytes| value(kind, bytes)).transpose()?;
        record.insert(name.clone(), field.unwrap_or_default().to_json());
    }
    Ok(Json::Object(record))
}

fn hstore(data: &mut Data) -> Result<Json> {
    let count = data.i32()?;
    let mut entries = Map::new();
    for _ in 0..count {
        let key = text(data.item()?.unwrap_or_default())?;
        let value = data.item()?.map(text).transpose()?;
        entries.insert(key, value.into());
    }
    Ok(Json::Object(entries))
}

/// The type of the extension `pgvector`.
fn vector(data: &mut Data) -> Result<Json> {
    let (length, _unused) = (data.i16()?, data.i16()?);
    (0..length).map(|_| Ok(Json::from(f32::from_be_bytes(data.array()?)))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals() {
        assert_eq!(interval(14, 3, 14_706_789_000), "1 year 2 mons 3 days 04:05:06.789");
        assert_eq!(interval(0, 0, 0), "00:00:00");
        assert_eq!(interval(0, 1, -60_000_000), "1 day -00:01:00");
    }

    #[test]
    fn infinity_is_a_time() {
        assert_eq!([datetime(i64::MAX), datetime(i64::MIN)], [DateTime::<Utc>::MAX_UTC, DateTime::<Utc>::MIN_UTC]);
        assert_eq!([date(i32::MAX), date(i32::MIN)], [NaiveDate::MAX, NaiveDate::MIN]);
        assert_eq!(datetime(-1).to_string(), "1999-12-31 23:59:59.999999 UTC");
        assert_eq!([date(0), date(-1)].map(|day| day.to_string()), ["2000-01-01", "1999-12-31"]);
    }

    #[test]
    fn vectors() {
        let bytes = [&[0, 2, 0, 0][..], &0.5f32.to_be_bytes(), &(-2f32).to_be_bytes()].concat();
        assert_eq!(vector(&mut Data(&bytes)).unwrap(), serde_json::json!([0.5, -2.0]));
        assert!(vector(&mut Data(&bytes[..9])).is_err());
    }
}
