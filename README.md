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

Importing `Linq` adds the operators to every `Iterator`. Sequence operators are lazy. `order_by`, `group_by`, `reverse` and `take_last` buffer the source when the first element is requested.

| Category | Operators |
| --- | --- |
| Filtering, projection | `where_`, `where_indexed`, `select`, `select_indexed`, `select_many` |
| Partitioning | `chunk`, `take_last`, `skip_last` |
| Ordering | `order_by`, `order_by_descending`, `order`, `order_descending`, `order_with`, `then_by`, `then_by_descending`, `then_with`, `reverse` |
| Grouping, joining | `group_by`, `join`, `group_join` |
| Sets | `distinct`, `distinct_by`, `union`, `intersect`, `except` |
| Concatenation | `concat`, `append`, `prepend`, `default_if_empty`, `default_if_empty_with` |
| Elements | `first`, `first_or_default`, `last_or_default`, `single`, `single_or_default`, `element_at`, `element_at_or_default` |
| Aggregation | `contains`, `sequence_equal`, `aggregate`, `average` |
| Conversion | `to_vec` (alias `to_list`), `to_array`, `to_hash_set`, `to_dictionary`, `to_lookup` |
| Generation | `linqrs::range`, `linqrs::repeat`, `linqrs::empty` |

`where` is a Rust keyword, so the filter operator is `where_`. Operators that `Iterator` already has are not redefined, so the two traits never conflict: use `skip`, `take`, `skip_while`, `take_while`, `count`, `sum`, `min`, `max`, `any`, `all`, `last`, `zip` and `reduce` directly. Predicate overloads such as `First(predicate)` are written as `.where_(predicate).first()`.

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

`query!` translates the closures passed to `where_`, `select`, `order_by`, `order_by_descending`, `then_by` and `then_by_descending`. To translate one closure on its own, use `expr!(|u| u.age >= 18)`. Closures receive the column handles that `#[derive(Entity)]` generates, so a typo in a column name or a comparison between mismatched types fails to compile.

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

Anything else that uses `u`, such as a cast, an `if` or an unknown method, is a compile error that points at the expression. `count()` and `any()` turn a query into `SELECT COUNT(*)` and `SELECT EXISTS (...)`. Calling `where_`, `order_by` or `distinct` after `skip` or `take` wraps the paged query in a subquery, as LINQ semantics require.

Current limits:

- Queries only render SQL. Running them against a database is not implemented yet.
- The macros expand to paths under `::linqrs`, so the crate must be used under that name.
- `len()` counts characters in SQL but bytes in Rust. Whether `LIKE` is case-sensitive depends on the database and its collation.
- After a subquery, outer clauses refer to columns by name, so a column that an inner `select` computed or dropped cannot be used.

The same query through sea-query:

```rust
use linqrs::query::SeaQuery;
use sea_query::PostgresQueryBuilder;

let (sql, values) = users.translate(&SeaQuery).build(PostgresQueryBuilder);
```

With sea-query, a pattern taken from a column, such as `u.name.starts_with(u.code)`, uses `CONCAT`, which SQLite supports from version 3.44. A `skip` without `take` adds `LIMIT 9223372036854775807`, because sea-query writes a bare `OFFSET` that MySQL and SQLite reject.
