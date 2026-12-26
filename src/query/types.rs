//! Date, time and GUID columns, stored as text in the formats that Entity Framework Core and
//! Microsoft.Data.Sqlite use on SQLite, so that a database either one wrote reads back the
//! same. Dates and times without an offset sort as text in time order. Decimals and times with
//! an offset do not: their [`ValueKind`] makes queries on SQLite compare what they stand for.

use super::{FromValue, SqlValue, Value, ValueKind};

#[cfg(feature = "time")]
mod time_types {
    use time::format_description::FormatDescriptionV3;
    use time::macros::format_description;
    use time::{Date, Duration, Month, OffsetDateTime, PlainDateTime, Time, UtcDateTime, UtcOffset, Weekday};

    use super::{FromValue, SqlValue, Value, ValueKind};

    const DATE: FormatDescriptionV3<'_> = format_description!(version = 3, "[year]-[month padding:none]-[day padding:none]");
    const TIME: FormatDescriptionV3<'_> =
        format_description!(version = 3, "[hour padding:none]:[minute padding:none][optional [:[second padding:none][optional [.[subsecond]]]]]");
    const OFFSET: FormatDescriptionV3<'_> = format_description!(version = 3, "[offset_hour sign:mandatory][optional [:]][offset_minute]");

    /// `yyyy-MM-dd`, the format of a .NET `DateOnly`.
    fn date_text(date: Date) -> String {
        let (year, month, day) = date.to_calendar_date();
        let sign = if year < 0 { "-" } else { "" };
        format!("{sign}{:04}-{:02}-{day:02}", year.unsigned_abs(), u8::from(month))
    }

    /// `HH:mm:ss`, with the seven digits of .NET's ticks of 100 nanoseconds after it unless they
    /// are all zero: `.fffffff`, or `.FFFFFFF` without the zeros at the end with `trim`.
    fn time_text(time: Time, trim: bool) -> String {
        let (hour, minute, second, nanosecond) = time.as_hms_nano();
        let text = format!("{hour:02}:{minute:02}:{second:02}");
        match nanosecond / 100 {
            0 => text,
            ticks if trim => format!("{text}.{ticks:07}").trim_end_matches('0').to_owned(),
            ticks => format!("{text}.{ticks:07}"),
        }
    }

    /// `yyyy-MM-dd HH:mm:ss.FFFFFFF`, the format of a .NET `DateTime`.
    fn date_time_text(date: Date, time: Time) -> String {
        format!("{} {}", date_text(date), time_text(time, true))
    }

    fn parse_date(text: &str) -> Option<Date> {
        Date::parse(text.trim(), &DATE).ok()
    }

    /// Reads `HH:mm:ss` with an optional fraction, or `HH:mm`.
    fn parse_time(text: &str) -> Option<Time> {
        Time::parse(text.trim(), &TIME).ok()
    }

    /// Reads a date and a time, also with `T` between them as in ISO 8601, and with a trailing
    /// `Z`.
    fn parse_date_time(text: &str) -> Option<PlainDateTime> {
        let (date, time) = text.trim().trim_end_matches('Z').split_once([' ', 'T'])?;
        Some(PlainDateTime::new(parse_date(date)?, parse_time(time)?))
    }

    /// Reads a date and time with an offset such as `+02:00`, or `Z` for UTC.
    pub(crate) fn parse_with_offset(text: &str) -> Option<OffsetDateTime> {
        let text = text.trim();
        if text.ends_with('Z') {
            return parse_date_time(text).map(PlainDateTime::assume_utc);
        }
        let (date, time) = text.split_once([' ', 'T'])?;
        // One without an offset is in UTC, as from Entity Framework 10 on.
        let Some(place) = time.find(['+', '-']) else {
            return parse_date_time(text).map(PlainDateTime::assume_utc);
        };
        let (time, offset) = time.split_at(place);
        Some(OffsetDateTime::new_in_offset(parse_date(date)?, parse_time(time)?, UtcOffset::parse(offset, &OFFSET).ok()?))
    }

