//! Values in the binary format of PostgreSQL. A `Value` has dates, GUIDs and decimals as text, in the formats of
//! Entity Framework on SQLite, and here they become what the type of the column or parameter needs, and back.

use super::{QueryError, Value};

/// The numbers of the types that are no plain text.
pub(crate) mod oid {
    pub(crate) const UNKNOWN: u32 = 0;
    pub(crate) const BOOL: u32 = 16;
    pub(crate) const BYTEA: u32 = 17;
    pub(crate) const INT8: u32 = 20;
    pub(crate) const INT2: u32 = 21;
    pub(crate) const INT4: u32 = 23;
    pub(crate) const OID: u32 = 26;
    pub(crate) const FLOAT4: u32 = 700;
    pub(crate) const FLOAT8: u32 = 701;
    pub(crate) const DATE: u32 = 1082;
    pub(crate) const TIME: u32 = 1083;
    pub(crate) const TIMESTAMP: u32 = 1114;
    pub(crate) const TIMESTAMPTZ: u32 = 1184;
    pub(crate) const INTERVAL: u32 = 1186;
    pub(crate) const NUMERIC: u32 = 1700;
    pub(crate) const UUID: u32 = 2950;
    pub(crate) const JSONB: u32 = 3802;
}

/// The type in which a parameter is announced. The server finds the one of a text by its place in the statement, and of a
/// `NULL`: they may be a date or a GUID.
pub(crate) fn announced(value: &Value) -> u32 {
    match value {
        Value::Null | Value::Text(_) => oid::UNKNOWN,
        Value::Bool(_) => oid::BOOL,
        Value::Int(_) => oid::INT8,
        Value::Float(_) => oid::FLOAT8,
        Value::Blob(_) => oid::BYTEA,
    }
}

const MICROSECOND: i64 = 1;
const SECOND: i64 = 1_000_000 * MICROSECOND;
const DAY: i64 = 86_400 * SECOND;

/// The days from 2000-01-01 to a day of the Gregorian calendar.
fn days_of(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 730_425
}

/// The year, month and day that is `days` after 2000-01-01.
fn date_of(days: i64) -> (i64, i64, i64) {
    let days = days + 730_425;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    (era * 400 + year + i64::from(month <= 2), month, day)
}

fn number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) { None } else { text.parse().ok() }
}

fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.trim().splitn(3, '-').map(number);
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let days = days_of(year, month, day);
    (date_of(days) == (year, month, day)).then_some(days)
}

/// The microseconds of `hh:mm[:ss[.fffffff]]`. A finer fraction is dropped, as Npgsql does.
fn parse_time(text: &str) -> Option<i64> {
    let mut parts = text.splitn(3, ':');
    let (hours, minutes) = (number(parts.next()?)?, number(parts.next()?)?);
    let (seconds, fraction) = match parts.next() {
        Some(seconds) => seconds.split_once('.').unwrap_or((seconds, "0")),
        None => ("0", "0"),
    };
    let fraction = number(&format!("{:0<6}", fraction.get(..fraction.len().min(6))?))?;
    (hours < 24 && minutes < 60).then_some(((hours * 60 + minutes) * 60 + number(seconds)?) * SECOND + fraction)
}

/// The microseconds from 2000-01-01 on, as the text has them, and its offset from UTC if it has one.
fn parse_date_time(text: &str) -> Option<(i64, Option<i64>)> {
    let text = text.trim();
    let (date, time) = text.split_once([' ', 'T']).unwrap_or((text, "00:00:00"));
    let (time, offset) = if let Some(time) = time.strip_suffix('Z') {
        (time, Some(0))
    } else if let Some(place) = time.find(['+', '-']) {
        let (time, offset) = time.split_at(place);
        let minutes = parse_time(&offset[1..])?;
        (time, Some(if offset.starts_with('-') { -minutes } else { minutes }))
    } else {
        (time, None)
    };
    Some((parse_date(date)? * DAY + parse_time(time)?, offset))
}

/// The microseconds of a .NET `TimeSpan`, `[-][d.]hh:mm:ss[.fffffff]`.
fn parse_interval(text: &str) -> Option<i64> {
    let text = text.trim();
    let (sign, text) = text.strip_prefix('-').map_or((1, text), |text| (-1, text));
    let hours = &text[..text.find(':')?];
    let (days, time) = if hours.contains('.') { text.split_once('.')? } else { ("0", text) };
    Some(sign * (number(days)?.checked_mul(DAY)? + parse_time(time)?))
}

fn time_text(microseconds: i64) -> String {
    let (seconds, fraction) = (microseconds / SECOND, microseconds % SECOND);
    let text = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    if fraction == 0 { text } else { format!("{text}.{fraction:06}0") }
}

