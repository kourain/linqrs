# linqrs

LINQ-style query operators for Rust iterators, in the spirit of `System.Linq` from .NET.

The crate is imported as `linqrs`:

```toml
[dependencies]
linqrs = { path = "../linqrs" }
```

```rust
use linqrs::Linq;

let names = ["Ana", "bob", "Cid", "dan"];
let upper: Vec<String> = names
    .iter()
    .where_(|name| name.chars().next().is_some_and(char::is_uppercase))
    .order_by_descending(|name| name.len())
    .then_by(|name| **name)
    .select(|name| name.to_uppercase())
    .to_vec();
assert_eq!(upper, ["ANA", "CID"]);
```

Importing `Linq` adds the operators to every `Iterator`. Sequence operators are lazy. `order_by`, `group_by`, `count_by`, `aggregate_by`, `reverse`, `shuffle` and `take_last` buffer the source when the first element is requested. The operators follow `System.Linq.Enumerable` of .NET 10.

| Category | Operators |
| --- | --- |
| Filtering, projection | `where_`, `where_indexed`, `select`, `select_indexed`, `select_many`, `select_many_with`, `zip3` |
| Partitioning | `chunk`, `take_last`, `skip_last`, `take_range`, `skip_while_indexed`, `take_while_indexed` |
| Ordering | `order_by`, `order_by_descending`, `order`, `order_descending`, `order_with`, `then_by`, `then_by_descending`, `then_with`, `reverse`, `shuffle` |
| Grouping, joining | `group_by`, `group_by_with`, `count_by`, `aggregate_by`, `join`, `group_join`, `left_join`, `right_join` |
| Sets | `distinct`, `distinct_by`, `union`, `union_by`, `intersect`, `intersect_by`, `except`, `except_by` |
| Concatenation | `concat`, `append`, `prepend`, `default_if_empty`, `default_if_empty_with` |
| Elements | `first`, `first_or_default`, `first_or_default_with`, `last_or_default`, `last_or_default_with`, `single`, `single_or_default`, `single_or_default_with`, `element_at`, `element_at_or_default`, `element_at_from_end` |
| Aggregation | `has_any`, `contains`, `sequence_equal`, `aggregate`, `aggregate_with`, `average` |
| Conversion | `to_vec` (alias `to_list`), `to_array`, `to_hash_set`, `to_dictionary`, `to_lookup` |
| Generation | `linqrs::range`, `linqrs::repeat`, `linqrs::empty`, `linqrs::sequence`, `linqrs::infinite_sequence` |

`where` is a Rust keyword, so the filter operator is `where_`. Operators that `Iterator` already has are not redefined, so the two traits never conflict: use `skip`, `take`, `skip_while`, `take_while`, `count`, `sum`, `min`, `max`, `any`, `all`, `last`, `zip` and `reduce` directly. Predicate overloads such as `First(predicate)` are written as `.where_(predicate).first()`. `Any()` without a predicate is `has_any()`, because `Iterator::any` takes one. Overloads that .NET tells apart by their arguments get a suffix: `_with` for an explicit value or an extra selector, `_indexed` for a selector that receives the index. `Take(Range)` takes ranges from the start only and `ElementAt(^n)` is `element_at_from_end(n)`; `take_last` and `skip_last` cover the other ranges. `IEqualityComparer` overloads are replaced by the `_by` operators, and `Cast`, `OfType` and `AsEnumerable` have no counterpart because Rust iterators are typed statically.

Operators that throw in .NET return a value instead. `first`, `element_at` and `average` return `None` for a missing element. `single`, `single_or_default` and `to_dictionary` return `Err(LinqError)` for no elements, more than one element or a duplicate key.

## Queries over tables

`linqrs::query` is the counterpart of `IQueryable<T>`. Its expression tree is an intermediate form: a translator turns it into SQL text or into another library's query builder. Pick translators with Cargo features:

| Feature | Default | Provides |
| --- | --- | --- |
| `sql` | yes | The built-in translator: `to_sql` with `Postgres`, `Sqlite` or `MySql` returns SQL text and its parameters. |
| `sea-query` | no | `translate(&SeaQuery)` returns a `sea_query::SelectStatement` for SeaORM, `sea-query-binder` or any sea-query backend. |
| `query` | with either | `Queryable`, `#[derive(Entity)]`, `query!` and `expr!`, without a translator. |

