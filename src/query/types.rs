//! Date, time and GUID columns, stored as text in the formats that Entity Framework Core and
//! Microsoft.Data.Sqlite use on SQLite, so that a database either one wrote reads back the
//! same. Dates and times without an offset sort as text in time order. Decimals and times with
//! an offset do not: their [`ValueKind`] makes queries on SQLite compare what they stand for.

use super::{FromValue, SqlValue, Value, ValueKind};

/// The fraction of a second in .NET ticks of 100 nanoseconds: `.FFFFFFF` drops trailing
/// zeros and is empty for a whole second, `.fffffff` always has seven digits.
#[cfg(feature = "chrono")]
fn fraction(nanoseconds: u32, trim: bool) -> String {
    // A leap second counts its nanoseconds from 1,000,000,000 in chrono.
    let ticks = nanoseconds % 1_000_000_000 / 100;
    if ticks == 0 && trim {
        return String::new();
    }
    let digits = format!("{ticks:07}");
    let digits = if trim { digits.trim_end_matches('0') } else { &digits };
    format!(".{digits}")
}

#[cfg(feature = "chrono")]
mod chrono_types {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};

    use super::{FromValue, SqlValue, Value, ValueKind, fraction};

    /// `yyyy-MM-dd HH:mm:ss.FFFFFFF`, the format of a .NET `DateTime`.
    fn date_time_text(value: &NaiveDateTime) -> String {
        format!("{}{}", value.format("%Y-%m-%d %H:%M:%S"), fraction(value.nanosecond(), true))
    }

    /// Reads `yyyy-MM-dd HH:mm:ss` with an optional fraction, also with `T` between the date
    /// and the time as in ISO 8601, and with a trailing `Z`.
    fn parse_date_time(text: &str) -> Option<NaiveDateTime> {
        let text = text.trim().trim_end_matches('Z');
        ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"]
            .iter()
            .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
    }

    /// Reads a date and time with an offset such as `+02:00`, or `Z` for UTC.
    pub(crate) fn parse_with_offset(text: &str) -> Option<DateTime<FixedOffset>> {
        let text = text.trim();
        let text = match text.strip_suffix('Z') {
            Some(utc) => format!("{utc}+00:00"),
            None => text.to_owned(),
        };
        ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%dT%H:%M:%S%.f%:z"]
            .iter()
            .find_map(|format| DateTime::parse_from_str(&text, format).ok())
    }

    fn text(value: Value) -> Result<String, Value> {
        match value {
            Value::Text(text) => Ok(text),
            other => Err(other),
        }
    }

    /// Converts a text column with `parse`, or gives the value back.
    fn parsed<T>(value: Value, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, Value> {
        let text = text(value)?;
        parse(&text).ok_or(Value::Text(text))
    }

    /// Stored as `yyyy-MM-dd HH:mm:ss.FFFFFFF`, like a `DateTime`.
    impl SqlValue<NaiveDateTime> for NaiveDateTime {
        fn to_value(&self) -> Value {
            Value::Text(date_time_text(self))
        }
    }

    impl FromValue for NaiveDateTime {
        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_date_time)
        }
    }

    /// Stored as the UTC time without an offset, like a `DateTime` in UTC, which is how
    /// Entity Framework stores one.
    impl SqlValue<DateTime<Utc>> for DateTime<Utc> {
        fn to_value(&self) -> Value {
            Value::Text(date_time_text(&self.naive_utc()))
        }
    }

    /// Reads a time without an offset as UTC, and converts one with an offset to UTC.
    impl FromValue for DateTime<Utc> {
        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, |text| match parse_date_time(text) {
                Some(naive) => Some(naive.and_utc()),
                None => parse_with_offset(text).map(|time| time.with_timezone(&Utc)),
            })
        }
    }

    /// Stored as `yyyy-MM-dd HH:mm:ss.FFFFFFFzzz`, like a `DateTimeOffset`.
    impl SqlValue<DateTime<FixedOffset>> for DateTime<FixedOffset> {
        fn to_value(&self) -> Value {
            Value::Text(format!("{}{}", date_time_text(&self.naive_local()), self.format("%:z")))
        }
    }

    impl FromValue for DateTime<FixedOffset> {
        const KIND: ValueKind = ValueKind::Instant;

        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_with_offset)
        }
    }

    /// Stored as `yyyy-MM-dd`, like a `DateOnly`.
    impl SqlValue<NaiveDate> for NaiveDate {
        fn to_value(&self) -> Value {
            Value::Text(self.format("%Y-%m-%d").to_string())
        }
    }

    impl FromValue for NaiveDate {
        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, |text| NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok())
        }
    }

    /// Stored as `HH:mm:ss`, or `HH:mm:ss.fffffff` with a fraction, like a `TimeOnly`.
    impl SqlValue<NaiveTime> for NaiveTime {
        fn to_value(&self) -> Value {
            let fraction = if fraction(self.nanosecond(), true).is_empty() { String::new() } else { fraction(self.nanosecond(), false) };
            Value::Text(format!("{}{fraction}", self.format("%H:%M:%S")))
        }
    }

    impl FromValue for NaiveTime {
        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, |text| {
                ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|format| NaiveTime::parse_from_str(text.trim(), format).ok())
            })
        }
    }
}

