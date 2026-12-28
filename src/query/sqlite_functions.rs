//! SQL functions and collations that queries use and that SQLite lacks. The drivers define
//! them on a connection before it runs the first query that needs them.
//!
//! `rusqlite` and `sqlx` compile SQLite without `SQLITE_ENABLE_MATH_FUNCTIONS`, so `floor`,
//! `ceiling`, `sqrt` and `power` do not exist on their connections, while the SQLite of
//! Entity Framework has them. SQLite has no decimal type either, nor one for a time with an
//! offset: both are text, which queries compare and calculate with the functions here, as
//! Entity Framework does with its `ef_compare`, `ef_add` and `EF_DECIMAL`.

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::{Value, ValueRef};

/// Functions that are defined together.
struct Group {
    /// What a query that needs the group has in it, in lower case. In one from the translator,
    /// values are parameters and names are quoted, so it does not appear otherwise.
    marks: &'static [&'static str],
    /// A query that compiles only on a connection that has the group.
    probe: &'static str,
    define: fn(&Connection) -> rusqlite::Result<()>,
}

const GROUPS: &[Group] = &[
    Group {
        // `tan(`, `sin(` and `cos(` are in `atan(`, `asin(` and `acos(`.
        marks: &["floor(", "ceiling(", "sqrt(", "power(", "trunc(", "exp(", "ln(", "log10(", "sin(", "cos(", "tan(", "atan2("],
        probe: "SELECT power(floor(1), ceiling(sqrt(1))), trunc(1), exp(1), ln(1), log10(1), sin(1), cos(1), tan(1), asin(1), acos(1), atan(1), atan2(1, 1)",
        define: define_math,
    },
    #[cfg(feature = "rust_decimal")]
    Group {
        marks: &["linqrs_"],
        probe: "SELECT linqrs_compare(1, 1)",
        define: decimals::define,
    },
    #[cfg(feature = "time")]
    Group {
        marks: &["linqrs_instant", "linqrs_local", "linqrs_time", "linqrs_nanosecond"],
        probe: "SELECT linqrs_local(''), linqrs_time(''), linqrs_nanosecond(''), '' = '' COLLATE linqrs_instant",
        define: define_times,
    },
    #[cfg(feature = "time")]
    Group {
        marks: &["linqrs_date_", "linqrs_add_months", "linqrs_duration", "linqrs_ticks"],
        probe: "SELECT linqrs_date_add('', ''), linqrs_date_sub('', ''), linqrs_date_diff('', ''), linqrs_add_months('', 1), linqrs_duration(1), linqrs_ticks(''), '' = '' COLLATE linqrs_duration",
        define: define_date_math,
    },
];

/// The groups that `sql` needs. SQL written by hand has the names in any letter case.
fn groups(sql: &str) -> impl Iterator<Item = &'static Group> {
    let sql = sql.to_ascii_lowercase();
    GROUPS.iter().filter(move |group| group.marks.iter().any(|mark| sql.contains(mark)))
}

/// Whether `sql` calls a function defined here.
pub(crate) fn needs_functions(sql: &str) -> bool {
    groups(sql).next().is_some()
}

/// Defines the functions that `sql` calls and `connection` does not have. Those it has stay:
/// SQLite refuses to replace a function while another query of the connection runs, and
/// prepares every cached statement again after it did.
pub(crate) fn define_functions(connection: &Connection, sql: &str) -> rusqlite::Result<()> {
    for group in groups(sql) {
        if connection.prepare(group.probe).is_err() {
            (group.define)(connection)?;
        }
    }
    Ok(())
}

const PURE: FunctionFlags = FunctionFlags::SQLITE_UTF8.union(FunctionFlags::SQLITE_DETERMINISTIC);