With `default-features = false` and no feature, only the iterator operators remain. Every translator implements `linqrs::query::Translator`, and `Queryable::model()` exposes the query as a `QueryModel`, so another backend can be added outside this crate.

```toml
# Built-in SQL only
linqrs = { path = "../linqrs" }
# sea-query only
linqrs = { path = "../linqrs", default-features = false, features = ["sea-query"] }
```

Rust cannot inspect a closure at run time, so the `query!` macro reads the closures of a method chain at compile time and turns them into an expression tree. A translator then renders the tree.

```rust
use linqrs::query;
use linqrs::query::{Entity, Postgres};

#[derive(Entity)]
#[entity(table = "users")]
struct User {
    id: i64,
    name: String,
    age: i32,
    email: Option<String>,
}

let min_age = 18;
let ids = [1i64, 2, 3];
let users = query!(User::query()
    .where_(|u| u.age >= min_age && u.name.starts_with("A") && ids.contains(&u.id))
    .order_by_descending(|u| u.age)
    .then_by(|u| u.name)
    .select(|u| (u.id, u.name))
    .take(10));

let sql = users.to_sql(&Postgres);
// SELECT "id", "name" FROM "users"
// WHERE "age" >= $1 AND "name" LIKE $2 ESCAPE '\' AND "id" IN ($3, $4, $5)
// ORDER BY "age" DESC, "name" LIMIT 10
// sql.params == [Int(18), Text("A%"), Int(1), Int(2), Int(3)]
```

`query!` translates the closures passed to the query methods below, including closures inside a group closure such as `g.sum(|u| u.age)`. To translate one closure on its own, use `expr!(|u| u.age >= 18)`. Closures receive the column handles that `#[derive(Entity)]` generates, so a typo in a column name or a comparison between mismatched types fails to compile.

| In a query closure | SQL |
| --- | --- |
| `u.age`, `u.name` | a column |
| a captured variable, literal or any expression that does not use `u` | a bound parameter, evaluated once in Rust |
| `==`, `!=`, `<`, `<=`, `>`, `>=` | `=`, `<>`, `<`, `<=`, `>`, `>=` |
| `&&`, `\|\|`, `!` | `AND`, `OR`, `NOT` |
| `+`, `-`, `*`, `/`, `%`, unary `-` | the same operators |
| `starts_with(x)`, `ends_with(x)`, `contains(x)` | `LIKE` with `%` and `_` in `x` escaped |
| `to_lowercase()`, `to_uppercase()`, `len()` | `LOWER`, `UPPER`, the character length function |
| `is_none()`, `is_some()`, `== None`, `!= None` | `IS NULL`, `IS NOT NULL` |
| `list.contains(&u.id)` on a captured collection | `IN (...)`, or `1 = 0` for an empty list |
| `u.email.unwrap_or(x)` | `COALESCE("email", x)` |
| `if c { a } else if d { b } else { e }` | `CASE WHEN c THEN a WHEN d THEN b ELSE e END` |
| `trim()`, `trim_start()`, `trim_end()`, `replace(a, b)`, `is_empty()` | `TRIM`, `LTRIM`, `RTRIM`, `REPLACE`, `= ''` |
| `abs()`, `round()`, `floor()`, `ceil()`, `sqrt()`, `powi(n)`, `powf(n)` | `ABS`, `ROUND`, `FLOOR`, `CEILING`, `SQRT`, `POWER` |
| `functions::like(u.name, "A_%")` | `LIKE` with the pattern as written, like `EF.Functions.Like` |
| `functions::substring(u.name, start, length)` | `SUBSTR`, with `start` counted from 0 as in .NET |
| any other function call with a column argument | the function called with the arguments as expressions |

Anything else that uses `u`, such as a cast or an unknown method, is a compile error that points at the expression.

`Queryable` follows `System.Linq.Queryable` of .NET 10 as far as SQL can express it:

