//! Macros for the `linqrs` crate. Use them through `linqrs`, which re-exports them.

mod entity;
mod translate;

use proc_macro::TokenStream;
use syn::{DeriveInput, ExprClosure, parse_macro_input};

/// Maps a struct with named fields to a table and generates its column handles.
///
/// The table defaults to the struct name in snake case and each column to its field name.
/// Override them with `#[entity(table = "...")]` on the struct and
/// `#[entity(column = "...")]` on a field.
///
/// ```no_run
/// use linqrs::query::{Entity, Postgres};
///
/// #[derive(Entity)]
/// #[entity(table = "people")]
/// struct Person {
///     id: i64,
///     #[entity(column = "full_name")]
///     name: String,
/// }
///
/// assert_eq!(Person::TABLE, "people");
/// assert_eq!(Person::COLUMNS, ["id", "full_name"]);
/// assert_eq!(Person::query().to_sql(&Postgres).sql, r#"SELECT "id", "full_name" FROM "people""#);
/// ```
#[proc_macro_derive(Entity, attributes(entity))]
pub fn derive_entity(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    entity::expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Translates one query closure, such as `expr!(|u| u.age >= 18)`, into a closure that
/// builds an expression tree.
///
/// ```no_run
/// use linqrs::expr;
/// use linqrs::query::{Entity, Postgres};
///
/// #[derive(Entity)]
/// #[entity(table = "users")]
/// struct User {
///     id: i64,
///     age: i32,
/// }
///
/// let adult = expr!(|u: User| u.age >= 18);
/// let sql = User::query().where_(adult).to_sql(&Postgres);
/// assert_eq!(sql.sql, r#"SELECT "id", "age" FROM "users" WHERE "age" >= $1"#);
/// ```
#[proc_macro]
pub fn expr(input: TokenStream) -> TokenStream {
    let closure = parse_macro_input!(input as ExprClosure);
    translate::closure(&closure).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Translates every closure passed to a query method in a method chain, such as
/// `query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name))`.
///
/// ```no_run
/// use linqrs::query;
/// use linqrs::query::{Entity, Postgres};
///
/// #[derive(Entity)]
/// #[entity(table = "users")]
/// struct User {
///     id: i64,
///     name: String,
///     age: i32,
/// }
///
/// let min_age = 18;
/// let sql = query!(User::query().where_(|u| u.age >= min_age).order_by(|u| u.name).select(|u| u.id)).to_sql(&Postgres);
/// assert_eq!(sql.sql, r#"SELECT "id" FROM "users" WHERE "age" >= $1 ORDER BY "name""#);
/// ```
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    let expr = parse_macro_input!(input as syn::Expr);
    translate::chain(expr).unwrap_or_else(syn::Error::into_compile_error).into()
}