/// Defines `floor`, `ceiling`, `sqrt` and `power`, with the same results as SQLite's own math
/// functions.
fn define_math(connection: &Connection) -> rusqlite::Result<()> {
    connection.create_scalar_function("floor", 1, PURE, |context| rounded(context, f64::floor))?;
    connection.create_scalar_function("ceiling", 1, PURE, |context| rounded(context, f64::ceil))?;
    connection.create_scalar_function("trunc", 1, PURE, |context| rounded(context, f64::trunc))?;
    type Calculated = (&'static str, fn(f64) -> f64);
    let functions: [Calculated; 10] =
        [("sqrt", f64::sqrt), ("exp", f64::exp), ("ln", f64::ln), ("log10", f64::log10), ("sin", f64::sin), ("cos", f64::cos), ("tan", f64::tan), ("asin", f64::asin), ("acos", f64::acos), ("atan", f64::atan)];
    for (name, calculate) in functions {
        // No number is `NULL`, as in SQLite's own functions.
        connection.create_scalar_function(name, 1, PURE, move |context| Ok(number(context, 0).map(calculate)))?;
    }
    connection.create_scalar_function("atan2", 2, PURE, |context| Ok(number(context, 0).zip(number(context, 1)).map(|(y, x)| y.atan2(x))))?;
    connection.create_scalar_function("power", 2, PURE, |context| Ok(number(context, 0).zip(number(context, 1)).map(|(base, exponent)| base.powf(exponent))))
}

/// Defines the collation of times with an offset, and what SQLite's own functions round, or read as the moment in UTC.
/// As with those, text that is no time gives `NULL`.
#[cfg(feature = "time")]
fn define_times(connection: &Connection) -> rusqlite::Result<()> {
    use super::SqlValue;
    use super::types::{parse_local, parse_with_offset};

    let text = |value: super::Value| if let super::Value::Text(text) = value { Some(text) } else { None };
    let local = |context: &Context<'_>| context.get_raw(0).as_str().ok().and_then(parse_local);
    connection.create_collation("linqrs_instant", |left, right| compare(left, right, parse_with_offset))?;
    connection.create_scalar_function("linqrs_local", 1, PURE, move |context| Ok(local(context).and_then(|time| text(time.to_value()))))?;
    connection.create_scalar_function("linqrs_time", 1, PURE, move |context| Ok(local(context).and_then(|time| text(time.time().to_value()))))?;
    connection.create_scalar_function("linqrs_nanosecond", 1, PURE, move |context| Ok(local(context).map(|time| time.nanosecond())))
}

/// Defines the calculations with dates, times and durations. Like SQLite's own functions, they return `NULL` for `NULL`,
/// for text that is none of these, and for a result out of range.
#[cfg(feature = "time")]
fn define_date_math(connection: &Connection) -> rusqlite::Result<()> {
    use super::types::{duration_text, math, parse_duration};

    fn text<'a>(context: &'a Context<'_>, index: usize) -> Option<&'a str> {
        context.get_raw(index).as_str().ok()
    }

    fn duration(context: &Context<'_>, index: usize) -> Option<time::Duration> {
        text(context, index).and_then(parse_duration)
    }

    let after = |context: &Context<'_>, duration: time::Duration| text(context, 0).and_then(|time| math::after(time, duration));
    connection.create_collation("linqrs_duration", |left, right| compare(left, right, parse_duration))?;
    connection.create_scalar_function("linqrs_date_add", 2, PURE, move |context| Ok(duration(context, 1).and_then(|duration| after(context, duration))))?;
    connection.create_scalar_function("linqrs_date_sub", 2, PURE, move |context| Ok(duration(context, 1).and_then(|duration| after(context, -duration))))?;
    connection.create_scalar_function("linqrs_date_diff", 2, PURE, |context| {
        Ok(text(context, 0).zip(text(context, 1)).and_then(|(later, earlier)| math::between(later, earlier)).map(duration_text))
    })?;
    connection.create_scalar_function("linqrs_add_months", 2, PURE, |context| {
        let months = context.get_raw(1).as_i64().ok();
        Ok(text(context, 0).zip(months).and_then(|(time, months)| math::add_months(time, months)))
    })?;
    connection.create_scalar_function("linqrs_duration", 1, PURE, |context| Ok(context.get_raw(0).as_i64().ok().map(|ticks| duration_text(math::from_ticks(ticks)))))?;
    connection.create_scalar_function("linqrs_ticks", 1, PURE, |context| Ok(duration(context, 0).and_then(math::ticks)))
}

/// Argument `index` as a number, or `None` for `NULL` and for text or a blob that is not a
/// number. A `NaN` result is stored as `NULL`, as SQLite's math functions return.
fn number(context: &Context<'_>, index: usize) -> Option<f64> {
    match context.get_raw(index) {
        ValueRef::Integer(number) => Some(number as f64),
        ValueRef::Real(number) => Some(number),
        ValueRef::Text(text) => std::str::from_utf8(text).ok()?.trim().parse().ok(),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

/// `floor` and `ceiling`: an integer stays the same integer, as in SQLite.
fn rounded(context: &Context<'_>, round: fn(f64) -> f64) -> rusqlite::Result<Value> {
    Ok(match context.get_raw(0) {
        ValueRef::Integer(number) => Value::Integer(number),
        _ => number(context, 0).map_or(Value::Null, |number| Value::Real(round(number))),
    })
}

/// Orders text by what it stands for. Text that stands for nothing comes last, by its bytes.
#[cfg(any(feature = "rust_decimal", feature = "time"))]
fn compare<T: Ord>(left: &str, right: &str, parse: fn(&str) -> Option<T>) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match (parse(left), parse(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => left.cmp(right),
    }
}

#[cfg(feature = "rust_decimal")]
mod decimals {
    use rusqlite::functions::{Aggregate, Context};
    use rusqlite::types::ValueRef;
    use rusqlite::{Connection, Error, Result};
    use rust_decimal::Decimal;
    use rust_decimal::prelude::ToPrimitive;

    use super::{PURE, compare};
    use crate::query::types::{decimal_from_f64, decimal_text, parse_decimal};

    /// Defines the operators of decimals, their sum and the collation that sorts them. Numbers
    /// in a column of another type, such as `NUMERIC`, count as decimals too.
    pub(super) fn define(connection: &Connection) -> Result<()> {
        connection.create_collation("linqrs_decimal", |left, right| compare(left, right, parse_decimal))?;
        connection.create_scalar_function("linqrs_compare", 2, PURE, |context| Ok(both(context)?.map(|(left, right)| left.cmp(&right) as i32)))?;
        binary(connection, "linqrs_add", |left, right| left.checked_add(right))?;
        binary(connection, "linqrs_sub", |left, right| left.checked_sub(right))?;
        binary(connection, "linqrs_mul", |left, right| left.checked_mul(right))?;
        binary(connection, "linqrs_div", |left, right| left.checked_div(right))?;
        binary(connection, "linqrs_rem", |left, right| left.checked_rem(right))?;
        binary(connection, "linqrs_power", |base, exponent| decimal_from_f64(base.to_f64()?.powf(exponent.to_f64()?)))?;
        unary(connection, "linqrs_decimal", Some)?;
        unary(connection, "linqrs_neg", |number| Some(-number))?;
        unary(connection, "linqrs_abs", |number| Some(number.abs()))?;
        unary(connection, "linqrs_round", |number| Some(number.round()))?;
        unary(connection, "linqrs_floor", |number| Some(number.floor()))?;
        unary(connection, "linqrs_ceiling", |number| Some(number.ceil()))?;
        unary(connection, "linqrs_trunc", |number| Some(number.trunc()))?;
        unary(connection, "linqrs_sign", |number| Some(Decimal::from(i32::from(number > Decimal::ZERO) - i32::from(number < Decimal::ZERO))))?;
        unary(connection, "linqrs_sqrt", |number| decimal_from_f64(number.to_f64()?.sqrt()))?;
        connection.create_aggregate_function("linqrs_sum", 1, PURE, Sum)
    }

    fn unary(connection: &Connection, name: &'static str, calculate: fn(Decimal) -> Option<Decimal>) -> Result<()> {
        connection.create_scalar_function(name, 1, PURE, move |context| match decimal(context, 0)? {
            Some(number) => result(name, calculate(number)),
            None => Ok(None),
        })
    }

    /// Defines an operator that is `NULL` for `NULL` and, like SQLite's own, for a division
    /// by zero.
    fn binary(connection: &Connection, name: &'static str, calculate: fn(Decimal, Decimal) -> Option<Decimal>) -> Result<()> {
        connection.create_scalar_function(name, 2, PURE, move |context| match both(context)? {
            Some((_, right)) if right.is_zero() && matches!(name, "linqrs_div" | "linqrs_rem") => Ok(None),
            Some((left, right)) => result(name, calculate(left, right)),
            None => Ok(None),
        })
    }

    fn result(name: &str, number: Option<Decimal>) -> Result<Option<String>> {
        number.map(|number| Some(decimal_text(number))).ok_or_else(|| failed(format!("{name}: the result does not fit a decimal")))
    }

    fn failed(message: String) -> Error {
        Error::UserFunctionError(message.into())
    }

    fn both(context: &Context<'_>) -> Result<Option<(Decimal, Decimal)>> {
        Ok(decimal(context, 0)?.zip(decimal(context, 1)?))
    }

    /// Argument `index` as a decimal, or `None` for `NULL`.
    fn decimal(context: &Context<'_>, index: usize) -> Result<Option<Decimal>> {
        let number = match context.get_raw(index) {
            ValueRef::Null => return Ok(None),
            ValueRef::Integer(number) => Some(Decimal::from(number)),
            ValueRef::Real(number) => decimal_from_f64(number),
            ValueRef::Text(text) => std::str::from_utf8(text).ok().and_then(parse_decimal),
            ValueRef::Blob(_) => None,
        };
        match number {
            Some(number) => Ok(Some(number)),
            None => Err(failed(format!("not a decimal: {:?}", context.get_raw(index)))),
        }
    }

    /// The sum of the decimals that are not `NULL`, or `NULL` when there are none.
    struct Sum;

    impl Aggregate<Option<Decimal>, Option<String>> for Sum {
        fn init(&self, _context: &mut Context<'_>) -> Result<Option<Decimal>> {
            Ok(None)
        }

        fn step(&self, context: &mut Context<'_>, sum: &mut Option<Decimal>) -> Result<()> {
            if let Some(number) = decimal(context, 0)? {
                let total = sum.unwrap_or_default().checked_add(number);
                *sum = Some(total.ok_or_else(|| failed("linqrs_sum: the result does not fit a decimal".to_owned()))?);
            }
            Ok(())
        }

        fn finalize(&self, _context: &mut Context<'_>, sum: Option<Option<Decimal>>) -> Result<Option<String>> {
            Ok(sum.flatten().map(decimal_text))
        }
    }
}

/// Whether `sql` is certainly one statement that changes rows, as all are that `execute_update`,
/// `execute_delete` and `save_changes` run. After it, SQLite has the number of its rows; after others,
/// such as `CREATE TABLE`, it still has the one of an earlier statement.
pub(crate) fn is_one_write(sql: &str) -> bool {
    // The comments of `tag_with` come first, and may have any text.
    let sql = sql.strip_prefix("-- ").and_then(|tags| tags.split_once("\n\n")).map_or(sql, |(_, sql)| sql);
    let first = sql.split(|ch: char| !ch.is_ascii_alphabetic()).next().unwrap_or_default();
    ["INSERT", "UPDATE", "DELETE", "REPLACE"].iter().any(|verb| first.eq_ignore_ascii_case(verb)) && !sql.contains(';')
}

/// The number of rows that a `sqlx` connection changed since it was opened.
#[cfg(feature = "db-sqlite-async")]
pub(crate) async fn total_changes(connection: &mut sqlx::SqliteConnection) -> Result<u64, super::QueryError> {
    on_handle(connection, |connection| Ok(connection.total_changes())).await
}

/// Runs `run` on the SQLite handle of a `sqlx` connection, for what `sqlx` has no function for.
#[cfg(feature = "db-sqlite-async")]
async fn on_handle<T>(connection: &mut sqlx::SqliteConnection, run: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, super::QueryError> {
    use super::QueryError;

    let mut handle = connection.lock_handle().await.map_err(QueryError::database)?;
    // SAFETY: `lock_handle` keeps sqlx's worker thread off the handle until `handle` is
    // dropped, which is after `borrowed`. `from_handle` does not take ownership: dropping
    // `borrowed` leaves the connection open, and the functions `run` defines belong to the
    // connection.
    let borrowed = unsafe { Connection::from_handle(handle.as_raw_handle().as_ptr()) }.map_err(QueryError::database)?;
    let result = run(&borrowed).map_err(QueryError::database);
    drop(borrowed);
    result
}

/// Defines the functions that `sql` calls on a `sqlx` connection.
#[cfg(feature = "db-sqlite-async")]
pub(crate) async fn define_functions_async(connection: &mut sqlx::SqliteConnection, sql: &str) -> Result<(), super::QueryError> {
    if needs_functions(sql) {
        on_handle(connection, |connection| define_functions(connection, sql)).await?;
    }
    Ok(())
}

/// Whether a `sqlx` connection is in a transaction, also in one that it did not start itself.
#[cfg(all(feature = "db-sqlite-async", feature = "dbctx"))]
pub(crate) async fn in_transaction(connection: &mut sqlx::SqliteConnection) -> Result<bool, super::QueryError> {
    on_handle(connection, |connection| Ok(!connection.is_autocommit())).await
}
