//! Values of SQL Server, as `tiberius` has them.

use std::borrow::Cow;

use tiberius::{ColumnData, ToSql, time as tds};

use super::stored_times::{DAY, date_text, date_time_text, days_of, time_text};
use super::{QueryError, Value};

/// A parameter of a statement.
pub(crate) struct Parameter<'a>(pub(crate) &'a Value);

impl ToSql for Parameter<'_> {
    fn to_sql(&self) -> ColumnData<'_> {
        match self.0 {
            Value::Null => ColumnData::String(None),
            Value::Bool(flag) => ColumnData::Bit(Some(*flag)),
            Value::Int(number) => ColumnData::I64(Some(*number)),
            Value::Float(number) => ColumnData::F64(Some(*number)),
            Value::Text(text) => ColumnData::String(Some(Cow::Borrowed(text))),
            Value::Blob(bytes) => ColumnData::Binary(Some(Cow::Borrowed(bytes))),
        }
    }
}

/// The ticks of 100 nanoseconds of a time with fewer or more digits.
fn ticks(time: tds::Time) -> i64 {
    let digits = 7 - i32::from(time.scale());
    let count = time.increments() as i64;
    if digits >= 0 { count * 10i64.pow(digits.unsigned_abs()) } else { count / 10i64.pow(digits.unsigned_abs()) }
}

/// Puts the last of seven digits, which the microseconds do not have, into the text of a time.
fn with_ticks(text: String, ticks: i64) -> String {
    match ticks.rem_euclid(10) {
        0 => text,
        digit if text.contains('.') => format!("{}{digit}", &text[..text.len() - 1]),
        digit => format!("{text}.000000{digit}"),
    }
}

/// The days from 2000-01-01 to the first one of the calendar.
fn first_day() -> i64 {
    days_of(1, 1, 1)
}

/// The ticks of a date and time from 2000-01-01 on.
fn ticks_of(time: tds::DateTime2) -> i64 {
    (first_day() + i64::from(time.date().days())) * DAY * 10 + ticks(time.time())
}

fn moment(ticks: i64) -> String {
    with_ticks(date_time_text(ticks.div_euclid(10)), ticks)
}

/// A decimal without the zeros that its column adds, at least one digit after a point, as Entity Framework writes them.
fn decimal(value: i128, scale: u8) -> String {
    let (sign, digits) = (if value < 0 { "-" } else { "" }, value.unsigned_abs().to_string());
    let scale = usize::from(scale);
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    let fraction = fraction.trim_end_matches('0');
    format!("{sign}{whole}.{}", if fraction.is_empty() { "0" } else { fraction })
}

pub(crate) fn decode(value: &ColumnData<'_>) -> Result<Value, QueryError> {
    let text = |text: String| Value::Text(text);
    let value = match value {
        ColumnData::U8(number) => number.map(|number| Value::Int(number.into())),
        ColumnData::I16(number) => number.map(|number| Value::Int(number.into())),
        ColumnData::I32(number) => number.map(|number| Value::Int(number.into())),
        ColumnData::I64(number) => number.map(Value::Int),
        ColumnData::F32(number) => number.map(|number| Value::Float(number.into())),
        ColumnData::F64(number) => number.map(Value::Float),
        ColumnData::Bit(flag) => flag.map(|flag| Value::Int(flag.into())),
        ColumnData::String(found) => found.as_ref().map(|found| text(found.to_string())),
        ColumnData::Guid(guid) => guid.map(|guid| text(guid.hyphenated().to_string().to_uppercase())),
        ColumnData::Binary(bytes) => bytes.as_ref().map(|bytes| Value::Blob(bytes.to_vec())),
        ColumnData::Numeric(number) => number.map(|number| text(decimal(number.value(), number.scale()))),
        ColumnData::Xml(xml) => xml.as_ref().map(|xml| text(xml.to_string())),
        // Three hundredths of a second, which .NET rounds to milliseconds.
        ColumnData::DateTime(time) => time.map(|time| {
            let milliseconds = (i64::from(time.seconds_fragments()) * 10 + 1) / 3;
            text(date_time_text((days_of(1900, 1, 1) + i64::from(time.days())) * DAY + milliseconds * 1_000))
        }),
        ColumnData::SmallDateTime(time) => time.map(|time| {
            let minutes = i64::from(time.seconds_fragments());
            text(date_time_text((days_of(1900, 1, 1) + i64::from(time.days())) * DAY + minutes * 60_000_000))
        }),
        ColumnData::Time(time) => time.map(|time| text(with_ticks(time_text(ticks(time) / 10), ticks(time)))),
        ColumnData::Date(date) => date.map(|date| text(date_text(first_day() + i64::from(date.days())))),
        ColumnData::DateTime2(time) => time.map(|time| text(moment(ticks_of(time)))),
        // The server sends the time in UTC, and the minutes beside it.
        ColumnData::DateTimeOffset(time) => time.map(|time| {
            let minutes = i64::from(time.offset());
            let local = moment(ticks_of(time.datetime2()) + minutes * 600_000_000);
            text(format!("{local}{}{:02}:{:02}", if minutes < 0 { '-' } else { '+' }, minutes.abs() / 60, minutes.abs() % 60))
        }),
    };
    Ok(value.unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_each_type() {
        let text = |text: &str| Value::Text(text.to_owned());
        // 2024-02-29 is day 738,944 of the calendar, from 0.
        let (date, time) = (tds::Date::new(738_944), |count, scale| tds::Time::new(count, scale));
        for (data, expected) in [
            (ColumnData::U8(Some(255)), Value::Int(255)),
            (ColumnData::Bit(Some(true)), Value::Int(1)),
            (ColumnData::I32(None), Value::Null),
            (ColumnData::Numeric(Some(tds_numeric(12_500, 3))), text("12.5")),
            (ColumnData::Numeric(Some(tds_numeric(-5, 2))), text("-0.05")),
            (ColumnData::Numeric(Some(tds_numeric(100, 0))), text("100.0")),
            (ColumnData::Date(Some(date)), text("2024-02-29")),
            (ColumnData::Time(Some(time(306_000_000_000, 7))), text("08:30:00")),
            (ColumnData::Time(Some(time(863_999_999_999, 7))), text("23:59:59.9999999")),
            (ColumnData::Time(Some(time(30_600_001, 3))), text("08:30:00.0010000")),
            (ColumnData::DateTime2(Some(tds::DateTime2::new(date, time(1, 7)))), text("2024-02-29 00:00:00.0000001")),
            (ColumnData::DateTimeOffset(Some(tds::DateTimeOffset::new(tds::DateTime2::new(date, time(0, 0)), -90))), text("2024-02-28 22:30:00-01:30")),
            (ColumnData::DateTime(Some(tds::DateTime::new(45_349, 299))), text("2024-02-29 00:00:00.9970000")),
        ] {
            assert_eq!(decode(&data).unwrap(), expected, "{data:?}");
        }
    }

    fn tds_numeric(value: i128, scale: u8) -> tiberius::numeric::Numeric {
        tiberius::numeric::Numeric::new_with_scale(value, scale)
    }
}
