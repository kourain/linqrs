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
//!
//! A closure can use another query that returns one value, such as `any()` or `count()`, which becomes
//! a subquery. What a closure cannot express is SQL written by hand with [`sql!`](macro@crate::sql):
//! see [`RawSql`].

#[cfg(all(feature = "_async", feature = "dbctx"))]
mod async_connection;
#[cfg(all(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver"), feature = "dbctx"))]
mod blocking;
#[cfg(feature = "sql")]
mod dialect;
#[cfg(feature = "dbctx")]
mod dbctx;
#[cfg(feature = "dbctx")]
mod change;
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "_async")))]
mod changes;
#[cfg(feature = "dbctx")]
mod compiled;
mod constraint;
#[cfg(feature = "dbctx")]
mod copies;
#[cfg(feature = "dbctx")]
mod distance;
mod entity;
#[cfg(feature = "sql")]
mod entry;
#[cfg(feature = "sql")]
mod execute;
#[cfg(feature = "sql")]
mod include;
mod expr;
mod filters;
#[cfg(feature = "enumflags2")]
mod flags;
pub mod functions;
#[cfg(feature = "dbctx")]
mod graph;
mod group;
#[cfg(feature = "dbctx")]
mod interceptor;
mod joins;
#[cfg(feature = "json")]
mod json;
#[cfg(feature = "dbctx")]
mod layout;
#[cfg(feature = "dbctx")]
mod loading;
#[cfg(feature = "dbctx")]
mod matching;
#[doc(hidden)]
pub mod macro_support;
mod many_to_many;
#[cfg(feature = "sql")]
mod mark;
mod model;
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "db-sqlite-async")))]
mod model_diff;
mod navigation;
#[cfg(feature = "dbctx")]
mod order;
mod owned;
mod projection;
#[cfg(feature = "sql")]
mod batch;
mod queryable;
mod raw;
mod required;
mod row;
#[cfg(any(feature = "sql", feature = "sea-query"))]
mod scope;
mod semantics;
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "_async")))]
mod reverse;
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "_async")))]
mod scaffold;
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "_async")))]
mod server_diff;
#[cfg(feature = "dbctx")]
mod schema;
#[cfg(feature = "dbctx")]
mod shared;
#[cfg(feature = "dbctx")]
mod temporary;
#[cfg(feature = "dbctx")]
mod tracker;
#[cfg(feature = "sea-query")]
mod sea;
#[cfg(feature = "sql")]
mod sql;
mod snapshot;
mod table_name;
#[cfg(feature = "db-sqlite")]
mod sqlite;
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
mod strategy;
#[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
mod sqlite_functions;
#[cfg(any(feature = "time", feature = "uuid", feature = "rust_decimal"))]
mod types;
#[cfg(feature = "db-sqlite-async")]
mod sqlx_sqlite;
#[cfg(feature = "db-mysql")]
mod mysql_values;
#[cfg(feature = "db-mysql")]
mod sqlx_mysql;
#[cfg(feature = "db-sqlserver")]
mod sqlserver;
#[cfg(feature = "db-sqlserver")]
mod sqlserver_pool;
#[cfg(feature = "db-sqlserver")]
mod sqlserver_values;
#[cfg(feature = "sql")]
mod stored_times;
#[cfg(feature = "db-postgres")]
mod postgres_values;
#[cfg(feature = "db-postgres")]
mod sqlx_postgres;
mod value;

#[cfg(feature = "sql")]
pub use dialect::{Dialect, MySql, Postgres, SqlServer, Sqlite};
#[cfg(feature = "sql")]
pub use batch::{Batch, BatchItem};
#[cfg(feature = "dbctx")]
pub use change::{Added, Change, EntityState, TemporaryKey, Updated};
#[cfg(feature = "dbctx")]
pub use dbctx::{AsyncContext, AsyncDatabase, BlockingContext, BlockingDatabase, ChangeQueue, DataSource, DbContext, OnModelCreating, Table};
#[cfg(all(feature = "dbctx", any(feature = "db-sqlite", feature = "_async")))]
pub use scaffold::NewMigration;
#[cfg(feature = "dbctx")]
pub use schema::{Database, Migration, TableSchema};
#[cfg(feature = "dbctx")]
pub use compiled::{CompiledQuery, Param, Params};
#[cfg(feature = "dbctx")]
pub use interceptor::Interceptor;
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
pub use strategy::ExecutionStrategy;
#[cfg(all(feature = "_async", feature = "dbctx"))]
#[doc(hidden)]
pub use async_connection::{AsyncDriver, DriverCell};
#[cfg(all(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver"), feature = "dbctx"))]
pub use blocking::{BlockingConnection, BlockingTransaction};
#[cfg(feature = "dbctx")]
pub use shared::{SharedConnection, SharedDriver, SharedTransaction};
pub use constraint::{DeleteBehavior, ForeignKey, Index};
pub use entity::{Entity, EntityValues, KeyValue, QuerySource};
#[cfg(feature = "sql")]
pub use entry::{EntityEntry, Lookup, NavigationEntry};
#[cfg(feature = "sql")]
pub use execute::{AsyncExecutor, Executor};
#[cfg(feature = "sql")]
pub use include::{Include, IncludeScalar};
#[cfg(feature = "_async")]
pub use execute::AsyncStreamExecutor;
#[cfg(feature = "_async")]
pub use futures_core::Stream;
pub use expr::{AggregateFunction, Assignment, Assignments, BinaryOp, Column, DateMath, DatePart, DurationUnit, Expr, Function, IntoExpr, JsonFunction, LikeKind, Node, Number, NumberType, Setters};
pub use group::{Group, GroupedQueryable};
pub use joins::Hop;
pub use linqrs_macros::{DbEnum, Entity, Owned};
#[cfg(feature = "dbctx")]
pub use linqrs_macros::DbContext;
pub use model::{Direction, JoinKind, QueryModel, SetOperator, Source, Statement, Translator};
pub use navigation::{CollectionNavigation, FilteredNavigation, IncludedNavigation, Link, Navigation, Paged, ReferenceNavigation, RelatedRows, RequiredNavigation, Unpaged};
pub use owned::Owned;
pub use projection::Projection;
pub use queryable::{JoinOperand, Ordered, QueryOperand, Queryable, Scalar, Unordered};
pub use raw::{RawSql, SqlPart, SqlRow, SqlRows};
pub use required::Required;
#[cfg(feature = "json")]
pub use json::{Json, JsonType};
#[cfg(feature = "json")]
pub use linqrs_macros::JsonType;
pub use row::{ColumnDefault, FromRow, FromValue, QueryError, RowReader, StoreType};
#[cfg(feature = "sea-query")]
pub use sea::SeaQuery;
pub use snapshot::Snapshot;
#[cfg(feature = "sql")]
pub use sql::SqlQuery;
pub use value::{SqlValue, Value, ValueKind};

/// The `rusqlite` crate that [`Executor`] is implemented for, version 0.43. A `rusqlite`
/// dependency of your own must be the same version.
#[cfg(feature = "db-sqlite")]
pub use rusqlite;
/// The `sqlx` crate that [`AsyncExecutor`] is implemented for, version 0.9.
#[cfg(feature = "_async")]
pub use sqlx;

#[cfg(feature = "db-sqlserver")]
pub use sqlserver::SqlServerConnection;
#[cfg(feature = "db-sqlserver")]
pub use sqlserver_pool::{SqlServerLease, SqlServerPool};
#[cfg(feature = "db-sqlserver")]
pub use tiberius;