fn date_text(days: i64) -> String {
    let (year, month, day) = date_of(days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn date_time_text(microseconds: i64) -> String {
    format!("{} {}", date_text(microseconds.div_euclid(DAY)), time_text(microseconds.rem_euclid(DAY)))
}

fn interval_text(microseconds: i64) -> String {
    let (sign, length) = (if microseconds < 0 { "-" } else { "" }, microseconds.abs());
    let days = if length >= DAY { format!("{}.", length / DAY) } else { String::new() };
    format!("{sign}{days}{}", time_text(length % DAY))
}

/// A `numeric`: how many digits of base 10000 there are, the power of the first one, the sign, how many decimal places are
/// shown, and the digits.
fn encode_numeric(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    let (sign, digits) = text.strip_prefix('-').map_or((0u16, text.trim_start_matches('+')), |digits| (0x4000, digits));
    if text.eq_ignore_ascii_case("nan") {
        return Some([0, 0, 0xC000u16, 0].iter().flat_map(|part| part.to_be_bytes()).collect());
    }
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let is_number = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number(whole) || !is_number(fraction) || whole.len() + fraction.len() == 0 {
        return None;
    }
    let groups = |text: String| -> Vec<u16> { text.as_bytes().chunks(4).map(|chunk| chunk.iter().fold(0, |number, digit| number * 10 + u16::from(digit - b'0'))).collect() };
    let whole = whole.trim_start_matches('0');
    let mut all = groups(format!("{}{whole}", "0".repeat((4 - whole.len() % 4) % 4)));
    let mut weight = all.len() as i16 - 1;
    all.extend(groups(format!("{fraction}{}", "0".repeat((4 - fraction.len() % 4) % 4))));
    let leading = all.iter().take_while(|digit| **digit == 0).count();
    all.drain(..leading);
    weight -= leading as i16;
    while all.last() == Some(&0) {
        all.pop();
    }
    if all.is_empty() {
        weight = 0;
    }
    let sign = if all.is_empty() { 0 } else { sign };
    let head = [all.len() as u16, weight as u16, sign, u16::try_from(fraction.len()).ok()?];
    Some(head.into_iter().chain(all).flat_map(u16::to_be_bytes).collect())
}

fn decode_numeric(bytes: &[u8]) -> Option<String> {
    let mut parts = bytes.as_chunks::<2>().0.iter().map(|part| u16::from_be_bytes(*part));
    let (count, weight, sign, scale) = (parts.next()?, parts.next()? as i16, parts.next()?, usize::from(parts.next()?));
    match sign {
        0xC000 => return Some("NaN".to_owned()),
        0xD000 => return Some("Infinity".to_owned()),
        0xF000 => return Some("-Infinity".to_owned()),
        _ => {}
    }
    let digits: Vec<u16> = parts.take(usize::from(count)).collect();
    let digit = |power: i32| usize::try_from(i32::from(weight) - power).ok().and_then(|index| digits.get(index)).copied().unwrap_or(0);
    let mut text: String = (0..=i32::from(weight).max(0)).rev().map(|power| format!("{:04}", digit(power))).collect();
    text = text.trim_start_matches('0').to_owned();
    if text.is_empty() {
        text.push('0');
    }
    if scale > 0 {
        let fraction: String = (1..=scale.div_ceil(4) as i32).map(|power| format!("{:04}", digit(-power))).collect();
        text.push('.');
        text.push_str(&fraction[..scale]);
    }
    Some(if sign == 0x4000 { format!("-{text}") } else { text })
}

fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    let digits: Vec<u8> = text.bytes().filter(|byte| !matches!(byte, b'-' | b'{' | b'}')).map(|byte| (byte as char).to_digit(16).map(|digit| digit as u8)).collect::<Option<_>>()?;
    let bytes: Vec<u8> = digits.as_chunks::<2>().0.iter().map(|[high, low]| high << 4 | low).collect();
    if digits.len() == 32 { bytes.try_into().ok() } else { None }
}

fn uuid_text(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|byte| format!("{byte:02X}")).collect();
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

/// The bytes of `value` for a parameter of the type `oid`, `None` for `NULL`.
pub(crate) fn encode(value: &Value, oid: u32) -> Result<Option<Vec<u8>>, QueryError> {
    let refused = || QueryError::database(format!("{value:?} is no value for a parameter of the PostgreSQL type with the number {oid}"));
    let integer = |number: i64| -> Option<Vec<u8>> {
        Some(match oid {
            oid::INT2 => i16::try_from(number).ok()?.to_be_bytes().to_vec(),
            oid::INT4 => i32::try_from(number).ok()?.to_be_bytes().to_vec(),
            oid::OID => u32::try_from(number).ok()?.to_be_bytes().to_vec(),
            _ => number.to_be_bytes().to_vec(),
        })
    };
    let float = |number: f64| if oid == oid::FLOAT4 { (number as f32).to_be_bytes().to_vec() } else { number.to_be_bytes().to_vec() };
    let bytes = match (value, oid) {
        (Value::Null, _) => return Ok(None),
        (Value::Bool(flag), oid::INT2 | oid::INT4 | oid::INT8) => integer(i64::from(*flag)),
        (Value::Bool(flag), _) => Some(vec![u8::from(*flag)]),
        (Value::Int(number), oid::BOOL) => Some(vec![u8::from(*number != 0)]),
        (Value::Int(number), oid::INT2 | oid::INT4 | oid::INT8 | oid::OID) => integer(*number),
        (Value::Int(number), oid::FLOAT4 | oid::FLOAT8) => Some(float(*number as f64)),
        (Value::Int(number), oid::NUMERIC) => encode_numeric(&number.to_string()),
        (Value::Int(number), _) => Some(number.to_string().into_bytes()),
        (Value::Float(number), oid::NUMERIC) => encode_numeric(&number.to_string()),
        (Value::Float(number), oid::FLOAT4 | oid::FLOAT8) => Some(float(*number)),
        (Value::Float(number), _) => Some(number.to_string().into_bytes()),
        (Value::Blob(bytes), _) => Some(bytes.clone()),
        (Value::Text(text), _) => match oid {
            oid::BOOL => match text.as_str() {
                "true" | "1" => Some(vec![1]),
                "false" | "0" => Some(vec![0]),
                _ => None,
            },
            oid::INT2 | oid::INT4 | oid::INT8 | oid::OID => text.trim().parse().ok().and_then(integer),
            oid::FLOAT4 | oid::FLOAT8 => text.trim().parse().ok().map(float),
            oid::NUMERIC => encode_numeric(text),
            oid::UUID => parse_uuid(text).map(|bytes| bytes.to_vec()),
            oid::DATE => parse_date(text.split([' ', 'T']).next().unwrap_or_default()).and_then(|days| i32::try_from(days).ok()).map(|days| days.to_be_bytes().to_vec()),
            oid::TIME => parse_time(text).map(|time| time.to_be_bytes().to_vec()),
            oid::TIMESTAMP => parse_date_time(text).map(|(time, _)| time.to_be_bytes().to_vec()),
            oid::TIMESTAMPTZ => parse_date_time(text).map(|(time, offset)| (time - offset.unwrap_or(0)).to_be_bytes().to_vec()),
            // Parts with their own signs, as Npgsql sends a `TimeSpan`.
            oid::INTERVAL => parse_interval(text).map(|length| [&(length % DAY).to_be_bytes()[..], &((length / DAY) as i32).to_be_bytes(), &0i32.to_be_bytes()].concat()),
            oid::JSONB => Some([&[1], text.as_bytes()].concat()),
            _ => Some(text.clone().into_bytes()),
        },
    };
    bytes.map(Some).ok_or_else(refused)
}

/// The value of `bytes` in a column of the type `oid`.
pub(crate) fn decode(bytes: &[u8], oid: u32) -> Result<Value, QueryError> {
    fn array<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
        bytes.try_into().ok()
    }

    let value = match oid {
        oid::BOOL => bytes.first().map(|byte| Value::Bool(*byte != 0)),
        oid::INT2 => array(bytes).map(|bytes| Value::Int(i16::from_be_bytes(bytes).into())),
        oid::INT4 => array(bytes).map(|bytes| Value::Int(i32::from_be_bytes(bytes).into())),
        oid::INT8 => array(bytes).map(|bytes| Value::Int(i64::from_be_bytes(bytes))),
        oid::OID => array(bytes).map(|bytes| Value::Int(u32::from_be_bytes(bytes).into())),
        oid::FLOAT4 => array(bytes).map(|bytes| Value::Float(f32::from_be_bytes(bytes).into())),
        oid::FLOAT8 => array(bytes).map(|bytes| Value::Float(f64::from_be_bytes(bytes))),
        oid::NUMERIC => decode_numeric(bytes).map(Value::Text),
        oid::BYTEA => Some(Value::Blob(bytes.to_vec())),
        oid::UUID => array::<16>(bytes).map(|bytes| Value::Text(uuid_text(&bytes))),
        oid::DATE => array(bytes).map(|bytes| Value::Text(date_text(i32::from_be_bytes(bytes).into()))),
        oid::TIME => array(bytes).map(|bytes| Value::Text(time_text(i64::from_be_bytes(bytes)))),
        oid::TIMESTAMP | oid::TIMESTAMPTZ => array(bytes).map(i64::from_be_bytes).map(|time| {
            let zone = if oid == oid::TIMESTAMPTZ { "Z" } else { "" };
            Value::Text(match time {
                i64::MAX => "infinity".to_owned(),
                i64::MIN => "-infinity".to_owned(),
                time => date_time_text(time) + zone,
            })
        }),
        oid::INTERVAL if bytes.len() == 16 => {
            let part = |range: std::ops::Range<usize>| array(&bytes[range]).map_or(0, i32::from_be_bytes);
            let (time, days, months) = (array(&bytes[..8]).map_or(0, i64::from_be_bytes), part(8..12), part(12..16));
            // A month has no length, so that no `Duration` can hold it.
            Some(Value::Text(if months == 0 { interval_text(i64::from(days) * DAY + time) } else { format!("{months} months and {}", interval_text(i64::from(days) * DAY + time)) }))
        }
        oid::JSONB => bytes.get(1..).and_then(|text| String::from_utf8(text.to_vec()).ok()).map(Value::Text),
        // Every type of texts, and the label of an enum of the database.
        _ => Some(String::from_utf8(bytes.to_vec()).map_or_else(|_| Value::Blob(bytes.to_vec()), Value::Text)),
    };
    value.ok_or_else(|| QueryError::database(format!("cannot read {} bytes of the PostgreSQL type with the number {oid}", bytes.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        Value::Text(text.to_owned())
    }

    #[test]
    fn values_come_back_as_they_were() {
        for (number, values) in [
            (oid::DATE, vec!["2000-01-01", "1999-12-31", "0001-01-01", "2024-02-29", "9999-12-31"]),
            (oid::TIME, vec!["00:00:00", "23:59:59.9999990", "08:30:00"]),
            (oid::TIMESTAMP, vec!["2000-01-01 00:00:00", "0001-01-01 00:00:00", "1969-12-31 23:59:59.5000000", "9999-12-31 23:59:59.9999990"]),
            (oid::TIMESTAMPTZ, vec!["2024-03-01 12:30:45.1234560Z"]),
            (oid::INTERVAL, vec!["00:00:00", "01:30:00", "-1.02:03:04.5000000", "10675199.00:00:00", "-00:00:00.0000010"]),
            (oid::NUMERIC, vec!["0", "1", "-1", "0.0", "1.50", "10000", "99990000.0001", "0.00000001", "-12345678901234567890.12345", "100000000", "0.10"]),
            (oid::UUID, vec!["67E55044-10B1-426F-9247-BB680E5FE0C8"]),
            (oid::JSONB, vec!["{\"a\": 1}"]),
            (25, vec!["", "Huế"]),
        ] {
            for value in values {
                let bytes = encode(&text(value), number).unwrap().unwrap();
                assert_eq!(decode(&bytes, number).unwrap(), text(value), "{number}");
            }
        }
        for (number, value) in [(oid::BOOL, Value::Bool(true)), (oid::INT2, Value::Int(-5)), (oid::INT4, Value::Int(1 << 30)), (oid::INT8, Value::Int(i64::MIN)), (oid::FLOAT8, Value::Float(-0.1)), (oid::FLOAT4, Value::Float(1.5)), (oid::BYTEA, Value::Blob(vec![0, 255]))] {
            assert_eq!(decode(&encode(&value, number).unwrap().unwrap(), number).unwrap(), value);
        }
    }

    #[test]
    fn a_value_takes_the_type_of_its_place() {
        let read = |value: Value, number| decode(&encode(&value, number).unwrap().unwrap(), number).unwrap();
        assert_eq!(read(text("2024-03-01 12:00:00.1234567+07:00"), oid::TIMESTAMPTZ), text("2024-03-01 05:00:00.1234560Z"));
        assert_eq!(read(text("2024-03-01 12:00:00"), oid::TIMESTAMPTZ), text("2024-03-01 12:00:00Z"));
        assert_eq!(read(text("2024-03-01 12:00:00-05:30"), oid::TIMESTAMP), text("2024-03-01 12:00:00"));
        assert_eq!(read(Value::Int(7), oid::NUMERIC), text("7"));
        assert_eq!(read(Value::Float(2.5), oid::NUMERIC), text("2.5"));
        assert_eq!(read(Value::Int(7), oid::FLOAT8), Value::Float(7.0));
        assert_eq!(encode(&Value::Null, oid::DATE).unwrap(), None);
        for (value, number) in [(Value::Int(1 << 40), oid::INT4), (text("x"), oid::DATE), (text("2024-02-30"), oid::DATE), (text("25:00:00"), oid::TIME), (text("1.2.3"), oid::NUMERIC), (text("ab"), oid::UUID)] {
            assert!(encode(&value, number).is_err(), "{value:?}");
        }
    }

    #[test]
    fn every_day_has_its_number() {
        for days in (-730_119..=2_921_939).step_by(37) {
            let (year, month, day) = date_of(days);
            assert_eq!(days_of(year, month, day), days);
        }
        assert_eq!((days_of(1970, 1, 1), days_of(2000, 3, 1)), (-10_957, 60));
    }
}
