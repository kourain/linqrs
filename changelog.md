# Changelog

## 0.1.0

- First release. The `Linq` trait adds LINQ query operators to every `Iterator`: filtering, projection, partitioning, stable multi-key ordering, grouping, joins, set operations, element access, aggregation and conversion to collections. `linqrs::range`, `linqrs::repeat` and `linqrs::empty` generate sequences.
- `linqrs::query` adds `Queryable<T>`, the counterpart of `IQueryable<T>`. `#[derive(Entity)]` maps a struct to a table. The `query!` and `expr!` macros translate query closures into expression trees at compile time, with captured values bound as parameters. Queries cannot be executed yet.
- Cargo features choose the translator. `sql`, on by default, renders SQL text for PostgreSQL, SQLite or MySQL with `to_sql`. `sea-query` translates into `sea_query::SelectStatement` with `translate(&SeaQuery)`. `query` alone keeps `Queryable` and the macros without a translator. `Translator` and `Queryable::model()` let other crates add backends.