#[cfg(all(feature = "chrono", any(feature = "db-sqlite", feature = "db-sqlite-async")))]
pub(crate) use chrono_types::parse_with_offset;

#[cfg(feature = "uuid")]
mod uuid_types {
    use uuid::Uuid;

    use super::{FromValue, SqlValue, Value};

    /// Stored as uppercase text, as Entity Framework stores a `Guid` on SQLite.
    impl SqlValue<Uuid> for Uuid {
        fn to_value(&self) -> Value {
            let mut buffer = Uuid::encode_buffer();
            Value::Text(self.hyphenated().encode_upper(&mut buffer).to_owned())
        }
    }

    /// Reads text in any case, or 16 bytes in the order of .NET's `Guid.ToByteArray`, which
    /// Microsoft.Data.Sqlite writes for a `Guid` bound as a blob.
    impl FromValue for Uuid {
        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            match value {
                Value::Text(text) => Uuid::parse_str(text.trim()).map_err(|_| Value::Text(text)),
                Value::Blob(bytes) => match <[u8; 16]>::try_from(bytes.as_slice()) {
                    Ok(array) => Ok(Uuid::from_bytes_le(array)),
                    Err(_) => Err(Value::Blob(bytes)),
                },
                other => Err(other),
            }
        }
    }
}

#[cfg(feature = "rust_decimal")]
mod decimal_types {
    use std::str::FromStr;

    use rust_decimal::Decimal;
    use rust_decimal::prelude::FromPrimitive;

    use super::{FromValue, SqlValue, Value, ValueKind};

    /// The text of a decimal in the database, with at least one digit after the point.
    pub(crate) fn decimal_text(number: Decimal) -> String {
        let text = number.normalize().to_string();
        if text.contains('.') { text } else { format!("{text}.0") }
    }

    /// Reads a decimal, also with an exponent, as .NET does.
    pub(crate) fn parse_decimal(text: &str) -> Option<Decimal> {
        let text = text.trim();
        Decimal::from_str(text).or_else(|_| Decimal::from_scientific(text)).ok()
    }

    /// The decimal that a floating-point number was written as: `0.1` and not the binary
    /// fraction closest to it, as Microsoft.Data.Sqlite reads a `decimal` from a real.
    pub(crate) fn decimal_from_f64(number: f64) -> Option<Decimal> {
        Decimal::from_f64(number)
    }

    /// Stored as text with at least one decimal, `0.0###…`, as Entity Framework stores a
    /// `decimal` on SQLite: `1.0`, `12.5`, `-0.25`.
    impl SqlValue<Decimal> for Decimal {
        fn to_value(&self) -> Value {
            Value::Text(decimal_text(*self))
        }
    }

    /// Reads text, and also integers and reals for a column that stores numbers.
    impl FromValue for Decimal {
        const KIND: ValueKind = ValueKind::Decimal;

        const SQL_TYPE: &'static str = "TEXT";

        fn from_value(value: Value) -> Result<Self, Value> {
            match value {
                Value::Text(text) => parse_decimal(&text).ok_or(Value::Text(text)),
                Value::Int(number) => Ok(Decimal::from(number)),
                Value::Float(number) => decimal_from_f64(number).ok_or(Value::Float(number)),
                other => Err(other),
            }
        }
    }
}

#[cfg(all(feature = "rust_decimal", any(feature = "db-sqlite", feature = "db-sqlite-async")))]
pub(crate) use decimal_types::{decimal_from_f64, decimal_text, parse_decimal};
