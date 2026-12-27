//! Dates, times and durations in the texts of a `Value`, those of Entity Framework on SQLite, as microseconds.

#![cfg_attr(not(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver")), allow(dead_code))]

pub(crate) const SECOND: i64 = 1_000_000;
pub(crate) const DAY: i64 = 86_400 * SECOND;

/// The days from 2000-01-01 to a day of the Gregorian calendar.
pub(crate) fn days_of(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (year.div_euclid(400), year.rem_euclid(400));
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 730_425
}

/// The year, month and day that is `days` after 2000-01-01.
pub(crate) fn date_of(days: i64) -> (i64, i64, i64) {
    let days = days + 730_425;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    (era * 400 + year + i64::from(month <= 2), month, day)
}

pub(crate) fn number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) { None } else { text.parse().ok() }
}

pub(crate) fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.trim().splitn(3, '-').map(number);
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let days = days_of(year, month, day);
    (date_of(days) == (year, month, day)).then_some(days)
}

/// The microseconds of `hh:mm[:ss[.fffffff]]`. A finer fraction is dropped, as Npgsql does.
pub(crate) fn parse_time(text: &str) -> Option<i64> {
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
pub(crate) fn parse_date_time(text: &str) -> Option<(i64, Option<i64>)> {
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
pub(crate) fn parse_interval(text: &str) -> Option<i64> {
    let text = text.trim();
    let (sign, text) = text.strip_prefix('-').map_or((1, text), |text| (-1, text));
    let hours = &text[..text.find(':')?];
    let (days, time) = if hours.contains('.') { text.split_once('.')? } else { ("0", text) };
    Some(sign * (number(days)?.checked_mul(DAY)? + parse_time(time)?))
}

pub(crate) fn time_text(microseconds: i64) -> String {
    let (seconds, fraction) = (microseconds / SECOND, microseconds % SECOND);
    let text = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
    if fraction == 0 { text } else { format!("{text}.{fraction:06}0") }
}

pub(crate) fn date_text(days: i64) -> String {
    let (year, month, day) = date_of(days);
    format!("{year:04}-{month:02}-{day:02}")
}

pub(crate) fn date_time_text(microseconds: i64) -> String {
    format!("{} {}", date_text(microseconds.div_euclid(DAY)), time_text(microseconds.rem_euclid(DAY)))
}

#[cfg(any(feature = "db-postgres", feature = "db-mysql"))]
pub(crate) fn interval_text(microseconds: i64) -> String {
    let (sign, length) = (if microseconds < 0 { "-" } else { "" }, microseconds.abs());
    let days = if length >= DAY { format!("{}.", length / DAY) } else { String::new() };
    format!("{sign}{days}{}", time_text(length % DAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_day_has_its_number() {
        for days in (-730_119..=2_921_939).step_by(37) {
            let (year, month, day) = date_of(days);
            assert_eq!(days_of(year, month, day), days);
        }
        assert_eq!((days_of(1970, 1, 1), days_of(2000, 3, 1)), (-10_957, 60));
    }
}
