//! Values in the binary format of MySQL.

use super::stored_times::{DAY, date_text, date_time_text, days_of, interval_text};
use super::{QueryError, Value};

fn number<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    bytes.get(..N)?.try_into().ok()
}

/// A date and perhaps a time, after a byte with their length.
fn date_time(bytes: &[u8]) -> Option<(i64, i64)> {
    let (_, parts) = bytes.split_first()?;
    let days = days_of(i64::from(u16::from_le_bytes(number(parts)?)), i64::from(*parts.get(2)?), i64::from(*parts.get(3)?));
    Some((days, time(&parts[4..])?))
}

/// The microseconds of hours, minutes, seconds and perhaps a fraction, or none of them.
fn time(parts: &[u8]) -> Option<i64> {
    let [hours, minutes, seconds, fraction @ ..] = parts else {
        return Some(0);
    };
    let fraction = if fraction.is_empty() { 0 } else { u32::from_le_bytes(number(fraction)?) };
    Some(((i64::from(*hours) * 60 + i64::from(*minutes)) * 60 + i64::from(*seconds)) * 1_000_000 + i64::from(fraction))
}

/// The microseconds of a `TIME`, which may be negative and longer than a day.
fn duration(bytes: &[u8]) -> Option<i64> {
    let (length, parts) = bytes.split_first()?;
    if *length == 0 {
        return Some(0);
    }
    let (is_negative, parts) = parts.split_first()?;
    let length = i64::from(u32::from_le_bytes(number(parts)?)) * DAY + time(&parts[4..])?;
    Some(if *is_negative == 0 { length } else { -length })
}

/// A decimal without the zeros that its column adds, at least one digit after a point, as Entity Framework writes them.
fn decimal(text: &str) -> String {
    match text.split_once('.') {
        Some((whole, fraction)) => match fraction.trim_end_matches('0') {
            "" => format!("{whole}.0"),
            fraction => format!("{whole}.{fraction}"),
        },
        None => format!("{text}.0"),
    }
}

/// Reads a value of the type that the driver calls `name`.
pub(crate) fn decode(bytes: &[u8], name: &str) -> Result<Value, QueryError> {
    let refused = || QueryError::database(format!("cannot read a value of the type {name}"));
    let text = || std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| refused());
    let (kind, is_unsigned) = name.strip_suffix(" UNSIGNED").map_or((name, false), |kind| (kind, true));
    let value = match kind {
        "BOOLEAN" | "TINYINT" | "SMALLINT" | "MEDIUMINT" | "INT" | "BIGINT" | "YEAR" => match (bytes, is_unsigned || kind == "YEAR") {
            ([byte], false) => Some(i64::from(*byte as i8)),
            ([byte], true) => Some(i64::from(*byte)),
            (bytes, false) if bytes.len() == 2 => number(bytes).map(i16::from_le_bytes).map(i64::from),
            (bytes, true) if bytes.len() == 2 => number(bytes).map(u16::from_le_bytes).map(i64::from),
            (bytes, false) if bytes.len() == 4 => number(bytes).map(i32::from_le_bytes).map(i64::from),
            (bytes, true) if bytes.len() == 4 => number(bytes).map(u32::from_le_bytes).map(i64::from),
            // One of 64 bits without a sign is written with the same bits.
            (bytes, _) => number(bytes).map(i64::from_le_bytes),
        }
        .map(Value::Int),
        "BIT" => (bytes.len() <= 8).then(|| Value::Int(bytes.iter().fold(0, |number, byte| number << 8 | i64::from(*byte)))),
        "FLOAT" => number(bytes).map(f32::from_le_bytes).map(f64::from).map(Value::Float),
        "DOUBLE" => number(bytes).map(f64::from_le_bytes).map(Value::Float),
        "DECIMAL" => Some(Value::Text(decimal(&text()?))),
        "DATE" => date_time(bytes).map(|(days, _)| Value::Text(date_text(days))),
        "DATETIME" | "TIMESTAMP" => date_time(bytes).map(|(days, time)| Value::Text(date_time_text(days * DAY + time))),
        "TIME" => duration(bytes).map(|length| Value::Text(interval_text(length))),
        "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" | "GEOMETRY" | "VECTOR" => Some(Value::Blob(bytes.to_vec())),
        _ => Some(Value::Text(text()?)),
    };
    value.ok_or_else(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_of_each_type() {
        let text = |text: &str| Value::Text(text.to_owned());
        for (bytes, name, expected) in [
            (&[1][..], "BOOLEAN", Value::Int(1)),
            (&[255], "TINYINT", Value::Int(-1)),
            (&[255], "TINYINT UNSIGNED", Value::Int(255)),
            (&[254, 255], "SMALLINT", Value::Int(-2)),
            (&[232, 7], "YEAR", Value::Int(2024)),
            (&[254, 255, 255, 255], "MEDIUMINT", Value::Int(-2)),
            (&[254, 255, 255, 255], "INT UNSIGNED", Value::Int(4_294_967_294)),
            (&(-5i64).to_le_bytes(), "BIGINT", Value::Int(-5)),
            (&[1, 2], "BIT", Value::Int(258)),
            (&1.5f32.to_le_bytes(), "FLOAT", Value::Float(1.5)),
            (&0.1f64.to_le_bytes(), "DOUBLE", Value::Float(0.1)),
            (b"12.500", "DECIMAL", text("12.5")),
            (b"-100.00", "DECIMAL", text("-100.0")),
            (b"100", "DECIMAL", text("100.0")),
            (&[4, 232, 7, 2, 29], "DATE", text("2024-02-29")),
            (&[4, 232, 7, 2, 29], "DATETIME", text("2024-02-29 00:00:00")),
            (&[7, 232, 7, 2, 29, 23, 59, 58], "DATETIME", text("2024-02-29 23:59:58")),
            (&[11, 232, 7, 2, 29, 23, 59, 58, 64, 226, 1, 0], "TIMESTAMP", text("2024-02-29 23:59:58.1234560")),
            (&[0], "TIME", text("00:00:00")),
            (&[8, 0, 0, 0, 0, 0, 8, 30, 0], "TIME", text("08:30:00")),
            (&[12, 1, 1, 0, 0, 0, 2, 3, 4, 32, 161, 7, 0], "TIME", text("-1.02:03:04.5000000")),
            ("Huế".as_bytes(), "VARCHAR", text("Huế")),
            (b"{}", "JSON", text("{}")),
            (&[0, 1], "LONGBLOB", Value::Blob(vec![0, 1])),
        ] {
            assert_eq!(decode(bytes, name).unwrap(), expected, "{name}");
        }
        assert!(decode(&[1], "DOUBLE").is_err() && decode(&[255], "TEXT").is_err() && decode(&[4, 1], "DATE").is_err());
    }
}
