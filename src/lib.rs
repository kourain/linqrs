//! LINQ-style query operators for Rust iterators.
//!
//! Import [`Linq`] to add the operators to every [`Iterator`]. Operators that return a
//! sequence are lazy, like deferred execution in .NET. Operators that need the whole
//! source, such as [`Linq::order_by`] and [`Linq::group_by`], buffer it when the first
//! element is requested.
//!
//! ```
//! use linqrs::Linq;
//!
//! let names = ["Ana", "bob", "Cid", "dan"];
//! let upper: Vec<String> = names
//!     .iter()
//!     .where_(|name| name.chars().next().is_some_and(char::is_uppercase))
//!     .order_by_descending(|name| name.len())
//!     .then_by(|name| **name)
//!     .select(|name| name.to_uppercase())
//!     .to_vec();
//! assert_eq!(upper, ["ANA", "CID"]);
//! ```
//!
//! [`Iterator`] already provides many LINQ operators under their Rust names, and `Linq`
//! does not redefine them, so both traits can be in scope without ambiguity:
//!
//! | .NET | Rust |
//! | --- | --- |
//! | `Skip`, `Take`, `SkipWhile`, `TakeWhile` | `skip`, `take`, `skip_while`, `take_while` |
//! | `Count`, `Sum`, `Min`, `Max`, `MinBy`, `MaxBy` | `count`, `sum`, `min`, `max`, `min_by_key`, `max_by_key` |
//! | `Any(predicate)`, `All(predicate)` | `any`, `all` |
//! | `Last`, `Zip`, `Aggregate(func)` | `last`, `zip`, `reduce` |
//!
//! Predicate overloads such as `First(predicate)` are written as `.where_(predicate).first()`.
//!
//! Operators that throw in .NET return a [`LinqResult`], whose [`LinqError`] says what was
//! wrong. `last`, `min`, `max` and `reduce` of [`Iterator`] return an `Option`, so those that
//! return a [`LinqResult`] are [`Linq::last_`], [`Linq::min_`], [`Linq::max_`] and
//! [`Linq::reduce_`], and beside them [`Linq::min_by_`] and [`Linq::max_by_`].

mod error;
mod generation;
mod grouping;
mod linq;
mod numeric;
mod ordered;
#[cfg(feature = "query")]
pub mod query;

pub use error::{LinqError, LinqResult};
pub use generation::{empty, infinite_sequence, range, repeat, sequence};
pub use grouping::Grouping;
pub use linq::Linq;
#[cfg(feature = "query")]
pub use linqrs_macros::{expr, query, sql};
#[cfg(feature = "dbctx")]
pub use linqrs_macros::migrations;
pub use numeric::{Average, Number};
pub use ordered::OrderedEnumerable;
