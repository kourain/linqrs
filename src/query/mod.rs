//! Queries over database tables, like `IQueryable<T>` in .NET.
//!
//! A query closure such as `|u| u.age >= 18 && u.name.starts_with(prefix)` cannot be read at
//! run time in Rust, so the [`query!`](macro@crate::query) and [`expr!`](macro@crate::expr) macros
//! translate its body into an expression tree at compile time. Columns become SQL columns;
//! every value the closure captures becomes a bound parameter.
//!
//! ```ignore
//! use linqrs::query;
//! use linqrs::query::{Entity, Postgres};
//!
//! #[derive(Entity)]
//! #[entity(table = "users")]
//! struct User {
//!     id: i64,
//!     name: String,
//!     age: i32,
//! }
//!
//! let prefix = "A";
//! let adults = query!(User::query().where_(|u| u.age >= 18 && u.name.starts_with(prefix)).order_by(|u| u.name));
//! let sql = adults.to_sql(&Postgres);
//! assert_eq!(sql.sql, r#"SELECT "id", "name", "age" FROM "users" WHERE "age" >= $1 AND "name" LIKE $2 ESCAPE '\' ORDER BY "name""#);
//! ```

#[cfg(feature = "sql")]
mod dialect;
mod entity;
mod expr;
pub mod functions;
mod group;
#[doc(hidden)]
pub mod macro_support;
mod model;
mod projection;
mod queryable;
#[cfg(feature = "sea-query")]
mod sea;
#[cfg(feature = "sql")]
mod sql;
mod value;

#[cfg(feature = "sql")]
pub use dialect::{Dialect, MySql, Postgres, Sqlite};
pub use entity::{Entity, QuerySource};
pub use expr::{AggregateFunction, BinaryOp, Column, Expr, Function, IntoExpr, LikeKind, Node};
pub use group::{Group, GroupedQueryable};
pub use linqrs_macros::Entity;
pub use model::{Direction, JoinKind, QueryModel, SetOperator, Source, Statement, Translator};
pub use projection::Projection;
pub use queryable::{Ordered, Queryable, Scalar, Unordered};
#[cfg(feature = "sea-query")]
pub use sea::SeaQuery;
#[cfg(feature = "sql")]
pub use sql::SqlQuery;
pub use value::{SqlValue, Value};