    /// Reads the date and time of any of the types here, as its own offset has them. A `Time` is on some day.
    #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
    pub(crate) fn parse_local(text: &str) -> Option<PlainDateTime> {
        let of_offset = || parse_with_offset(text).map(|time| PlainDateTime::new(time.date(), time.time()));
        let of_time = || parse_time(text).map(|time| PlainDateTime::new(Date::MIN, time));
        parse_date_time(text).or_else(of_offset).or_else(of_time)
    }

    /// Converts a text column with `parse`, or gives the value back.
    fn parsed<T>(value: Value, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, Value> {
        match value {
            Value::Text(text) => parse(&text).ok_or(Value::Text(text)),
            other => Err(other),
        }
    }

    /// Stored as `yyyy-MM-dd HH:mm:ss.FFFFFFF`, like a `DateTime`.
    impl SqlValue<PlainDateTime> for PlainDateTime {
        fn to_value(&self) -> Value {
            Value::Text(date_time_text(self.date(), self.time()))
        }
    }

    impl FromValue for PlainDateTime {
        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::DateTime;

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_date_time)
        }
    }

    /// Stored without an offset, like a `DateTime` in UTC, which is how Entity Framework stores
    /// one.
    impl SqlValue<UtcDateTime> for UtcDateTime {
        fn to_value(&self) -> Value {
            Value::Text(date_time_text(self.date(), self.time()))
        }
    }

    /// Reads a time without an offset as UTC, and converts one with an offset to UTC.
    impl FromValue for UtcDateTime {
        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::Instant;

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, |text| match parse_date_time(text) {
                Some(time) => Some(time.as_utc()),
                None => parse_with_offset(text)?.checked_to_utc(),
            })
        }
    }

    /// Stored as `yyyy-MM-dd HH:mm:ss.FFFFFFFzzz`, like a `DateTimeOffset`. The text has no
    /// seconds of an offset, as in .NET, so a time whose offset has some is stored as the same
    /// moment in the offset without them.
    impl SqlValue<OffsetDateTime> for OffsetDateTime {
        fn to_value(&self) -> Value {
            let (hours, minutes, _) = self.offset().as_hms();
            let whole = UtcOffset::from_hms(hours, minutes, 0).ok().and_then(|offset| self.checked_to_offset(offset)).unwrap_or(*self);
            let sign = if whole.offset().is_negative() { '-' } else { '+' };
            let text = date_time_text(whole.date(), whole.time());
            Value::Text(format!("{text}{sign}{:02}:{:02}", hours.unsigned_abs(), minutes.unsigned_abs()))
        }
    }

    impl FromValue for OffsetDateTime {
        const KIND: ValueKind = ValueKind::Instant;

        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::Instant;

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_with_offset)
        }
    }

    /// Stored as `yyyy-MM-dd`, like a `DateOnly`.
    impl SqlValue<Date> for Date {
        fn to_value(&self) -> Value {
            Value::Text(date_text(*self))
        }
    }

    impl FromValue for Date {
        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::Date;

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_date)
        }
    }

    /// The 100 nanoseconds in `duration`, the ticks of a .NET `TimeSpan`.
    fn ticks_of(duration: Duration) -> i128 {
        duration.whole_nanoseconds() / 100
    }

    /// `[-][d.]hh:mm:ss[.fffffff]`, the format of a .NET `TimeSpan`.
    pub(crate) fn duration_text(duration: Duration) -> String {
        let ticks = ticks_of(duration);
        let (seconds, fraction) = (ticks.unsigned_abs() / 10_000_000, ticks.unsigned_abs() % 10_000_000);
        let (days, hours, minutes) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);
        let sign = if ticks < 0 { "-" } else { "" };
        let days = if days > 0 { format!("{days}.") } else { String::new() };
        let fraction = if fraction > 0 { format!(".{fraction:07}") } else { String::new() };
        format!("{sign}{days}{hours:02}:{minutes:02}:{:02}{fraction}", seconds % 60)
    }

    /// Reads the same, also without the seconds.
    pub(crate) fn parse_duration(text: &str) -> Option<Duration> {
        let text = text.trim();
        let (is_negative, text) = text.strip_prefix('-').map_or((false, text), |text| (true, text));
        let (hours, rest) = text.split_once(':')?;
        let (days, hours) = hours.split_once('.').unwrap_or(("0", hours));
        // A sign, which `parse` takes, is none of a part.
        let time = parse_time(&format!("{hours}:{rest}"))?;
        let days = days.bytes().all(|byte| byte.is_ascii_digit()).then(|| days.parse::<i64>().ok()).flatten()?;
        let duration = Duration::seconds(days.checked_mul(86_400)?).checked_add(time - Time::MIDNIGHT)?;
        Some(if is_negative { -duration } else { duration })
    }

    /// Stored as `[-][d.]hh:mm:ss[.fffffff]`, like a `TimeSpan`.
    impl SqlValue<Duration> for Duration {
        fn to_value(&self) -> Value {
            Value::Text(duration_text(*self))
        }
    }

    impl FromValue for Duration {
        const KIND: ValueKind = ValueKind::Duration;

        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::Duration;

        const SQL_ZERO: Option<&'static str> = Some("'00:00:00'");

        fn from_value(value: Value) -> Result<Self, Value> {
            // What a database calculates that has no type for more than 838 hours.
            if let Value::Int(microseconds) = value {
                return Ok(Duration::microseconds(microseconds));
            }
            parsed(value, parse_duration)
        }
    }

    /// Calculations with the texts of the types here. Each keeps the type of its date or time, and has no result where
    /// Rust panics, or outside of the years of a .NET `DateTime`.
    #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
    pub(crate) mod math {
        use time::util::days_in_month;
        use time::{Date, Duration, Month, OffsetDateTime, PlainDateTime, Time};

        use super::{SqlValue, Value, parse_date, parse_date_time, parse_time, parse_with_offset, ticks_of};

        #[derive(Clone, Copy)]
        enum Stored {
            Date(Date),
            Time(Time),
            Plain(PlainDateTime),
            Offset(OffsetDateTime),
        }

        impl Stored {
            fn parse(text: &str) -> Option<Self> {
                let plain = || parse_date_time(text).map(Stored::Plain);
                let offset = || parse_with_offset(text).map(Stored::Offset);
                plain().or_else(offset).or_else(|| parse_date(text).map(Stored::Date)).or_else(|| parse_time(text).map(Stored::Time))
            }

            fn text(self) -> Option<String> {
                let (date, value) = match self {
                    Stored::Date(date) => (Some(date), date.to_value()),
                    Stored::Time(time) => (None, time.to_value()),
                    Stored::Plain(time) => (Some(time.date()), time.to_value()),
                    Stored::Offset(time) => (Some(time.date()), time.to_value()),
                };
                match value {
                    Value::Text(text) if date.is_none_or(|date| (1..=9999).contains(&date.year())) => Some(text),
                    _ => None,
                }
            }
        }

        pub(crate) fn after(time: &str, duration: Duration) -> Option<String> {
            let time = match Stored::parse(time)? {
                Stored::Date(date) => Stored::Date(date.checked_add(duration)?),
                Stored::Time(time) => Stored::Time(time + duration),
                Stored::Plain(time) => Stored::Plain(time.checked_add(duration)?),
                Stored::Offset(time) => Stored::Offset(time.checked_add(duration)?),
            };
            time.text()
        }

        /// The duration from `earlier` to `later`. One without an offset is in UTC beside one with an offset.
        pub(crate) fn between(later: &str, earlier: &str) -> Option<Duration> {
            let utc = PlainDateTime::assume_utc;
            Some(match (Stored::parse(later)?, Stored::parse(earlier)?) {
                (Stored::Date(later), Stored::Date(earlier)) => later - earlier,
                (Stored::Time(later), Stored::Time(earlier)) => later - earlier,
                (Stored::Plain(later), Stored::Plain(earlier)) => later - earlier,
                (Stored::Offset(later), Stored::Offset(earlier)) => later - earlier,
                (Stored::Plain(later), Stored::Offset(earlier)) => utc(later) - earlier,
                (Stored::Offset(later), Stored::Plain(earlier)) => later - utc(earlier),
                _ => return None,
            })
        }

        pub(crate) fn add_months(time: &str, months: i64) -> Option<String> {
            let moved = |date: Date| {
                let month = (i64::from(date.year()) * 12 + i64::from(u8::from(date.month())) - 1).checked_add(months)?;
                let year = i32::try_from(month.div_euclid(12)).ok().filter(|year| (1..=9999).contains(year))?;
                let month = Month::try_from(month.rem_euclid(12) as u8 + 1).ok()?;
                Date::from_calendar_date(year, month, date.day().min(days_in_month(month, year))).ok()
            };
            let time = match Stored::parse(time)? {
                Stored::Date(date) => Stored::Date(moved(date)?),
                Stored::Plain(time) => Stored::Plain(time.replace_date(moved(time.date())?)),
                Stored::Offset(time) => Stored::Offset(time.replace_date(moved(time.date())?)),
                Stored::Time(_) => return None,
            };
            time.text()
        }

        pub(crate) fn ticks(duration: Duration) -> Option<i64> {
            i64::try_from(ticks_of(duration)).ok()
        }

        pub(crate) fn from_ticks(ticks: i64) -> Duration {
            Duration::seconds(ticks / 10_000_000) + Duration::nanoseconds(ticks % 10_000_000 * 100)
        }
    }

    /// Stored as its number from 1 to 12, as `month()` of a column returns it.
    impl SqlValue<Month> for Month {
        fn to_value(&self) -> Value {
            Value::Int(i64::from(u8::from(*self)))
        }
    }

    impl FromValue for Month {
        const SQL_TYPE: &'static str = "INTEGER";

        const STORE: crate::query::StoreType = crate::query::StoreType::Int32;

        fn from_value(value: Value) -> Result<Self, Value> {
            u8::from_value(value).and_then(|number| Month::try_from(number).map_err(|_| Value::Int(number.into())))
        }
    }

    /// Stored as its number from 0 for Sunday to 6, like a `DayOfWeek`, as `weekday()` of a column returns it.
    impl SqlValue<Weekday> for Weekday {
        fn to_value(&self) -> Value {
            Value::Int(i64::from(self.number_days_from_sunday()))
        }
    }

    impl FromValue for Weekday {
        const SQL_TYPE: &'static str = "INTEGER";

        const STORE: crate::query::StoreType = crate::query::StoreType::Int32;

        fn from_value(value: Value) -> Result<Self, Value> {
            match u8::from_value(value)? {
                number @ 0..=6 => Ok(Weekday::Sunday.nth_next(number)),
                number => Err(Value::Int(number.into())),
            }
        }
    }

    /// Stored as `HH:mm:ss`, or `HH:mm:ss.fffffff` with a fraction, like a `TimeOnly`.
    impl SqlValue<Time> for Time {
        fn to_value(&self) -> Value {
            Value::Text(time_text(*self, false))
        }
    }

    impl FromValue for Time {
        const SQL_TYPE: &'static str = "TEXT";

        const STORE: crate::query::StoreType = crate::query::StoreType::Time;

        fn from_value(value: Value) -> Result<Self, Value> {
            parsed(value, parse_time)
        }
    }
}

#[cfg(all(feature = "time", any(feature = "db-sqlite", feature = "db-sqlite-async")))]
pub(crate) use time_types::{duration_text, math, parse_duration, parse_local, parse_with_offset};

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

        const STORE: crate::query::StoreType = crate::query::StoreType::Uuid;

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

        const STORE: crate::query::StoreType = crate::query::StoreType::Decimal;

        const SQL_ZERO: Option<&'static str> = Some("'0.0'");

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
