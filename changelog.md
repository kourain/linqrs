# Changelog

## Unreleased

- The crate is renamed `linqrs`, and the macro crate `linqrs_macros`. Import it as `linqrs` instead of `linq`.
- The `Linq` trait covers `System.Linq.Enumerable` of .NET 10: `select_many_with`, `zip3`, `skip_while_indexed`, `take_while_indexed`, `take_range`, `group_by_with`, `count_by`, `aggregate_by`, `left_join`, `right_join`, `union_by`, `intersect_by`, `except_by`, `first_or_default_with`, `last_or_default_with`, `single_or_default_with`, `element_at_from_end`, `has_any`, `aggregate_with` and `shuffle`. `linqrs::sequence` and `linqrs::infinite_sequence` generate stepped sequences over any `Number`.
- `Queryable` adds the element operators `first`, `single`, `last`, `element_at` and their `_or_default` variants, `min_by` and `max_by`; the aggregates `sum`, `min`, `max`, `average` and `long_count`; the quantifiers `all` and `contains`; `reverse` and `shuffle`; the set operators `union`, `concat`, `intersect` and `except`; `join`, `left_join`, `right_join` and `select_many` (cross join), whose closures take a tuple of columns such as `|(u, o)|`; and `group_by` with `HAVING`, ordering and aggregates over each `Group`, and `count_by`.
- Query closures translate `unwrap_or` to `COALESCE`, `if`/`else if`/`else` to `CASE`, `trim`, `trim_start`, `trim_end`, `replace`, `is_empty`, `abs`, `round`, `floor`, `ceil`, `sqrt`, `powi` and `powf`. `linqrs::query::functions` adds `like` with a raw pattern and `substring`, and any function that takes and returns `Expr` can be called in a closure.
- Breaking changes to the query model: `Node::Column` carries the table position of a join, `Node::Function` takes a list of arguments, `Source::Table` and `Source::Subquery` carry an alias, and `Entity` gains `columns_in`, which `#[derive(Entity)]` generates.

## 0.1.0

- First release. The `Linq` trait adds LINQ query operators to every `Iterator`: filtering, projection, partitioning, stable multi-key ordering, grouping, joins, set operations, element access, aggregation and conversion to collections. `linqrs::range`, `linqrs::repeat` and `linqrs::empty` generate sequences.
- `linqrs::query` adds `Queryable<T>`, the counterpart of `IQueryable<T>`. `#[derive(Entity)]` maps a struct to a table. The `query!` and `expr!` macros translate query closures into expression trees at compile time, with captured values bound as parameters. Queries cannot be executed yet.
- Cargo features choose the translator. `sql`, on by default, renders SQL text for PostgreSQL, SQLite or MySQL with `to_sql`. `sea-query` translates into `sea_query::SelectStatement` with `translate(&SeaQuery)`. `query` alone keeps `Queryable` and the macros without a translator. `Translator` and `Queryable::model()` let other crates add backends.