| Category | Operators | SQL |
| --- | --- | --- |
| Filtering, projection | `where_`, `select` | `WHERE`, the select list |
| Ordering | `order_by`, `order_by_descending`, `then_by`, `then_by_descending`, `reverse`, `shuffle` | `ORDER BY`, `ORDER BY RANDOM()` |
| Partitioning | `skip`, `take`, `distinct` | `OFFSET`, `LIMIT`, `DISTINCT` |
| Sets | `union`, `concat`, `intersect`, `except` | `UNION`, `UNION ALL`, `INTERSECT`, `EXCEPT` |
| Joins | `join`, `left_join`, `right_join`, `select_many` | `INNER`, `LEFT`, `RIGHT`, `CROSS JOIN` |
| Grouping | `group_by`, then `where_`, `order_by`, `select` on the groups; `count_by` | `GROUP BY`, `HAVING` |
| Elements | `first`, `first_or_default`, `single`, `single_or_default`, `last`, `last_or_default`, `element_at`, `element_at_or_default`, `min_by`, `max_by` | `LIMIT 1`, `LIMIT 2`, `OFFSET n` |
| Aggregation | `count`, `long_count`, `any`, `all`, `contains`, `sum`, `min`, `max`, `average` | `COUNT(*)`, `EXISTS`, `NOT EXISTS`, `IN`, `SUM`, `MIN`, `MAX`, `AVG` |

A query only builds a statement. Operators that run a query in .NET, such as `first` or `count`, return a `Scalar` that renders the statement, and the `_or_default` variants differ from the others only in the Rust type they promise. Calling `where_`, `order_by` or `distinct` after `skip` or `take` wraps the paged query in a subquery, as LINQ semantics require, and so does `where_` after a group's `select`.

After a join, closures receive both tables' columns as a tuple, and columns are qualified with the aliases `j0`, `j1` and so on. A group closure receives a `Group` with `key()`, `count()`, `long_count()`, `sum`, `min`, `max` and `average`:

```rust
#[derive(Entity)]
#[entity(table = "orders")]
struct Order {
    id: i64,
    user_id: i64,
    total: f64,
}

let totals = query!(User::query()
    .join(Order::query(), |u| u.id, |o| o.user_id)
    .where_(|(u, o)| u.age >= 18 && o.total > 0.0)
    .group_by(|(u, _)| u.name)
    .where_(|g| g.count() > 1)
    .order_by_descending(|g| g.sum(|(_, o)| o.total))
    .select(|g| (g.key(), g.count(), g.sum(|(_, o)| o.total))));
// SELECT "j0"."name", COUNT(*), SUM("j1"."total")
// FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id"
// WHERE "j0"."age" >= $1 AND "j1"."total" > $2
// GROUP BY "j0"."name" HAVING COUNT(*) > $3 ORDER BY SUM("j1"."total") DESC
```

`Queryable` leaves out the operators that SQL cannot express and that Entity Framework Core does not translate either: `Aggregate`, `AggregateBy`, `Append`, `Prepend`, `Chunk`, `Index`, `SequenceEqual`, `SkipWhile`, `TakeWhile`, `SkipLast`, `TakeLast`, `Zip`, `DistinctBy`, `UnionBy`, `IntersectBy`, `ExceptBy`, a standalone `GroupJoin` and `DefaultIfEmpty`. `Cast` and `OfType` are left out on purpose, and Entity Framework features that need a database connection or change tracking, such as `Include`, `AsNoTracking`, `ToListAsync` or `SaveChanges`, are out of scope.

Current limits:

- Queries only render SQL. Running them against a database is not implemented yet.
- The macros expand to paths under `::linqrs`, so the crate must be used under that name.
- `len()` counts characters in SQL but bytes in Rust. Whether `LIKE` is case-sensitive depends on the database and its collation.
- After a subquery, outer clauses refer to columns by name, so a column that an inner `select` computed or dropped cannot be used.
- A joined query cannot be wrapped in a subquery, because the subquery would hide its table aliases: `where_`, `order_by`, `distinct`, `select` and `group_by` after `skip` or `take` panic on a join, and so does joining a join again after `select`, `distinct`, `skip`, `take` or `group_by`.
- `right_join` needs SQLite 3.39 or later. `floor`, `ceil`, `sqrt` and `powi` need SQLite built with its math functions.
- No date and time types yet: `Value` has no date variant.

The same query through sea-query:

```rust
use linqrs::query::SeaQuery;
use sea_query::PostgresQueryBuilder;

let (sql, values) = users.translate(&SeaQuery).build(PostgresQueryBuilder);
```

With sea-query, a pattern taken from a column, such as `u.name.starts_with(u.code)`, uses `CONCAT`, which SQLite supports from version 3.44. A `skip` without `take` adds `LIMIT 9223372036854775807`, because sea-query writes a bare `OFFSET` that MySQL and SQLite reject.
