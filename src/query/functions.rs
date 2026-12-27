//! SQL functions that have no Rust method to translate from, like `EF.Functions` in
//! Entity Framework Core. Call them inside a query closure:
//!
//! ```ignore
//! use linqrs::query::functions;
//!
//! let codes = query!(User::query().where_(|u| functions::like(u.name, "A_%")).select(|u| functions::substring(u.name, 0, 3)));
//! ```
//!
//! The macros translate the arguments of any function call that uses a column, so a
//! function of your own that takes and returns [`Expr`] values works the same way.

#[cfg(feature = "time")]
use super::expr::DateMath;
#[cfg(feature = "json")]
pub use super::json::json_value;
use super::expr::{BinaryOp, Function, LikeKind, Node};
use super::macro_support;
use super::{Expr, Value};

/// `text LIKE pattern`, with `pattern` used as written: `%` matches any run of characters
/// and `_` any single character. Unlike `contains`, nothing is escaped.
///
/// ```no_run
/// # use linqrs::query;
/// # use linqrs::query::{Entity, Postgres, Queryable, Value};
/// # #[derive(Entity)]
/// # #[entity(table = "users")]
/// # struct User { id: i64, name: String, age: i32, email: Option<String> }
/// # #[derive(Entity)]
/// # #[entity(table = "orders")]
/// # struct Order { id: i64, user_id: i64, total: f64 }
/// use linqrs::query::functions;
///
/// let sql = query!(User::query().where_(|u| functions::like(u.name, "A_%"))).to_sql(&Postgres);
/// assert!(sql.sql.ends_with(r#"WHERE "name" LIKE $1"#));
/// assert_eq!(sql.params, [Value::Text("A_%".into())]);
/// ```
pub fn like(text: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    macro_support::like(text, pattern, LikeKind::Pattern)
}

/// The `length` characters of `text` from `start`, counted from 0 like .NET `Substring`.
/// Renders `SUBSTR(text, start + 1, length)`.
///
/// ```no_run
/// # use linqrs::query;
/// # use linqrs::query::{Entity, Postgres, Queryable, Value};
/// # #[derive(Entity)]
/// # #[entity(table = "users")]
/// # struct User { id: i64, name: String, age: i32, email: Option<String> }
/// # #[derive(Entity)]
/// # #[entity(table = "orders")]
/// # struct Order { id: i64, user_id: i64, total: f64 }
/// use linqrs::query::functions;
///
/// let sql = query!(User::query().select(|u| functions::substring(u.name, 0, 3))).to_sql(&Postgres);
/// assert_eq!(sql.sql, r#"SELECT SUBSTR("name", CAST($1 AS INTEGER), CAST($2 AS INTEGER)) FROM "users""#);
/// assert_eq!(sql.params, [Value::Int(1), Value::Int(3)]);
/// ```
pub fn substring(text: Expr<String>, start: Expr<usize>, length: Expr<usize>) -> Expr<String> {
    let start = match start.into_node() {
        Node::Value(Value::Int(start)) => Node::Value(Value::Int(start.saturating_add(1))),
        start => Node::Binary(BinaryOp::Add, Box::new(start), Box::new(Node::Value(Value::Int(1)))),
    };
    macro_support::call(Function::Substring, vec![text.into_node(), start, length.into_node()])
}

/// The date `months` months after `date`, or before it for a negative number, like `AddMonths`: a day
/// that the month does not have becomes its last one, as January 31 plus one month is February 29 or 28.
/// It is `NULL` when the year is not from 1 to 9999 on SQLite. Not for MySQL.
///
/// ```ignore
/// use linqrs::query::functions;
///
/// let due = query!(db.invoice.where_(|i| functions::add_months(i.sent_at, 1) < now)).to_list()?;
/// ```
#[cfg(feature = "time")]
pub fn add_months<T: macro_support::HasDate>(date: Expr<T>, months: Expr<i32>) -> Expr<T> {
    macro_support::call(Function::DateMath(DateMath::AddMonths, T::STORE), vec![date.into_node(), months.into_node()])
}

/// The date `years` years after `date`, or before it for a negative number, like `AddYears`: February 29
/// becomes February 28 in a year without it. Otherwise as [`add_months`].
///
/// ```ignore
/// use linqrs::query::functions;
///
/// let adults = query!(db.person.where_(|p| functions::add_years(p.born, 18) <= today)).to_list()?;
/// ```
#[cfg(feature = "time")]
pub fn add_years<T: macro_support::HasDate>(date: Expr<T>, years: Expr<i32>) -> Expr<T> {
    let months = match years.into_node() {
        Node::Value(Value::Int(years)) => Node::Value(Value::Int(years * 12)),
        years => Node::Binary(BinaryOp::Mul, Box::new(years), Box::new(Node::Value(Value::Int(12)))),
    };
    add_months(date, Expr::new(months))
}
