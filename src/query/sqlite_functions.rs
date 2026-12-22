//! SQL functions that the translator uses and that the bundled SQLite lacks.
//!
//! `rusqlite` and `sqlx` compile SQLite without `SQLITE_ENABLE_MATH_FUNCTIONS`, so `floor`,
//! `ceiling`, `sqrt` and `power` do not exist on their connections, while the SQLite of
//! Entity Framework has them. The executors define them on a connection before they run a
//! statement that calls them, with the same results as SQLite's own math functions.

use rusqlite::Connection;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::types::{Value, ValueRef};

/// The functions defined here, as the translator writes their calls.
const CALLS: [&str; 4] = ["FLOOR(", "CEILING(", "SQRT(", "POWER("];

/// Whether `sql`, rendered by the translator, calls one of the functions defined here. Values
/// are always parameters and names are always quoted, so the calls cannot appear otherwise.
pub(crate) fn needs_math(sql: &str) -> bool {
    CALLS.iter().any(|call| sql.contains(call))
}

/// Defines `floor`, `ceiling`, `sqrt` and `power` on `connection`. Defining them again
/// replaces them, so it is safe to call on every use.
pub(crate) fn define_math(connection: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    connection.create_scalar_function("floor", 1, flags, |context| rounded(context, f64::floor))?;
    connection.create_scalar_function("ceiling", 1, flags, |context| rounded(context, f64::ceil))?;
    connection.create_scalar_function("sqrt", 1, flags, |context| Ok(number(context, 0).map(f64::sqrt)))?;
    connection.create_scalar_function("power", 2, flags, |context| Ok(number(context, 0).zip(number(context, 1)).map(|(base, exponent)| base.powf(exponent))))?;
    Ok(())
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

/// Defines the functions on a `sqlx` connection.
#[cfg(feature = "db-sqlite-async")]
pub(crate) async fn define_math_async(connection: &mut sqlx::SqliteConnection) -> Result<(), super::QueryError> {
    on_handle(connection, define_math).await
}

/// Whether a `sqlx` connection is in a transaction, also in one that it did not start itself.
#[cfg(all(feature = "db-sqlite-async", feature = "dbctx"))]
pub(crate) async fn in_transaction(connection: &mut sqlx::SqliteConnection) -> Result<bool, super::QueryError> {
    on_handle(connection, |connection| Ok(!connection.is_autocommit())).await
}
