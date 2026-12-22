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
/// assert_eq!(sql.sql, r#"SELECT SUBSTR("name", $1, $2) FROM "users""#);
/// assert_eq!(sql.params, [Value::Int(1), Value::Int(3)]);
/// ```
pub fn substring(text: Expr<String>, start: Expr<usize>, length: Expr<usize>) -> Expr<String> {
    let start = match start.into_node() {
        Node::Value(Value::Int(start)) => Node::Value(Value::Int(start.saturating_add(1))),
        start => Node::Binary(BinaryOp::Add, Box::new(start), Box::new(Node::Value(Value::Int(1)))),
    };
    macro_support::call(Function::Substring, vec![text.into_node(), start, length.into_node()])
}
