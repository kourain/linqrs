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
#[proc_macro_derive(Entity, attributes(entity))]
pub fn derive_entity(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    entity::expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Translates one query closure, such as `expr!(|u| u.age >= 18)`, into a closure that
/// builds an expression tree.
#[proc_macro]
pub fn expr(input: TokenStream) -> TokenStream {
    let closure = parse_macro_input!(input as ExprClosure);
    translate::closure(&closure).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Translates every closure passed to a query method in a method chain, such as
/// `query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name))`.
#[proc_macro]
pub fn query(input: TokenStream) -> TokenStream {
    let expr = parse_macro_input!(input as syn::Expr);
    translate::chain(expr).unwrap_or_else(syn::Error::into_compile_error).into()
}
