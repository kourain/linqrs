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
| Elements | `first`, `first_or_default`, `first_or_default_with`, `last_`, `last_or_default`, `last_or_default_with`, `single`, `single_or_default`, `single_or_default_with`, `element_at`, `element_at_or_default`, `element_at_from_end` |
| Aggregation | `has_any`, `contains`, `sequence_equal`, `aggregate`, `aggregate_with`, `reduce_`, `min_`, `max_`, `min_by_`, `max_by_`, `average` |
| Conversion | `to_vec` (alias `to_list`), `to_array`, `to_hash_set`, `to_dictionary`, `to_lookup` |
| Generation | `linqrs::range`, `linqrs::repeat`, `linqrs::empty`, `linqrs::sequence`, `linqrs::infinite_sequence` |

`where` is a Rust keyword, so the filter operator is `where_`. Operators that `Iterator` already has are not redefined, so the two traits never conflict: use `skip`, `take`, `skip_while`, `take_while`, `count`, `sum`, `min`, `max`, `any`, `all`, `last`, `zip` and `reduce` directly. Predicate overloads such as `First(predicate)` are written as `.where_(predicate).first()`. `Any()` without a predicate is `has_any()`, because `Iterator::any` takes one. Overloads that .NET tells apart by their arguments get a suffix: `_with` for an explicit value or an extra selector, `_indexed` for a selector that receives the index. `Take(Range)` takes ranges from the start only and `ElementAt(^n)` is `element_at_from_end(n)`; `take_last` and `skip_last` cover the other ranges. `IEqualityComparer` overloads are replaced by the `_by` operators, and `Cast`, `OfType` and `AsEnumerable` have no counterpart because Rust iterators are typed statically.

Operators that throw in .NET return a value instead. `first`, `single`, `single_or_default`, `element_at`, `element_at_from_end`, `last_`, `min_`, `max_`, `min_by_`, `max_by_`, `reduce_`, `average` and `to_dictionary` return a `LinqResult<T>`, which is a `Result<T, LinqError>`: the error is `NoElements`, `MoreThanOneElement`, `IndexOutOfRange` or `DuplicateKey`. `last`, `min`, `max` and `reduce` without the underscore are those of `Iterator` and return an `Option`. `min_by_` and `max_by_` take a key, like `min_by_key` and `max_by_key`.

## Queries over tables

`linqrs::query` is the counterpart of `IQueryable<T>`. Its expression tree is an intermediate form: a translator turns it into SQL text or into another library's query builder. No Cargo feature is on by default, so the crate has only the iterator operators above until you pick a translator or a database:

| Feature | Provides |
| --- | --- |
| `sql` | The built-in translator: `to_sql` with `Postgres`, `Sqlite`, `MySql` or `SqlServer` returns SQL text and its parameters. |
| `sea-query` | `translate(&SeaQuery)` returns a `sea_query::SelectStatement` for SeaORM, `sea-query-binder` or any sea-query backend. |
| `query` | `Queryable`, `#[derive(Entity)]`, `#[derive(DbEnum)]`, `query!`, `expr!` and `sql!`, without a translator. Every other feature includes it. |
| `db-sqlite` | Runs queries on SQLite with `rusqlite`: `to_list_on(&connection)` and `execute_on(&connection)`. Includes `sql`. |
| `db-sqlite-async` | Runs queries on SQLite with `sqlx` and Tokio: `to_list_on_async(&pool)` and `execute_on_async(&pool)`. Includes `sql`. |
| `db-postgres` | Runs queries on [PostgreSQL](#postgresql) with `sqlx` and Tokio, and with `dbctx` also in blocking programs. Includes `sql`. |
| `db-mysql` | Runs queries on [MySQL](#mysql) with `sqlx` and Tokio, and with `dbctx` also in blocking programs. Includes `sql`. |
| `db-sqlserver` | Runs queries on [SQL Server](#sql-server) with `tiberius` and Tokio, and with `dbctx` also in blocking programs. Includes `sql`. |
| `dbctx` | Binds a query to a connection or pool, like `DbSet<T>`: `Table<E, S>`, `to_list()`, `first_async()`. Combine it with a feature whose name starts with `db-`. |
| `time` | Date and time columns of the crate `time`: `PlainDateTime`, `UtcDateTime`, `OffsetDateTime`, `Date`, `Time`. |
| `uuid` | GUID columns: `Uuid`. |
| `rust_decimal` | Decimal columns: `Decimal`. |
| `enumflags2` | Columns that hold a set of flags, like an enum with `[Flags]`: `BitFlags<T>` of the crate `enumflags2`. |
| `json` | Columns that hold a [JSON document](#json-documents): `Json<T>` for what `serde` reads and writes. |

Every translator implements `linqrs::query::Translator`, and `Queryable::model()` exposes the query as a `QueryModel`, so another backend can be added outside this crate.

```toml
# Built-in SQL only
linqrs = { path = "../linqrs", features = ["sql"] }
# sea-query only
linqrs = { path = "../linqrs", features = ["sea-query"] }
# Run queries on SQLite, blocking and async, on tables bound to the database
linqrs = { path = "../linqrs", features = ["db-sqlite", "db-sqlite-async", "dbctx"] }
# Run queries on PostgreSQL, or on MySQL
linqrs = { path = "../linqrs", features = ["db-postgres", "dbctx"] }
linqrs = { path = "../linqrs", features = ["db-mysql", "dbctx"] }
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
| `+`, `-`, `*`, `/`, `%`, unary `-` on numbers, and `&`, `\|` on integers and sets of flags | the same operators |
| `u.name + "!"`, `"Dr. " + u.name` | `"name" \|\| ?`, or `CONCAT` on MySQL |
| `starts_with(x)`, `ends_with(x)` | `LIKE` with `%` and `_` in `x` escaped, or `SUBSTR("name", ...) = "code"` when `x` is a column |
| `contains(x)` | the same `LIKE`, or `INSTR("name", x) > 0` on SQLite and `STRPOS` or `INSTR` for a column elsewhere |
| `to_lowercase()`, `to_uppercase()`, `len()` | `LOWER`, `UPPER`, the character length function |
| `is_none()`, `is_some()`, `== None`, `!= None` | `IS NULL`, `IS NOT NULL` |
| `list.contains(&u.id)` on a captured collection | `IN (...)`, or `1 = 0` for an empty list |
| `db.order.where_(\|o\| o.user_id == u.id).any()`, or another query that returns one value | a [subquery](#subqueries): `EXISTS (SELECT ...)`, `(SELECT COUNT(*) ...)` |
| `db.order.select(\|o\| o.user_id).contains(&u.id)` | `IN (SELECT ...)` |
| `o.user.name`, `u.orders.any()` on a field with related entities | a [navigation](#navigations-in-closures): a column of a joined table, or a subquery |
| `u.email.unwrap_or(x)` | `COALESCE("email", x)` |
| `u.email.unwrap()` | the column itself, like `.Value` in Entity Framework: a missing value stays `NULL` |
| `e.at.year()`, `month()`, `date()` and other parts of [dates and times](#parts-of-dates-and-times) | `CAST(strftime('%Y', "at") AS INTEGER)` on SQLite, `EXTRACT(YEAR FROM "at")` on PostgreSQL, `YEAR(...)` on MySQL |
| `if c { a } else if d { b } else { e }` | `CASE WHEN c THEN a WHEN d THEN b ELSE e END` |
| `trim()`, `trim_start()`, `trim_end()`, `replace(a, b)`, `is_empty()` | `TRIM`, `LTRIM`, `RTRIM`, `REPLACE`, `= ''` |
| `abs()`, `round()`, `floor()`, `ceil()`, `sqrt()`, `powi(n)`, `powf(n)` | `ABS`, `ROUND`, `FLOOR`, `CEILING`, `SQRT`, `POWER` |
| `trunc()`, `signum()`, `exp()`, `ln()`, `log10()`, `sin()` to `atan()`, `y.atan2(x)` | `TRUNC`, `SIGN`, `EXP`, `LN`, `LOG10`, `SIN` and so on. `signum` is for integers and decimals, those after it for `f64` |
| `u.age.max(18)`, `u.price.min(limit)`, also for dates, times and durations | `GREATEST`, `LEAST`, or `MAX`, `MIN` on SQLite |
| `u.name.find("a")` | `NULLIF(INSTR("name", ?), 0) - 1`, an `Option` in characters, not bytes |
| `g.join_text(\|u\| u.name, ", ")` on a group | `STRING_AGG`, or `GROUP_CONCAT` on SQLite and MySQL, in no certain order |
| `u.age as f64`, `f64::from(u.age)`, `Decimal::from(u.age)` | `CAST(... AS ...)`, which cuts a fraction off as `as` does in Rust |
| `functions::like(u.name, "A_%")` | `LIKE` with the pattern as written, like `EF.Functions.Like` |
| `functions::substring(u.name, start, length)` | `SUBSTR`, with `start` counted from 0 as in .NET |
| `contains(x)`, `intersects(x)`, `is_empty()` on a set of [flags](#flags) | `("flags" & x) = x`, `("flags" & x) > 0`, `"flags" = 0` |
| `e.at + Duration::days(7)`, `e.ended.unwrap() - e.at` | a function on SQLite, see [calculating with dates and times](#calculating-with-dates-and-times) |
| any other function call with a column argument | the function called with the arguments as expressions |

Anything else that uses `u`, such as an unknown method, is a compile error that points at the expression. What a closure cannot express, write as [SQL by hand](#sql-by-hand).

A comparison with a missing value is true or false, as in Rust and C#, and not unknown as in SQL. `u.email != Some("a")` and `!(u.email == Some("a"))` keep the users without an email, `![Some("a"), None].contains(&u.email)` leaves them out, and two missing values are equal. Like Entity Framework, the query adds the checks for `NULL` that this takes, `"email" <> ? OR "email" IS NULL`, and only for what can be `NULL`: an `Option`, a column on the side of an outer join that has no match, or a subquery that finds no row. `<` and the other order comparisons with a missing value are false, as in C#; in Rust, `None` comes before every value. For `+`, a missing text is empty, as in C#: `u.email + Some("!")` is `COALESCE("email", '') || '!'`. A missing number makes the sum missing.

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

A query only builds a statement until it is run (see [Running queries](#running-queries)). Operators that run a query in .NET, such as `first` or `count`, return a `Scalar` that renders the statement and decodes its result. Calling `where_`, `order_by` or `distinct` after `skip` or `take` wraps the paged query in a subquery, as LINQ semantics require, and so does `where_` after a group's `select`. The outer query repeats the order of the page, which a subquery loses, as Entity Framework does.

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

`Queryable` leaves out the operators that SQL cannot express and that Entity Framework Core does not translate either: `Aggregate`, `AggregateBy`, `Append`, `Prepend`, `Chunk`, `Index`, `SequenceEqual`, `SkipWhile`, `TakeWhile`, `SkipLast`, `TakeLast`, `Zip`, `DistinctBy`, `UnionBy`, `IntersectBy`, `ExceptBy`, a standalone `GroupJoin` and `DefaultIfEmpty`. `Cast` and `OfType` are left out on purpose. `Include`, `AsNoTracking`, `SaveChanges` and the other operators that need a database are described under [Running queries](#running-queries).

Current limits:

- Only SQLite can run queries. Other databases only render SQL for now.
- `update` tells the context which tracked entity changed, where Entity Framework detects it at `SaveChanges`. `save_changes` writes one entity per statement.
- `to_list` reads every row into memory before it returns; `as_stream` and `for_each` read one row at a time.
- The macros expand to paths under `::linqrs`, so the crate must be used under that name.
- `len()` counts characters in SQL but bytes in Rust.
- Whether `LIKE` tells upper and lower case apart depends on the database and its collation. On SQLite, it ignores the case of the letters A to Z, so `starts_with` and `ends_with` with a value do too, as in Entity Framework, while `contains` does not, nor do both with a column.
- Closures take the entity's columns, also after a `select`. After `distinct`, a group's `select`, a set operation or a join, only the columns that the `select` before it chose are left: a query that uses another one panics when it is built, since SQLite would take the name for a string.
- A joined query cannot be wrapped in a subquery, because the subquery would hide its table aliases: `where_`, `order_by`, `distinct`, `select` and `group_by` after `skip` or `take` panic on a join, and so does joining a join again after `select`, `distinct`, `skip`, `take` or `group_by`.
- `right_join` needs SQLite 3.39 or later. `floor`, `ceil`, `sqrt`, `powi` and `powf` call SQLite's math functions, which the SQLite bundled with `rusqlite` and `sqlx` lacks: the executors of this crate define them on a connection before a statement that calls them. SQL from `to_sql` that runs elsewhere needs SQLite built with its math functions.
- Dates and times need the `time` feature, GUIDs the `uuid` feature and decimals the `rust_decimal` feature.
- SQL for SQLite compares, sorts and calculates decimals and times with an offset with functions named `linqrs_...`, which the executors of this crate define on a connection. To run SQL from `to_sql` elsewhere, implement `Dialect` with `has_decimals` true, which compares them as the text they are. SQL from `SeaQuery` always does. An index on such a column is not used to compare or sort it. The time, the parts of a second and the parts of a time with an offset are read with such functions too, and so are calculations with dates and times.
- `SeaQuery` writes number conversions with the type names of the SQL standard, which MySQL does not accept in a `CAST`. MySQL has `INTERSECT` and `EXCEPT` from version 8.0.31, and `contains` on a query uses `INTERSECT` to find a missing value.

The same query through sea-query:

```rust
use linqrs::query::SeaQuery;
use sea_query::PostgresQueryBuilder;

let (sql, values) = users.translate(&SeaQuery).build(PostgresQueryBuilder);
```

With sea-query, texts joined with `+` and `contains` with a column, such as `u.name.contains(u.code)`, use `CONCAT`, which SQLite supports from version 3.44. `contains` is always a `LIKE`, which ignores the case of letters on SQLite, since `SeaQuery` does not know the database. A `skip` without `take` adds `LIMIT 9223372036854775807`, because sea-query writes a bare `OFFSET` that MySQL and SQLite reject.

### Subqueries

A closure can use another query, like `db.Posts.Any(p => p.BlogId == b.Id)` in a `Where` of Entity Framework. The closures of that query use its own columns and those of the queries around it. It returns one value, so it ends with an operator such as `any`, `count` or `first_or_default`, or it is asked with `contains` whether it has a value:

```rust
let active = query!(db.blog
    .where_(|b| db.post.where_(|p| p.blog_id == b.id && p.stars > 3).any())
    .select(|b| (b.name, db.post.where_(|p| p.blog_id == b.id).count())));
// SELECT "name", (SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id") FROM "blogs"
// WHERE EXISTS (SELECT 1 FROM "posts" AS "t1" WHERE "t1"."blog_id" = "blogs"."id" AND "t1"."stars" > ?)

let tagged = query!(db.post.where_(|p| db.tag.select(|t| t.post_id).contains(&p.id)).select(|p| p.title));
// SELECT "title" FROM "posts" WHERE "id" IN (SELECT "t0"."post_id" FROM "tags" AS "t0")
```

| Entity Framework | linqrs |
| --- | --- |
| `Where(b => db.Posts.Any(p => p.BlogId == b.Id))` | `where_(\|b\| db.post.where_(\|p\| p.blog_id == b.id).any())` |
| `Where(b => db.Posts.Count(p => p.BlogId == b.Id) > 1)` | `where_(\|b\| db.post.where_(\|p\| p.blog_id == b.id).count() > 1)` |
| `Where(b => db.Posts.Select(p => p.BlogId).Contains(b.Id))` | `where_(\|b\| db.post.select(\|p\| p.blog_id).contains(&b.id))` |
| `Where(p => p.Likes > db.Posts.Average(q => q.Likes))` | `where_(\|p\| Some(p.likes as f64) > db.post.average(\|q\| q.likes))` |
| `Select(b => db.Posts.Where(p => p.BlogId == b.Id).OrderBy(p => p.Id).Select(p => p.Title).FirstOrDefault())` | `select(\|b\| db.post.where_(\|p\| p.blog_id == b.id).order_by(\|p\| p.id).select(\|p\| p.title).first_or_default())` |
| `ExecuteUpdate(s => s.SetProperty(b => b.PostCount, b => db.Posts.Count(p => p.BlogId == b.Id)))` | `execute_update(\|b\| b.post_count.set(db.post.where_(\|p\| p.blog_id == b.id).long_count()))` |

- Every closure takes subqueries: also those of `order_by`, `group_by`, a join, `has_query_filter` and `execute_update`, and those of another subquery. A query that a variable holds is one too: after `let average = query!(db.post.average(|p| p.likes));`, write `where_(|p| Some(p.likes as f64) > average)`.
- A subquery without a row is a missing value: `first_or_default`, `min`, `max` and `average` return an `Option`, and one `Option` where the column has one already. `FirstOrDefault()` of a number is 0 in Entity Framework.
- SQL reports no missing row, and no second one, inside a statement. `single` takes the first row, as in Entity Framework, and `first` without a row is `NULL`, which fails when it is read as a type that is no `Option`.
- A list of rows is no value. To load the posts of each blog, [include](#loading-related-rows) them.
- A subquery runs in the statement of the query around it, on the source of that one, like the other side of a join.
- In the closure of a group, a subquery can use `g.key()`, but no value of the group's rows, such as `g.count()`.
- Iterators in a closure stay Rust, such as `names.iter().all(|n| n.len() > 1)`. Their operators have the names of those of a query, so the macro looks for a method that returns an iterator: call `into_iter()` on one that a variable holds.

### Navigations in closures

A closure can use the [fields with related entities](#loading-related-rows) of its entity, like the navigations of Entity Framework. The columns of one entity are those of a table that the query joins by the foreign key, and a list of entities is a subquery:

```rust
let posts = query!(db.post
    .where_(|p| p.blog.owner.name == "Ann" && p.stars > 3)
    .order_by(|p| p.blog.name)
    .select(|p| (p.title, p.blog.name)));
// SELECT "j0"."title", "j1"."name" FROM "posts" AS "j0"
// LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id"
// LEFT JOIN "authors" AS "j2" ON "j1"."owner_id" = "j2"."id"
// WHERE "j2"."name" = ? AND "j0"."stars" > ? ORDER BY "j1"."name"

let blogs = query!(db.blog
    .where_(|b| b.posts.where_(|p| p.stars > 3).any())
    .select(|b| (b.name, b.owner.name, b.posts.count())));
// ... WHERE EXISTS (SELECT 1 FROM "posts" AS "t1" WHERE "t1"."blog_id" = "j0"."id" AND "t1"."stars" > ?)
```

| Entity Framework | linqrs |
| --- | --- |
| `Where(p => p.Blog.Name == "Rust")` | `where_(\|p\| p.blog.name == "Rust")` |
| `OrderBy(p => p.Blog.Owner.Name)` | `order_by(\|p\| p.blog.owner.name)` |
| `Where(p => p.Author == null)` | `where_(\|p\| p.author == None)`, or `p.author.is_none()` |
| `Where(b => b.Posts.Any())` | `where_(\|b\| b.posts.any())` |
| `Where(b => b.Posts.Any(p => p.Stars > 3))` | `where_(\|b\| b.posts.where_(\|p\| p.stars > 3).any())` |
| `Select(b => new { b.Name, Count = b.Posts.Count() })` | `select(\|b\| (b.name, b.posts.count()))` |
| `Select(b => b.Posts.OrderByDescending(p => p.Stars).Select(p => p.Title).FirstOrDefault())` | `select(\|b\| b.posts.order_by_descending(\|p\| p.stars).select(\|p\| p.title).first_or_default())` |
| `GroupBy(p => p.Blog.Name)` | `group_by(\|p\| Some(p.blog.name))` |
| `ExecuteDelete()` after `Where(p => p.Blog.Owner.Name == "Ann")` | the same, `where_(\|p\| p.blog.owner.name == "Ann")` and `execute_delete()` |

- Every closure takes them, also those of `has_query_filter`, a join, a group, `execute_update`, an include and another subquery. Two uses of one path share its join.
- A navigation without `Option` is an `INNER JOIN`, and an `Option` is a `LEFT JOIN`. Where that has no row, its columns are missing: `p.author.name != "Ann"` also finds the posts without an author, as in Entity Framework.
- A column keeps its type, so read one of an `Option` as `Some(p.author.name)`, which is `None` without an author. `select(|p| p.author.name)` is a `String`, and fails with `QueryError` where there is no author.
- `b.posts` takes the operators of a [subquery](#subqueries), and ends like one with an operator that returns one value.
- A closure reaches the related entities, and does not load them: for that, [include](#loading-related-rows) them.
- `p.author == p.editor` compares the keys of the two, which must be one field. `set` changes columns of the entity itself only.
- A navigation whose foreign key is on the other side, such as `header: Option<Header>` of a `Blog`, joins every row that refers to the entity. Mark that foreign key `unique`, or the query may return the blog twice.
- The related entities have the [query filters](#query-filters) of their table, as in an include.

## Running queries

With `db-sqlite` or `db-sqlite-async`, a query runs on SQLite and returns Rust values. With `db-postgres`, it runs on [PostgreSQL](#postgresql), with `db-mysql` on [MySQL](#mysql), and with `db-sqlserver` on [SQL Server](#sql-server): the examples use SQLite, and only the connection differs. There are two ways to give it the database: bind it to a source once, like a `DbContext`, or pass a connection each time it runs.

### Tables bound to a database (`dbctx`)

With the `dbctx` feature, a query carries its source, like the provider of an `IQueryable`. `Table<E, S>` is the query over the whole table of `E` on source `S`, like `DbSet<E>`. Keep one per entity in a struct, as a `DbContext` keeps its `DbSet` properties:

```rust
use linqrs::query::{DbContext, Table};
use linqrs::query::sqlx::SqlitePool;

#[derive(DbContext)]
struct AppDb {
    user: Table<User, SqlitePool>,
    order: Table<Order, SqlitePool>,
}

let db = AppDb::new(SqlitePool::connect("sqlite:app.db").await?);

let found: Option<User> = db.user.find_async(1).await?;
let user: User = query!(db.user.where_(|m| m.id == 1)).first_async().await?;
let maybe: Option<User> = query!(db.user.where_(|m| m.id == 9)).first_or_default_async().await?;
let adults: Vec<User> = query!(db.user.where_(|m| m.age >= 18).order_by(|m| m.name)).to_list_async().await?;
let count: usize = db.user.count_async().await?;
let total: f64 = query!(db.order.sum_async(|o| o.total)).await?;
let pairs = query!(db.user.join(&db.order, |u| u.id, |o| o.user_id).select(|(u, o)| (u.name, o.total))).to_list_async().await?;
```

| C# | Rust |
| --- | --- |
| `_db.User.Where(m => m.Id == 1).FirstAsync()` | `query!(db.user.where_(\|m\| m.id == 1)).first_async().await?` |
| `new AppDbContext(options)` | `#[derive(DbContext)]`, then `AppDb::new(source)` |
| `_db.User.Find(1)`, `FindAsync(1)` | `db.user.find(1).execute()?`, `db.user.find_async(1).await?`, and a tuple for a key of several fields |
| `ToListAsync`, `FirstOrDefaultAsync`, `SingleAsync`, `CountAsync`, `AnyAsync`, `SumAsync`, ... | `to_list_async`, `first_or_default_async`, `single_async`, `count_async`, `any_async`, `sum_async`, ... |
| `ToList()` | `to_list()` |
| `First()`, `Count()`, `Sum()` | `first().execute()`, `count().execute()`, `sum(...).execute()` |

`#[derive(DbContext)]` adds `new(source)`, which binds every `Table` field to the source, and implements `DbContext`, whose `source()` returns it. A field of the source's type receives the source too, a field with `#[db_context(parameter)]` is a further parameter of `new`, and any other field starts from its default. `new` then calls the `on_model_creating` of a context that implements `OnModelCreating`, which declares the [query filters](#query-filters) of its tables. All tables of a context run on one source.

Operators take `&self` and return a new query, as LINQ operators do, so `db.user` stays usable after a query and can be queried through `&AppDb`. The futures borrow nothing, so `tokio::spawn(db.user.count_async())` works.

Every source implements `DataSource`. The async operators run on a `sqlx::SqlitePool`, a reference to one, or a `SharedConnection<SqliteConnection>`. The blocking operators run on `&rusqlite::Connection`, `Rc<Connection>`, `Arc<Connection>` or a `SharedConnection<rusqlite::Connection>`. The blocking forms of `First` and `Count` are `first().execute()` and `count().execute()`, because `first()` and `count()` already name the operators that build the query. `with_source(source)` binds a query built from `User::query()`. `join`, `union` and the other operators that take a second query accept it by value or by reference, on any source.

### One connection, transactions and `save_changes`

`SharedConnection` is one connection shared by every table, like the connection of a `DbContext`. Clones share the connection, its transaction and its pending changes. It wraps a `rusqlite::Connection` for the blocking operators, or a `sqlx::SqliteConnection` for the async ones, opened with `SharedConnection::open(path)` or `SharedConnection::connect(url)`, which create a missing database as Microsoft.Data.Sqlite does unless the URL sets `mode`, or taken from a pool with `SharedConnection::acquire(&pool)` for the length of a request.

```rust
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{DbContext, SharedConnection, Table};

#[derive(DbContext)]
struct AppDb {
    user: Table<User, SharedConnection<SqliteConnection>>,
    order: Table<Order, SharedConnection<SqliteConnection>>,
}

let db = AppDb::new(SharedConnection::acquire(&pool).await?);    // one connection for this request

db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });  // INSERT, the database chooses the id
eve.age += 1;
db.user.update(&eve);                                                     // UPDATE ... WHERE "id" = ?
db.order.remove(&old_order);                                              // DELETE ... WHERE "id" = ?
let rows = db.save_changes_async().await?;                                // all three, or none
```

| Entity Framework | linqrs |
| --- | --- |
| `db.Users.Add(user)`, `AddRange` | `db.user.add(&user)`, `add_range`, also for [related entities](#new-rows-that-refer-to-each-other) |
| The key of an added entity, set by `SaveChanges` | `let added = db.user.add(&user)`, then `added.key()` or `added.assign_key(&mut user)` after `save_changes` |
| Its temporary value, `db.Entry(user).Property(u => u.Id).CurrentValue` | `added.temporary_key()`, for [rows that refer to it](#new-rows-that-refer-to-each-other) |
| `db.Users.Update(user)`, `UpdateRange` | `db.user.update(&user)`, `update_range` |
| `db.Users.Remove(user)`, `RemoveRange` | `db.user.remove(&user)`, `remove_range` |
| `db.SaveChanges()`, `db.SaveChangesAsync()` | `db.save_changes()`, `db.save_changes_async()`, also on the `SharedConnection` |
| `ChangeTracker.HasChanges()`, `ChangeTracker.Clear()` | `db.source().has_changes()`, `db.source().discard_changes()` |
| `db.Database.BeginTransaction()`, `Commit()`, `Rollback()` | `db.begin_transaction()`, `commit()`, `rollback()` |
| `db.Database.BeginTransactionAsync()`, `CommitAsync()`, `RollbackAsync()` | `db.begin_transaction_async()`, `commit_async()`, `rollback_async()` |
| `transaction.CreateSavepoint("a")`, `RollbackToSavepoint("a")`, `ReleaseSavepoint("a")` | `transaction.create_savepoint("a")`, `rollback_to_savepoint("a")`, `release_savepoint("a")`, each with an `_async` form |
| `BeginTransaction(deferred: true)` of a `SqliteConnection` | `db.source().begin_deferred_transaction()`, `begin_deferred_transaction_async()` |
| `DbUpdateConcurrencyException` | `QueryError::RowNotFound` |

- `add`, `update` and `remove` only queue a `Change`. `save_changes` writes the queue inside one savepoint, so a failure rolls back every change of that call and leaves them all queued. Two saves on one connection never write the same change twice. `conn.pending_changes()` lists them, and `Change::to_sql` shows their SQL.
- The changes are written in the order of the calls, except where the [foreign keys and unique indexes](#indexes-and-foreign-keys) of the entities need another one.
- An update or delete that finds no row fails with `RowNotFound`, as Entity Framework fails with `DbUpdateConcurrencyException`.
- The key is the field marked `#[entity(key)]`, or else the field named `id`, or else the one named after the type, such as `user_id` for a `User`, as Entity Framework looks for `UserId`. A single integer key is generated by the database, unless it is a [foreign key](#indexes-and-foreign-keys): `add` leaves it out when it is `0`. The insert reads the generated key back with `RETURNING`, as Entity Framework does on SQLite, and the `Added` receives it once the save commits. `update` and `remove` do not compile for an entity without a key.
- `update` writes only the columns that changed of an entity the context tracks, and every column of one it does not, below. Queries do not see queued changes until `save_changes`. The entity passed to `add` is not changed: read the key the database generated from the `Added` that `add` returns. For many rows at once, use `execute_update` and `execute_delete` below.
- After a save fails, its changes stay queued. Changing one of the entities and passing it to `update` again replaces its change, so the save can be tried again; `detach` drops the changes of one entity, and what was added with it, so that the others can be saved. The context finds an entity by its key, and one whose key the database has yet to generate by its [temporary key](#new-rows-that-refer-to-each-other). `discard_changes` drops all changes.
- `begin_transaction` takes the write lock of the database, `BEGIN IMMEDIATE`, as Microsoft.Data.Sqlite does: of two transactions that read and then write, the second waits for the first instead of failing. `begin_deferred_transaction` takes that lock only when it first writes, for several queries that must read one state of the database. With write-ahead logging, which a new database gets as described below, it does not stop writers.
- A transaction from `begin_transaction` covers every table and every `save_changes` on the connection until `commit` or `rollback`. Dropping it, or a `commit` that fails, rolls it back, as disposing an uncommitted transaction does: at once for `rusqlite`, and on the next use of the connection for `sqlx`, since `Drop` cannot wait.
- A savepoint takes back a part of a transaction. After `rollback_to_savepoint`, the context knows the rows as it did when the savepoint was created, so `update` writes an entity again whose save was taken back. In Entity Framework, that entity counts as saved and stays unsaved. The savepoint stays, and those created after it are gone. Your entities keep their values, as after `rollback`, and an entity that was added since has no row any more: `add` it again, with the key `0`.
- An async operation that is cancelled, by a timeout or a closed request, leaves nothing open: the next use of the connection rolls back the transaction or savepoint it started. The changes of a cancelled save stay queued, unless it was committing and the next use of the connection finds that the database kept them, so a change is never lost or written twice. A connection taken from a pool goes back to the pool only when no transaction may be open on it, and is closed otherwise.
- Queries on a `SharedConnection` run one at a time. Use a pool when requests must read in parallel, and one `SharedConnection` for each request or unit of work, as with a scoped `DbContext`.

### Tracking and concurrency

A context tracks the entities it loads, as the change tracker of Entity Framework does: a `SharedConnection` keeps the values each entity had when a query returned it, by table and key. `update` compares the entity with them, writes only the columns that changed, and queues nothing when none did; `update` and `remove` find the row by the key and concurrency tokens it was loaded with. After `save_changes`, the tracked values are those it wrote, with the generated key or row version the database returned, so the same entity can be changed and saved again. `as_no_tracking()` leaves the entities of a query untracked, as `AsNoTracking()` does, for entities that are only read.

```rust
let mut user = db.user.find_async(7).await?.unwrap();    // tracked
user.age += 1;
db.user.update(&user);                                   // UPDATE "users" SET "age" = ? WHERE "id" = ?
db.save_changes_async().await?;

let report = query!(db.user.where_(|u| u.age >= 18)).as_no_tracking().to_list_async().await?;
```

Rust cannot see the fields of an entity that the caller owns, so `update` tells the context which entity changed, where Entity Framework detects it at `SaveChanges`. Every query of a context tracks its entities: `to_list`, `first`, `find`, the `_async` forms, streams, `for_each`, the entities of a join and those of an include. Projections hold no entity and track nothing. When a query returns a tracked entity again, the context keeps the values it knew first, so that its concurrency tokens are still checked, as Entity Framework keeps the tracked instance. If another writer changed columns meanwhile, `update` writes those too, since the context cannot tell which of the two copies it is given. A rollback takes back what the transaction wrote, so the next `update` writes it again; the entities it loaded stay tracked. `discard_changes` clears the tracked entities with the pending changes, like `ChangeTracker.Clear()`, and `tracked_count` counts them. The context holds the values of every entity it tracks, also of a stream, so read many rows with `as_no_tracking()`. Queries on a pool or an explicit connection track nothing, since there is no context.

Concurrency tokens keep an update or delete from overwriting a row that another context changed since it was loaded. Both make the statement fail with `QueryError::RowNotFound`, Entity Framework's `DbUpdateConcurrencyException`, and `save_changes` then writes nothing.

```rust
#[derive(Entity)]
struct Account {
    id: i64,
    balance: i64,
    #[entity(concurrency_token)]   // [ConcurrencyCheck]: WHERE ... AND "stamp" = <the value it was loaded with>
    stamp: String,
}

#[derive(Entity)]
struct Document {
    id: i64,
    title: String,
    #[entity(row_version)]         // [Timestamp]: SET "version" = "version" + 1 ... RETURNING "version"
    version: i64,
}
```

To resolve the conflict, `reload` the entity: it becomes what the database has, and its change that failed leaves the queue. The next save then keeps the values of the other context, unless you change the entity again.

```rust
document.title += " (final)";
db.document.update(&document);
if let Err(QueryError::RowNotFound { .. }) = db.save_changes_async().await {
    db.document.reload_async(&mut document).await?;    // what the other context wrote
    document.title += " (final)";
    db.document.update(&document);
    db.save_changes_async().await?;
}
```

`reload` returns `false` when the row is gone: the entity then stays as it is and is no longer tracked, unless it waits to be added. Reload an entity also after `execute_update` or SQL of your own changed its row, which the context does not see. `detach` stops tracking an entity and drops its changes, where `discard_changes` does that for all.

| Entity Framework | linqrs |
| --- | --- |
| Tracking queries, the default | the default on a `SharedConnection` |
| `AsNoTracking()` | `as_no_tracking()` |
| `DetectChanges()` at `SaveChanges` | `update(&entity)`, which compares with the tracked values, also [in the navigations](#saving-a-changed-graph) |
| `ChangeTracker.Clear()`, `ChangeTracker.Entries()` | `discard_changes()`, `tracked_count()` |
| `Entry(user).Reload()`, `ReloadAsync()` | `db.user.reload(&mut user)`, `reload_async` |
| `Entry(blog).Collection(b => b.Posts).Load()`, `Entry(post).Reference(p => p.Author).Load()` | [`db.blog.entry(&mut blog).collection(\|b\| b.posts).load()`](#loading-related-rows-later), and `reference` |
| `Entry(user).State = EntityState.Detached` | `db.user.detach(&user)` |
| `[ConcurrencyCheck]` | `#[entity(concurrency_token)]` |
| `[Timestamp]`, `IsRowVersion()` | `#[entity(row_version)]` on an integer field |
| The new row version, set on the entity by `SaveChanges` | tracked by the context; `updated.assign_row_version(&mut document)` also writes it into the entity |

An untracked entity, from `as_no_tracking` or built by hand, is updated as a whole and checks the token it has, as Entity Framework updates a detached entity passed to `Update`. A key cannot change: the context finds the tracked values by the key the entity has. A `NULL` token is compared with `IS NULL`.

### Loading related rows

A field of an entity can hold its related entities, like a navigation property of Entity Framework: `Vec<Post>` holds many, `Option<Author>` one or none, and `Author` the one that is always there. A foreign key relates the two entities, [declared](#indexes-and-foreign-keys) on either of them. A navigation is no column.

```rust
#[derive(Entity)]
#[entity(table = "authors")]
struct Author {
    id: i64,
    name: String,
    blogs: Vec<Blog>,
}

#[derive(Entity)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    name: String,
    #[entity(foreign_key = Author)]
    owner_id: i64,
    #[entity(auto_include)]
    owner: Author,                  // read by every query of blogs, like Navigation(b => b.Owner).AutoInclude()
    posts: Vec<Post>,               // read by include(|b| b.posts)
}

#[derive(Entity)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    stars: i32,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    #[entity(foreign_key = Author)]
    author_id: Option<i64>,
    blog: Option<Blog>,             // read by include(|p| p.blog)
    author: Option<Author>,
}

let blogs: Vec<Blog> = query!(db.blog
    .include(|b| b.posts.where_(|p| p.stars > 3).order_by_descending(|p| p.stars).take(5))
    .then_include(|p| p.author)
    .where_(|b| b.name.starts_with("Rust")))
.to_list_async().await?;

for blog in &blogs {
    println!("{} of {} has {} good posts", blog.name, blog.owner.name, blog.posts.len());
}
```

| Entity Framework | linqrs |
| --- | --- |
| `List<Post> Posts`, `Author? Author` | `posts: Vec<Post>`, `author: Option<Author>` |
| `Include(b => b.Posts)` | `include(\|b\| b.posts)` |
| `Include(b => b.Posts.Where(...).OrderBy(...).Take(5))` | `include(\|b\| b.posts.where_(...).order_by(...).take(5))`, five posts of each blog |
| `Include(b => b.Posts).ThenInclude(p => p.Author)` | `include(\|b\| b.posts).then_include(\|p\| p.author)` |
| `Include(p => p.Blog).Include(p => p.Author)` | `include(\|p\| p.blog).include(\|p\| p.author)` |
| `Navigation(b => b.Owner).AutoInclude()` | `owner: Author`, without `Option` |
| `[ForeignKey("AuthorId")]`, `[InverseProperty("Author")]` | `#[entity(navigation = author_id)]`, on both sides |
| `AsSplitQuery()` | how `include` runs: one query for the entities, and one for each navigation |

- `include` fills a `Vec` or an `Option`. Without it, the `Vec` is empty and the `Option` is `None`, as in Entity Framework, so an empty `Vec` does not tell whether there are posts.
- A navigation without `Option` is part of each entity, so every query that returns the entity joins it, also `find`, `first`, a stream, the sides of a join and the `include` of another entity. `count`, `select`, `execute_update` and `execute_delete` do not. Its foreign key belongs to the same entity and is no `Option`, or it does not compile. To go on from there, include it: `include(|b| b.owner).then_include(|a| a.blogs)` needs no query for the owner.
- As that is easy to miss, `#[derive(Entity)]` gives a warning for such a field: "`Blog.owner` is no `Option`, so every query that returns a `Blog` also joins and reads its `Author`". `#[entity(auto_include)]` on the field says that this is what you want, and the warning is gone. `Option<Author>` makes it wait for `include`.
- The type of the field tells that it is a navigation: a `Vec` of anything but numbers, `bool`, `char` and `String`, an `Option<Box<T>>`, or an entity to which the struct declares a foreign key. Say `#[entity(navigation)]` where that is not enough, for one entity whose foreign key is on the other side, such as `header: Option<Header>` of a `Blog`. When two foreign keys relate the entities, `#[entity(navigation = author_id)]` names a field of the right one.
- Two entities that hold each other need a `Box` on one side, as any Rust types: `Option<Box<Blog>>`.
- The operators after `include` are about the entities: `where_`, `order_by`, `skip`, `take`, `first`, `single`, `count` and `any`. Those in its closure are about the related rows of each entity: `where_`, `order_by`, `then_by`, `skip` and `take`.
- To include two navigations of the posts, include the posts twice: `include(|b| b.posts).then_include(|p| p.author).include(|b| b.posts).then_include(|p| p.tags)`. They are loaded once. With two different conditions, the second `include` panics, as it fails in Entity Framework.
- An include returns a list or one entity, and has no stream. The keys are looked up 500 at a time. As with `AsSplitQuery()`, the queries see the database at different moments unless they run in a transaction. The async form on an explicit executor takes a pool or a `SharedConnection`, which it uses more than once.
- Related entities are copies: two posts of one blog each hold a `Blog` of their own, and a query does not connect entities that another one loaded, where Entity Framework fixes up the navigations of those it tracks. All of them are tracked, so `update` works on each.
- `add` and `update` save the entities in the navigations too: see [new rows that refer to each other](#new-rows-that-refer-to-each-other) and [saving a changed graph](#saving-a-changed-graph). `remove` deletes the row of the entity alone.
- The closures of the other operators use these fields too, as in `where_(|p| p.blog.name == "Rust")`: see [navigations in closures](#navigations-in-closures). They need no `include`.
- Rows that no declared foreign key relates come with a `join` or `left_join`.

### Many-to-many relations

Two entities can relate over a table that has no entity, like `HasMany(p => p.Tags).WithMany(t => t.Posts)`. Mark the list on one side or on both:

```rust
#[derive(Entity)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    #[entity(many_to_many)]
    tags: Vec<Tag>,
}

#[derive(Entity)]
#[entity(table = "tags")]
struct Tag {
    id: i64,
    name: String,
    #[entity(many_to_many)]
    posts: Vec<Post>,
}

let mut post = query!(db.post.include(|p| p.tags).where_(|p| p.id == 1)).first_async().await?;
post.tags.retain(|tag| tag.name != "old");                            // DELETE FROM "post_tag" ...
post.tags.push(rust);                                                 // INSERT INTO "post_tag" ..., for a tag that a query returned
post.tags.push(Tag { id: 0, name: "new".into(), posts: Vec::new() }); // INSERT INTO "tags" ..., and the row between
db.post.update(&post);
db.save_changes_async().await?;

let tagged = query!(db.post.where_(|p| p.tags.where_(|t| t.name == "rust").any())).to_list_async().await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `HasMany(p => p.Tags).WithMany(t => t.Posts)` | `#[entity(many_to_many)]` on `tags: Vec<Tag>`, and on `posts: Vec<Post>` if there is one |
| The table `PostTag` with `PostsId` and `TagsId` | `post_tag` with `post_id` and `tag_id`, named after the two types |
| `UsingEntity("PostTag", ...)` with names | `#[entity(many_to_many(table = "PostTag", key = "PostsId", related = "TagsId"))]`: `key` refers to this entity |
| `UsingEntity<PostTag>()` with more columns | an entity `PostTag` with two foreign keys, `Vec<PostTag>` on both sides, and `then_include` |

- `include`, `then_include`, `collection(...).load()`, the closures, `add` and `update` treat the list like any other. Taking a tag out deletes the row between and not the tag, and only from a list that a query has loaded or that was added with the post, as [everywhere](#saving-a-changed-graph).
- `ensure_created` and migrations create the table, as Entity Framework does: its key is made of both columns, each is a foreign key with `Cascade`, and the second one has an index.
- A tag that a query returned elsewhere only gives its key. One that came with the list is updated with it.
- Load the list before you add a tag that the post may have already. Without it, the context does not know the row between and writes it once more, which the database refuses, as with Entity Framework.
- Give both sides the same names. Two relations between the same entities need two tables, and one of an entity to itself, such as followers, needs both column names.
- Both keys are one field. For a longer one, or for more columns between, declare the entity.
- To delete a row between that is gone already is no conflict, since the database deletes it with either of the two.

### Loading related rows later

When only some of your code needs the related rows, load them into the entity that you have, like `Entry(blog).Collection(b => b.Posts).Load()` in Entity Framework. `collection` chooses a `Vec` of the entity, and `reference` one related entity:

```rust
let mut blog = db.blog.find_async(1).await?.unwrap();
let good = query!(db.blog.entry(&mut blog).collection(|b| b.posts).query().where_(|p| p.stars > 3)).count_async().await?;

if good > 0 {
    db.blog.entry(&mut blog).collection(|b| b.posts).load_async().await?;              // blog.posts
    db.post.entries(&mut blog.posts).reference(|p| p.author).load_async().await?;      // the author of each post, with one query
}
```

| Entity Framework | linqrs |
| --- | --- |
| `db.Blogs.Entry(blog).Collection(b => b.Posts).Load()`, `LoadAsync()` | `db.blog.entry(&mut blog).collection(\|b\| b.posts).load()?`, `load_async().await?` |
| `db.Posts.Entry(post).Reference(p => p.Author).Load()` | `db.post.entry(&mut post).reference(\|p\| p.author).load()?` |
| `Collection(b => b.Posts).Query().Where(p => p.Stars > 3).Load()` | `collection(\|b\| b.posts.where_(\|p\| p.stars > 3)).load()?`, in `query!` |
| `Collection(b => b.Posts).Query().Count()` | `collection(\|b\| b.posts).query().count().execute()?` |
| `Collection(b => b.Posts).Query().Include(p => p.Author).Load()` | `load` for the posts, then `db.post.entries(&mut blog.posts).reference(\|p\| p.author).load()?` |
| `Collection(b => b.Posts).IsLoaded` | `collection(\|b\| b.posts).is_loaded()` |
| `Load()` for each of several blogs, with a query for each | `db.blog.entries(&mut blogs).collection(\|b\| b.posts).load()?`, one query for all, with 500 keys at a time |

- What is in the list stays there, with your changes, and the others follow it. A post that you have taken out of a list that was loaded does not come back.
- `load` runs no query for what is there already: a list that a query has loaded, or an author whose key is that in `author_id`. As in Entity Framework, a list of a filtered `include` counts as loaded, while a `load` with `where_`, `order_by`, `skip` or `take` in its closure always runs. To read a list once more, assign `Vec::new()` first.
- After you have changed `post.author_id`, `load` puts the author with that key in the place of the other one, or `None` when there is none. A field without `Option` follows its foreign key too, and `load` fails with `QueryError::NoElements` when it finds nothing for it. An author that you have put there yourself stays.
- From then on, the context knows the posts like those of an `include`: `update(&blog)` [saves what you change](#saving-a-changed-graph) in them, and deletes those that you take out of the list. An author that you load into a new post only gives its key, like one from elsewhere, until `add` or `update` was given the post.
- `load` needs `&mut blog`, so a function that only borrows the blog loads the posts into a clone. The blog itself stays without them, and `update(&blog)` only adds what is in its list. When this is another list than the loaded one, the context cannot see which of the two blogs it is given. So `blog.posts = vec![..]` deletes no posts after a `load`, as it does after an `include`: pass the old ones to `db.post.remove_range(&blog.posts)` first, or change the list that was loaded.
- An entity that the context does not track, such as one of an `as_no_tracking` query, gets entities that are not tracked either, as in Entity Framework. Nobody knows then what is loaded, so that a list is read each time, but nothing comes into it twice.
- As in Entity Framework, a post that waits to be deleted, or to move to another blog, does not come into the list. Otherwise, `load` finds what is saved, like any query, so a new post is not there before `save_changes`. The [query filters](#query-filters) of the related table apply, unless you start from `db.blog.ignore_query_filters()`.
- Without a context, `Blog::query().entry(&mut blog).collection(|b| b.posts)` runs with `load_on(&connection)` or `load_on_async(&pool)`.

### Streaming rows

`to_list` reads every row before it returns. To handle rows one at a time without holding them all, stream them, like `AsAsyncEnumerable()` and `AsEnumerable()`:

```rust
use futures::StreamExt;

let mut users = std::pin::pin!(query!(db.user.order_by(|u| u.id)).as_stream());   // await foreach
while let Some(user) = users.next().await {
    println!("{}", user?.name);
}

query!(users.order_by(|u| u.id)).for_each(|user| println!("{}", user.name))?;      // foreach, blocking
```

| Entity Framework | Async | Blocking |
| --- | --- | --- |
| `await foreach (var u in query.AsAsyncEnumerable())` | `as_stream()`, or `as_stream_on(&pool)` and `as_stream_on(&mut connection)` | |
| `foreach (var u in query.AsEnumerable())` | | `for_each(\|user\| ...)`, or `for_each_on(&connection, ...)` |

The stream returns a `Stream` of `Result<R, QueryError>` from `futures-core`, re-exported as `linqrs::query::Stream`; consume it with `StreamExt` of the `futures` crate. A bound stream owns a copy of its source, so it can be spawned. A stream or a `for_each` holds its connection until it ends: on a `SharedConnection`, other queries on the connection wait, so do not run one while reading. A row that does not read ends the stream with its error.

### Bulk updates and deletes

`execute_update` and `execute_delete` change every row a query selects in one statement, without loading the rows, like `ExecuteUpdate` and `ExecuteDelete` of Entity Framework 7. They run at once, not at `save_changes`, and return the number of rows they changed. In the closure of `execute_update`, `column.set(value)` is `SetProperty`, and the value may use the row's columns. Return one `set`, a tuple of up to eight, or any number of them in an array or `vec![...]`.

```rust
let deleted = query!(db.user.where_(|u| u.age < 18)).execute_delete_async().await?;
let changed = query!(db.user.where_(|u| u.age >= 18).execute_update_async(|u| (u.age.set(u.age + 1), u.email.set(None)))).await?;
// UPDATE "users" SET "age" = "age" + ?, "email" = ? WHERE "age" >= ?

let sql = query!(User::query().order_by(|u| u.age).take(2)).to_delete_sql(&Sqlite);
// DELETE FROM "users" WHERE "id" IN (SELECT "id" FROM "users" ORDER BY "age" LIMIT 2)
```

Like `ExecuteUpdate` of Entity Framework 10, the closure may also take a setter builder as its second parameter, `|u, s| { ... }`. Only the value of each `s.set(column, value)` is translated to SQL; the rest of the body is ordinary Rust that runs when the query is built, so `if`, `match` and loops choose the assignments. `s.set(...)` needs no semicolon at the end of a block. A builder that sets nothing makes `execute_update` return `QueryError::NothingToUpdate` without running anything, as a PATCH request with no fields can:

```rust
let changed = query!(db.user.where_(|u| u.id == 1).execute_update_async(|u, s| {
    s.set(u.name, u.name.trim());
    if reset_email {
        s.set(u.email, None);
    }
    if let Some(years) = bump {
        s.set(u.age, u.age + years);
    }
})).await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `ExecuteDelete()`, `ExecuteDeleteAsync()` | `execute_delete()`, `execute_delete_async()`, or `execute_delete_on(&connection)` |
| `ExecuteUpdate(s => s.SetProperty(u => u.Age, u => u.Age + 1))` | `execute_update(\|u\| u.age.set(u.age + 1))`, `_async`, `_on` |
| `ExecuteUpdate(s => { if (c) s.SetProperty(...); })` (EF 10) | `execute_update(\|u, s\| { if c { s.set(u.age, ...); } })` |
| `ToQueryString()` | `to_delete_sql(&dialect)`, `to_update_sql(&dialect, setters)` |

A query that only filters uses its `WHERE` clause. A query with `skip`, `take`, `distinct` or `from_sql` finds its rows by key, `WHERE "id" IN (SELECT "id" ...)`, and panics for an entity without a key.

A value can come from another table, with a [subquery](#subqueries). On SQLite, a subquery that reads the table of the update itself would see the rows that the statement has already changed, so the new values are all read first, with `UPDATE ... SET ... FROM (SELECT ...)`, which SQLite has from version 3.33.

### Query filters

A query filter is a condition that every query of a table applies, like `HasQueryFilter` of Entity Framework: to leave out the rows that are marked as deleted, or to show only those of one tenant. A context declares its filters in `OnModelCreating`, which `new` calls:

```rust
use linqrs::query::{DbContext, OnModelCreating, Table};

#[derive(DbContext)]
struct AppDb {
    blog: Table<Blog, SqlitePool>,
    post: Table<Post, SqlitePool>,
}

impl OnModelCreating for AppDb {
    fn on_model_creating(&mut self) {
        query!(self.blog.has_query_filter("SoftDeletion", |b| !b.is_deleted));
        query!(self.post.has_query_filter("SoftDeletion", |p| !p.is_deleted).has_query_filter("Published", |p| p.published_at != None));
    }
}

let db = AppDb::new(pool);
let recent = query!(db.blog.where_(|b| b.id > 100)).to_list_async().await?;    // WHERE NOT "is_deleted" AND "id" > ?
let all = db.blog.ignore_query_filters().to_list_async().await?;               // no WHERE
let drafts = db.post.ignore_query_filters_named(["Published"]).to_list_async().await?;    // WHERE NOT "is_deleted"
```

A filter can use what the context knows, such as the tenant that a request belongs to. With `#[db_context(parameter)]`, `new` takes the tenant after the source, so there is no context without one:

```rust
#[derive(DbContext)]
struct TenantDb {
    order: Table<Order, SqlitePool>,
    #[db_context(parameter)]
    tenant: i64,
}

impl OnModelCreating for TenantDb {
    fn on_model_creating(&mut self) {
        query!(self.order.has_query_filter("Tenant", |o| o.tenant_id == self.tenant));
    }
}

let db = TenantDb::new(pool, 7);
let orders = query!(db.order.where_(|o| o.total > 5.0)).to_list_async().await?;    // WHERE "tenant_id" = ? AND "total" > ?
```

| Entity Framework | linqrs |
| --- | --- |
| `OnModelCreating(ModelBuilder modelBuilder)` | `impl OnModelCreating for AppDb`, which `new` calls |
| `class TenantDb(DbContextOptions options, long tenant) : DbContext(options)` | `#[db_context(parameter)] tenant: i64`, then `TenantDb::new(source, tenant)` |
| `HasQueryFilter("SoftDeletion", b => !b.IsDeleted)` (EF 10) | `has_query_filter("SoftDeletion", \|b\| !b.is_deleted)` |
| `HasQueryFilter(b => !b.IsDeleted)` | the same: a filter always has a name |
| `IgnoreQueryFilters()` | `ignore_query_filters()` |
| `IgnoreQueryFilters(["SoftDeletion"])` (EF 10) | `ignore_query_filters_named(["SoftDeletion"])` |

- Every query that starts from the table has its filters: `count`, `find`, `group_by`, both sides of a join, a union, a subquery, the rows of an include, `from_sql`, `execute_update` and `execute_delete`. As in Entity Framework, `reload`, `save_changes`, `sql_query` and `execute_sql` have none.
- `find` reads the database each time, so it never returns a row that the filters hide. `Find` returns one that the context tracks.
- A filter belongs to the field of the context, not to the entity: a second table of the same entity has its own, and `User::query()` has none.
- `ignore_query_filters` is about the tables that a query reads so far, on both sides of a join and in a subquery, and one that is joined later keeps its filters. So one table alone can go without them, as in `db.blog.join(db.post.ignore_query_filters(), ...)`. In Entity Framework, it is always about the whole query. What an include adds has none either, also when it comes later.
- The rows of an include and of a [navigation](#navigations-in-closures) have the filters that `on_model_creating` of the context gave their table. A filter that a table gets elsewhere, or in a context without `#[derive(DbContext)]`, is only for the queries that start from that table.
- An `Option` is `None` when its row is filtered out, and the entity itself stays. With a navigation that is no `Option`, the entity is left out too, as in Entity Framework with a required one. As there, give both tables such a filter, or make the navigation an `Option`.
- A filter keeps the values it was given with. After one changed, such as `db.tenant`, call `db.on_model_creating()`: a filter takes the place of the one with its name. `db.blog = db.blog.ignore_query_filters_named(["SoftDeletion"])` takes one away.
- Filters are about what is read. `add` and `update` write the tenant that the entity has.
- `remove` deletes the row, as `Remove` does. To mark it as deleted instead, set the field and `update` the entity, or use `execute_update(|b| b.is_deleted.set(true))`.
- A filter reaches another table with a [navigation](#navigations-in-closures), as `HasQueryFilter` does: `self.post.has_query_filter("Blog", |p| p.blog.is_some())` hides the posts of a hidden blog. The filters of both tables apply, so a filter that leads back to its own table would never end: `new` of the context panics, where Entity Framework translates without end.
- A [subquery](#subqueries) is the other way: `self.post.has_query_filter("Blog", |p| self.blog.where_(|b| b.id == p.blog_id).any())`. It has the filters that `self.blog` has by then, so declare those first, and its own navigations have none. A subquery on the same table starts from `Post::query()`, since `self.post` is being changed.

### SQL by hand

For what a query closure cannot express, such as a window function, a recursive query or a function of the database, write the SQL with `sql!`, like `FromSql`, `SqlQuery<T>` and `ExecuteSql` of Entity Framework. A value in braces becomes a parameter, never text of the SQL: `{name}` and `{user.id}` are Rust expressions, and `{}` takes the next value after the text.

```rust
use linqrs::{query, sql};

// The entities of a table, tracked, with every operator of the table.
let term = "%eve%";
let users = db.user.from_sql(sql!("SELECT * FROM users WHERE name LIKE {term} OR age > {}", 65));
let reachable = query!(users.where_(|u| u.email != None).order_by(|u| u.name)).to_list_async().await?;
// SELECT "j0"."id", "j0"."name", "j0"."age", "j0"."email"
// FROM (SELECT * FROM users WHERE name LIKE ? OR age > ?) AS "j0"
// WHERE "j0"."email" IS NOT NULL ORDER BY "j0"."name"

// Other rows: a value, a tuple of values, or a struct with #[derive(Entity)].
let newest: i64 = db.sql_query(sql!("SELECT max(id) FROM users")).single_async().await?;
let ranks = db.sql_query::<(String, i64)>(sql!("SELECT name, rank() OVER (ORDER BY age DESC) FROM users"));
let oldest = query!(ranks.where_(|(_, rank)| rank <= 3).order_by(|(_, rank)| rank)).to_list_async().await?;

// Statements whose rows nobody reads. It returns the number of rows they changed.
let raised = db.execute_sql_async(sql!("UPDATE orders SET total = total * {factor} WHERE total < {limit}")).await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `db.Users.FromSql($"... {name}")` | `db.user.from_sql(sql!("... {name}"))` |
| `db.Database.SqlQuery<int>($"... {id}")` | `db.sql_query::<i32>(sql!("... {id}"))`, also on a `SharedConnection` |
| `db.Database.ExecuteSql($"... {id}")`, `ExecuteSqlAsync` | `db.execute_sql(sql!("... {id}"))`, `execute_sql_async`, also on a `SharedConnection` |
| `FromSqlRaw("... {0}", name)` | `from_sql(sql!("... {}", name))` |
| `FromSqlRaw(text)`, `SqlQueryRaw<T>(text)`, `ExecuteSqlRaw(text)` | `RawSql::trusted(text)` in the place of `sql!(...)` |

- `from_sql` comes right after the table. Its SQL returns every column of the entity by its name, in any order, as `FromSql` needs. `include`, `execute_update` and `execute_delete` apply to its rows too.
- `sql_query` reads values and tuples by the position of their columns, which need no names. Entity Framework needs the name `Value` when an operator or `First()` follows `SqlQuery<int>`. A struct is read by the names of its columns, and needs no table. A query closure receives the value itself, as in `|age| age >= 18`, a tuple, or the columns of the struct. The query can be either side of a join: `db.user.join(&totals, |u| u.id, |(user, _)| user)`. Its rows are not tracked, nor are entities that are joined with a struct.
- When operators follow, the SQL becomes a subquery, as it always does for entities and structs, so it must be a `SELECT`. Values and tuples without operators, also with `first` or `single`, are read from the SQL as it is: `db.sql_query::<(i64, i32)>(sql!("UPDATE users SET age = age + 1 RETURNING id, age")).to_list()`.
- An `ORDER BY` in the SQL chooses the rows of its own `LIMIT`. For the order of the result, use `order_by`: SQLite keeps the order of a subquery, but no database has to.
- `execute_sql` runs at once, not at `save_changes`, and in the transaction that is open. It takes several statements, separated by `;`, each of which is done on its own: begin a transaction for all or none. The entities that the context loaded before keep their values: `reload` those that the SQL changed.
- A value in quotes, as in `'%{term}%'`, a `{}` without a value and a placeholder such as `?` or `$1` do not compile. A brace in the SQL is written twice, `{{`.
- A list is no parameter: use `ids.contains(&u.id)` in a `where_` after `from_sql`.
- For what cannot be a parameter, such as the name of a column or `DESC`, put SQL into the SQL: `RawSql::trusted(text)`, or another `sql!` with its own parameters, in braces becomes a part of the text. The database runs trusted text as it is, so what a user typed must not be in it.
- Without a context: `sql!(...).execute_on(&connection)`, `sql!(...).query::<i32>().to_list_on(&connection)`, `User::query().from_sql(sql!(...)).to_list_on(&connection)`, and their `_async` forms.

### Logging and interceptors

A `SharedConnection` tells what it runs, like `LogTo` and the interceptors of Entity Framework:

```rust
db.source().log_to(|line| println!("{line}"));       // Executed (0 ms) [?] SELECT "id", "name" FROM "users" WHERE "id" = ?

/// Fills `changed_at`, and keeps the rows of deleted posts.
struct Audit;

impl Interceptor for Audit {
    fn saving_changes(&self, changes: &mut [Change]) -> Result<(), QueryError> {
        for change in changes.iter_mut().filter(|change| change.table() == "posts") {
            if change.state() == EntityState::Deleted {
                change.update_instead("is_deleted", true);
            } else {
                change.set("changed_at", OffsetDateTime::now_utc());
            }
        }
        Ok(())
    }
}

db.source().add_interceptor(Audit);
```

| Entity Framework | linqrs |
| --- | --- |
| `LogTo(Console.WriteLine)` | `db.source().log_to(\|line\| println!("{line}"))` |
| `EnableSensitiveDataLogging()` | `log_to_with_values` instead, which writes the parameters too |
| `TagWith("Report")`, `TagWithCallSite()` | `db.user.tag_with("Report")`, `tag_with_call_site()`: `-- Report` comes before the SQL |
| `AddInterceptors(new Audit())` | `db.source().add_interceptor(Audit)`, on each connection |
| `DbCommandInterceptor.ReaderExecuting`, `CommandText = ...` | `executing(&self, command: &mut SqlQuery)`. An error keeps the statement from running |
| `ReaderExecuted`, `CommandFailed` | `executed(&self, command, elapsed, error)` |
| `SaveChangesInterceptor.SavingChanges` | `saving_changes(&self, changes: &mut [Change])` |
| `SavedChanges`, `SaveChangesFailed` | `saved_changes(&self, rows)`, `save_changes_failed(&self, error)` |
| `entry.State`, `entry.Property("ChangedAt").CurrentValue = now` | `change.state()`, `change.set("changed_at", now)` |

- An interceptor changes what is written and not your entities, which the context cannot reach: read the entity again to have `changed_at`. What the entity still has there is no change when you pass it to `update`.
- The names are those of columns, and `set` returns `false` for one that the change cannot write.
- `update_instead` makes a delete an update. A [query filter](#query-filters) then leaves the row out.
- A tag is a comment, whatever is in its text. A query has those of its subqueries and of both sides of a join or a union too, each once, the queries of an `include` have those of the entities, and so have `execute_update` and `execute_delete`. `SeaQuery` leaves tags out.
- It does not see what begins and ends transactions and savepoints, creates tables or runs migrations, and it must not use the connection itself. A pool has none: use a `SharedConnection`.

### Locks, retries and compiled queries

SQLite has one writer at a time. A statement on a connection from `open` or `connect` waits up to 30 seconds for another one, as in Entity Framework, and then fails with "database is locked":

```rust
db.source().set_command_timeout_async(Duration::from_secs(5)).await?;

let strategy = ExecutionStrategy::retry_on_failure();                              // 6 retries, 30 seconds between two at most
strategy.execute_async(async || {
    let transaction = db.begin_transaction_async().await?;
    db.save_changes_async().await?;
    transaction.commit_async().await
}).await?;
```

A query that runs very often can be translated once:

```rust
static OLDER_THAN: LazyLock<CompiledQuery<(i32,), User>> =
    LazyLock::new(|| CompiledQuery::new(|(age,): (Param<i32>,)| query!(User::query().where_(|u| u.age > age))));

let users = OLDER_THAN.to_list_async(&db, (18,)).await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `CommandTimeout(5)`, `db.Database.SetCommandTimeout(5)` | `db.source().set_command_timeout(Duration::from_secs(5))`, `set_command_timeout_async` |
| `EnableRetryOnFailure(6, TimeSpan.FromSeconds(30))`, `CreateExecutionStrategy().Execute(...)` | `ExecutionStrategy::retry_on_failure()` with `max_retry_count` and `max_retry_delay`, `execute(...)`, `execute_async(...)` |
| `EF.CompileQuery((Db db, int age) => ...)`, `EF.CompileAsyncQuery` | `CompiledQuery::new(\|(age,): (Param<i32>,)\| ...)`, `to_list`, `first_or_default` and their `_async` forms |

- A strategy tries again after an error for which `QueryError::is_transient()` holds: the database or a table was locked. Entity Framework has no such strategy for SQLite. What it repeats has to be one transaction or one `save_changes`, or half of it may be done twice.
- The timeout is about waiting for a lock, not about how long a statement runs. For that, drop the future.
- A compiled query saves a few microseconds for each run. Rust reads the closures when it compiles the program, and the drivers keep their prepared statements, so that few programs need it. It has no query filters of a context, and a `Param` is no `Option`, since a comparison with `NULL` is another one in SQL.

### Batches of queries

`batch` and `batch_async` on a `SharedConnection` run several queries together and return their results as a tuple. The queries run under one lock and in one savepoint, so they all see the same state of the database and no other query on the connection runs between them. Pass a tuple of up to eight queries, `Queryable`s for their rows and `Scalar`s for one value, by value or by reference, or a `Vec` of one kind.

```rust
let (user, order_count, orders) = conn.batch_async((
    query!(db.user.where_(|u| u.id == 1)).first(),
    db.order.count(),
    query!(db.order.where_(|o| o.user_id == 1)),
)).await?;
```

SQLite runs in the process, so a batch saves no network round trips: it runs the queries one after another. What it adds is consistency: in Entity Framework the same needs a transaction around the queries.

### Creating tables and migrations

A context creates its tables from its entities, like `Database.EnsureCreated()`, and applies SQL migrations once each, like `Database.Migrate()`:

```rust
db.ensure_created()?;                          // CREATE TABLE IF NOT EXISTS, for tests and prototypes

const MIGRATIONS: &[Migration] = &[
    Migration::new("20240301_create_users", "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
    Migration::new("20240302_add_email", "ALTER TABLE users ADD COLUMN email TEXT"),
];
let ran = db.migrate_async(MIGRATIONS).await?;  // the ids it applied now
```

| Entity Framework | linqrs |
| --- | --- |
| `Database.EnsureCreated()`, `EnsureCreatedAsync()` | `db.ensure_created()`, `db.ensure_created_async()` |
| `Database.EnsureDeleted()`, `EnsureDeletedAsync()` | `db.ensure_deleted()`, `db.ensure_deleted_async()` |
| `Database.Migrate()`, `MigrateAsync()` | `db.migrate(MIGRATIONS)`, `db.migrate_async(MIGRATIONS)`, also on the `SharedConnection` |
| `GetAppliedMigrations()` | `db.applied_migrations()`, `db.applied_migrations_async()` |
| `__EFMigrationsHistory` | `__linqrs_migrations` |
| Write-ahead logging in a database it creates | the same in a database without tables, by `ensure_created` and `migrate` |

- `ensure_created` creates each table of the context that does not exist, with its [indexes and foreign keys](#indexes-and-foreign-keys), as Entity Framework creates it on SQLite: a single generated integer key is `INTEGER NOT NULL CONSTRAINT "PK_users" PRIMARY KEY AUTOINCREMENT`, another key a `PRIMARY KEY` constraint, and a field that is not an `Option` is `NOT NULL`. Integers, `bool` and sets of [flags](#flags) are `INTEGER`, floats `REAL`, text, dates, times, GUIDs and decimals `TEXT`, `Vec<u8>` `BLOB`, and an [enum](#enums) `INTEGER` or `TEXT`; `#[entity(sql_type = "...")]` sets another type for a field, and `SQL_TYPE` in `FromValue` the type of your own types. It creates all that are missing or none, returns whether it created one, and runs on any source.
- `ensure_deleted` empties the database. Entity Framework deletes the file, but here the connection keeps it open, so `ensure_deleted` drops every table and view in one transaction, also those the context does not have, whatever foreign keys connect them. The history of the migrations goes too, so `migrate` starts again from the first one. It returns whether there was anything to drop, and runs on any source too. To drop only the tables of the context, run `drop_sql()` of each of `AppDb::tables()`, from the last one to the first.
- `ensure_created` and `migrate` turn on write-ahead logging in a database that has no tables yet, as Entity Framework does in one that it creates: a writer and the readers then do not wait for each other. The database keeps it, and has a `-wal` and a `-shm` file beside it while it is open. The newest changes can be in the `-wal` file only, so copy a database in use with `VACUUM INTO`, not the file alone. A database with tables keeps the journal it has, and so does one that is created in a transaction that is open; `PRAGMA journal_mode = WAL` or `DELETE` changes it.
- Write-ahead logging does not work on a network drive. To create a database without it, choose a journal for the connection first: `PRAGMA journal_mode = TRUNCATE`, or `journal_mode(SqliteJournalMode::Truncate)` in the options of `sqlx`. `Delete` is SQLite's default and looks like no choice. In the options of `sqlx` it changes the journal back on each new connection, which then fails with "database is locked" while another one is open.
- A migration is SQL that runs once, one or more statements. `migrate` applies the migrations not in `__linqrs_migrations` in their order, each in its own transaction with its record: one that fails is rolled back and stops the rest with `QueryError::Migration`, and the ones before it stay applied. They are [generated from the entities](#generating-migrations) or written by hand. `migrate` runs on a `SharedConnection`.
- The history is always named `__linqrs_migrations`: nothing renames it, as `MigrationsHistoryTable()` does in Entity Framework, and an entity that takes the name does not compile. `applied_migrations` reads it.
- `migrate` and `cargo linqrs database update` can run as often as you like: they go by the ids in the history, as Entity Framework does, and also apply one with an earlier id that came later from another branch.
- The history also has a checksum of the SQL of each migration, which Entity Framework has not. When the file of an applied migration was changed, `migrate` does nothing and returns `QueryError::MigrationsChanged`, since the database would not get the change: take it back and write a new migration. When the database is right as it is, `cargo linqrs database update --accept-changes` or `db.accept_changed_migrations(MIGRATIONS)` records that. How lines end does not count, and neither does the script that takes a migration back. A history from before gets the column on the next `migrate`, with the files as they are then. On MySQL, a migration that fails keeps the tables it has changed until then, and [has to be repaired](#mysql) before it runs again.
- Several processes can migrate one database at once, as when several instances of an application start: each migration runs in one of them. In a transaction that is open, `migrate` is part of it, and a rollback takes the migrations back. A script has no `BEGIN` or `COMMIT` of its own.
- SQLite changes a column by rebuilding its table: create the new one, copy the rows, drop the old one, rename. Start such a script with `PRAGMA foreign_keys = OFF;`, or the drop deletes the rows that refer to the table with `ON DELETE CASCADE`. `migrate` turns foreign keys off around the transaction, as Entity Framework does for a rebuild, and rolls back a script that leaves a row without the one it refers to. Such a script cannot run in a transaction that is open.

### Seeding

A function that puts the first rows into the database runs at the end of `ensure_created` and `migrate`, and so of `cargo linqrs database update`, like the one of `UseSeeding` in Entity Framework:

```rust
#[derive(DbContext)]
#[db_context(use_async_seeding(seed))]          // or `use_seeding(...)` for the blocking methods
struct AppDb {
    role: Table<Role, SharedConnection<PgConnection>>,
}

async fn seed(db: &AppDb) -> Result<(), QueryError> {
    if db.role.count_async().await? == 0 {
        db.role.add(&Role { id: 0, name: "admin".into() });
        db.save_changes_async().await?;
    }
    Ok(())
}
```

It runs each time, also when nothing was created or migrated, so it asks first what is there. Several programs that start at once may run it at once, so let a unique index refuse a second row. `migrate_to` does not call it, and neither does `migrate` of a connection, which knows no context.

### Generating migrations

`cargo linqrs migrations add` writes a migration for what has changed in the entities, like `dotnet ef migrations add`. It needs three things in the application, once:

```rust
// build.rs, so that cargo sees a new migration
fn main() {
    println!("cargo::rerun-if-changed=migrations");
}
```

```rust
// src/main.rs, with a folder `migrations` beside Cargo.toml
const MIGRATIONS: &[Migration] = linqrs::migrations!("migrations");    // the .sql files of the folder, compiled in

#[tokio::main]
async fn main() -> Result<(), QueryError> {
    let open = async || Ok::<_, QueryError>(AppDb::new(SharedConnection::connect("sqlite:app.db").await?));
    AppDb::cargo_linqrs_async("migrations", open).await;               // answers `cargo linqrs`, and does nothing otherwise
    let db = open().await?;
    db.migrate_async(MIGRATIONS).await?;
    Ok(())
}
```

A blocking context calls `AppDb::cargo_linqrs("migrations", open)`. Install the command from this repository with `cargo install --path cli`.

| `dotnet ef` | `cargo linqrs` |
| --- | --- |
| `migrations add AddStars` | `migrations add add_stars`, or `AppDb::add_migration("migrations", "add_stars")` |
| `migrations remove`, `--force` | the same: it deletes the last migration, unless it was applied to the database |
| `migrations list` | the same, with `(Pending)` for those that the database does not have |
| `migrations has-pending-model-changes` | the same, or `AppDb::has_pending_model_changes(MIGRATIONS)` in a test |
| `migrations script`, `migrations script From To` | the same: it prints the SQL of all migrations, or of those after `From` up to `To`, with the history. `AppDb::migrations_script(MIGRATIONS, from, to)` returns it |
| `migrations script --idempotent` | the same, or `AppDb::idempotent_migrations_script(MIGRATIONS, from, to)`: each migration first looks into the history, so that the script can run again and on databases that have some of them. Not for SQLite, as in Entity Framework. On MySQL, it is for the client `mysql`, which knows `DELIMITER` |
| `database update`, `database update AddStars`, `database update 0` | the same, also again and again, forward to the last migration or to one, or [back](#taking-migrations-back) to one. `db.migrate_to(MIGRATIONS, "add_stars")` does it in the program |
| `--context`, `--project` | `--context`, and the options of `cargo run`: `--package`, `--bin`, `--features` and so on |

The migration is an SQL file such as `20260301120000_add_stars.sql`. Read it, change it where you know better, and commit it:

```sql
ALTER TABLE "blogs" RENAME COLUMN "title" TO "name";
-- The rows that exist get 0 in "stars".
ALTER TABLE "blogs" ADD "stars" INTEGER NOT NULL DEFAULT 0;
```

What the entities do not tell, `migrations add` asks for, and writes nothing until it knows. In Rust, a `NewMigration` says the same:

| Change | Option | `NewMigration::new("name")` |
| --- | --- | --- |
| A table or column has a new name | `--rename blogs=sites`, `--rename blogs.title=name` | `.rename("blogs.title", "name")` |
| A new required date, GUID, enum or foreign key, or a column that becomes required | `--default "blogs.kind='draft'"`, any SQL such as `lower(title)` | `.default_value("blogs.kind", "'draft'")` |
| A table or column is deleted, or gets a type that may not hold its values | `--allow-data-loss` | `.allow_data_loss()` |

- On SQLite, there is no snapshot of the model. The migrations run in a new database in memory, whose tables are compared with those of the entities. So SQL written by hand counts, and two branches that each add a migration have no conflict in a file: `has_pending_model_changes` in a test tells whether both together still make the model.
- Entity Framework takes a column that is gone and a new one of the same type for a rename, and may be wrong. Here you say so.
- A change that `ALTER TABLE` cannot make on SQLite, such as another type, `NOT NULL` or a foreign key, creates the table anew and copies its rows, as in Entity Framework. The indexes, triggers and views on it and the defaults of its columns stay, and so does the sequence of the key, so that the key of a deleted row is not given again. A table with a `CHECK` without a name, a `COLLATE`, an `ON UPDATE` or another part that would be lost is not rebuilt: write that migration by hand.
- [Defaults, computed columns and checks](#defaults-computed-columns-and-checks) are compared too. The rows that exist get the default of a new column. A default that only the database has stays, also when the entity has lost it, since `add` writes the column then.
- What an entity cannot say, such as a trigger, a view, a `CHECK` without a name or an index on an expression, is no change of the model. Types are compared as SQLite uses them, so `VARCHAR(50)` is `TEXT`, and a field that changes from a date to a GUID, which are both `TEXT`, is not seen.
- An entity with `#[entity(view = "writer_pages")]` instead of `table` reads a view, like `ToView("...")` with `HasNoKey()`: `ensure_created` and `migrations add` do not create it, so a migration of your own does. It needs no key, and may have navigations.
- A table that only your own SQL knows would be dropped as one that has lost its entity. Name it on the context: `#[db_context(exclude_from_migrations("audit"))]`.

For [PostgreSQL](#postgresql), [MySQL](#mysql) and [SQL Server](#sql-server), the same commands write their SQL, and need no server. The connection of the context, a `SharedConnection`, `BlockingConnection` or pool, tells for which database. What differs:

- Each file ends with comments that say what it changes, and all of them together are what the next `migrations add` compares with the entities, as Entity Framework does with its model snapshot. Keep these lines. Two branches that change different things have no conflict.

```sql
ALTER TABLE "blogs" ADD "stars" integer NOT NULL DEFAULT 0;

-- What changed, for the next `migrations add`. Keep these lines:
-- @ column | blogs | stars | integer | required
```

- SQL written by hand is not read. When it makes something that an entity has, add the line for it, or change the SQL of a generated migration and leave its lines. Tables that no line names are not touched.
- `ALTER TABLE` makes every change, so no table is created anew. A column that gets another type is converted with `CAST`, which needs `--allow-data-loss` where a value may not fit. Foreign keys that stand in the way are dropped before and added after it.
- A table with a new name keeps its rows, and its keys and indexes get the names that belong to it.
- A view that reads a changed column stands in the way of the change: drop it in the migration and create it again.
- The file has run on empty tables when it is written, but not on your rows: two rows with one value fail a new unique index when the database is updated, and the migration is rolled back.

- `migrate` in a database that `ensure_created` has made fails, as in Entity Framework, since the tables are there already. Use one of the two for a database.

### Taking migrations back

Beside each migration, `migrations add` writes the script that takes it back, like the method `Down` in Entity Framework: `20260301120000_add_stars.down.sql`.

```sh
cargo linqrs database update create       # back to the migration `create`, or forward to it
cargo linqrs database update 0            # takes all of them back
```

```rust
let ran = db.migrate_to_async(MIGRATIONS, "create").await?;    // the ids of those that it ran
```

- The migrations after the target are taken back one by one, the last one first, each like a migration in a transaction with its record. `linqrs::migrations!` reads both files, and for a migration in the program there is `Migration::new(id, sql).with_down(sql)`.
- Nothing happens when one of them has no such script. `migrations add` says so when it cannot write one. For SQL of your own, write the file too. An empty one is right where there is nothing to undo.
- What a migration has deleted is gone. A column that comes back and is required has `0`, an empty text or another such value in the rows that exist, as in Entity Framework. A required foreign key finds no row with that key, so the way back is refused while there are such rows.
- On SQLite the script was run before it is written, and the tables were compared with those before the migration.

### Indexes and foreign keys

An entity declares the indexes and foreign keys that `ensure_created` creates with its table:

```rust
#[derive(Entity)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(unique)]                                       // HasIndex(b => b.Url).IsUnique()
    url: String,
}

#[derive(Entity)]
#[entity(table = "posts")]
#[entity(index(blog_id, descending(published_on)))]         // HasIndex(p => new { p.BlogId, p.PublishedOn }).IsDescending(false, true)
#[entity(unique(slug, filter = "archived = 0"))]            // HasIndex(p => p.Slug).IsUnique().HasFilter("archived = 0")
struct Post {
    id: i64,
    #[entity(foreign_key = Blog)]                           // HasOne<Blog>().WithMany().HasForeignKey(p => p.BlogId)
    blog_id: i64,
    #[entity(foreign_key = Author, on_delete = SetNull)]    // ... .OnDelete(DeleteBehavior.SetNull)
    author_id: Option<i64>,
    slug: String,
    published_on: Date,
    archived: bool,
}
```

| Entity Framework | linqrs |
| --- | --- |
| `ToTable("orders", "sales")`, `[Table("orders", Schema = "sales")]` | `#[entity(table = "orders", schema = "sales")]` on the struct |
| `HasIndex(a => a.Name)`, `[Index(nameof(Name))]` | `#[entity(index)]` on the field |
| `HasIndex(p => new { p.BlogId, p.Year })` | `#[entity(index(blog_id, year))]` on the struct |
| `IsUnique()` | `unique` instead of `index` |
| `IsDescending(false, true)` | `index(blog_id, descending(year))` |
| `HasFilter("...")`, `HasDatabaseName("...")` | `filter = "..."`, `name = "..."` on the struct |
| `HasOne<Blog>().WithMany().HasForeignKey(p => p.BlogId)` | `#[entity(foreign_key = Blog)]` on the field, and a [navigation](#loading-related-rows) on either side or none |
| `HasForeignKey(b => new { b.Shelf, b.Place })` | `#[entity(foreign_key(shelf, place, references = Slot))]` on the struct |
| `HasPrincipalKey(c => c.Code)`, `HasAlternateKey(c => c.Code)` | `#[entity(foreign_key = Country, principal_key = code)]` on the field, `principal_key(code, part)` in `foreign_key(...)` on the struct, and `unique` on what it names |
| `OnDelete(DeleteBehavior.Restrict)`, `HasConstraintName("...")` | `on_delete = Restrict`, `name = "..."` |

- The names are those of Entity Framework, such as `IX_posts_blog_id_published_on` and `FK_posts_blogs_blog_id`, and so are the rules: a foreign key deletes the rows that refer to a deleted one, `Cascade`, unless one of its fields is an `Option`: then the default is `NoAction`, and the database refuses the delete. `SetNull` and `Restrict` are the others. Each foreign key has an index, unless the key or another index begins with its fields.
- A foreign key refers to the key of the other entity, or with `principal_key` to other fields that have a unique index without a filter, in the same order and none of them an `Option`. Navigations, `include` and `save_changes` follow it all the same. What cannot work does not compile: a field of another type than the key, a name that no field has, or `SetNull` without an `Option`. A key that is a foreign key, such as the `user_id` of a `Profile`, is not generated by the database.
- A `schema` is for PostgreSQL and SQL Server, where the tables of one context may be in several: `ensure_created` and migrations create it, and queries, foreign keys and navigations go from one to the other. Without it, a table is in the one that the connection uses. The table between two entities of `many_to_many` is in the schema that both have, or in `many_to_many(schema = "...")`. In `migrations add --rename` and `exclude_from_migrations`, the table is `sales.orders`, and `--rename orders=sales.orders` moves it there. SQLite and MySQL have no schemas in a database, so the name stands alone there, and two tables that only differ in their schema are refused.
- The table that a foreign key refers to is created too, also when the context has no `Table` for it. A table that exists stays as it is: a [migration](#generating-migrations) adds an index to it. `TableSchema::of::<Post>()` shows the statements, `create_sql()` and `index_sql()`.
- `save_changes` knows them, as in Entity Framework, so the order of the calls does not matter: it writes a row after the rows it refers to, deletes it before them, and lets it take a unique value after another row gave it up. An order that the database accepts stays as it is. Two rows that swap unique values need a third value in between, as in Entity Framework.
- The context knows only what its changes say, and leaves the rest to the order of the calls: which rows a `Cascade` takes along, which ones a filter leaves out of an index, and where a row was before that it did not load. With `SetNull`, a row can be written before or after the delete of the one it refers to, so nothing moves.
- A delete does not change the entities that the context tracks, so there is no `ClientSetNull` or `ClientCascade`: load the rows that `SetNull` changed again before you update them. What becomes of an entity that you take out of a list is [another matter](#saving-a-changed-graph).

### Defaults, computed columns and checks

The database makes the value of a column with a default when it is not set, and that of a computed column always:

```rust
#[derive(Entity, Default)]
#[entity(table = "products", check("CK_sale", "sale_price <= price"))]    // HasCheckConstraint("CK_sale", "...")
struct Product {
    id: i64,
    name: String,
    #[entity(check = "price >= 0")]                         // CK_products_price
    price: f64,
    sale_price: f64,
    #[entity(default = 3)]                                  // HasDefaultValue(3)
    stars: i32,
    #[entity(default = true)]
    active: bool,
    #[entity(default_sql = "datetime('now')")]              // HasDefaultValueSql("datetime('now')")
    created_at: String,
    #[entity(computed = "price - sale_price", stored)]      // HasComputedColumnSql("price - sale_price", stored: true)
    discount: f64,
}

let mut product = Product { name: "Lamp".into(), price: 20.0, sale_price: 15.0, active: true, ..Product::default() };
let added = db.product.add(&product);       // INSERT INTO "products" ("name", "price", "sale_price") ... RETURNING "id", "stars", ...
db.save_changes_async().await?;
added.assign_key(&mut product);             // the id, stars: 3, created_at and discount: 5.0
```

- As in Entity Framework, `add` leaves a column with a default to the database while its field has the value that stands for "not set": `Default::default()`, which is `0`, `false`, an empty text or `None`, and for a `bool` whose default is `true`, `true`. So `stars: 0` becomes 3. When 0 is a value of its own, name another one: `#[entity(default = 3, sentinel = -1)]`. A type without `Default`, such as a date, needs a `sentinel` or an `Option`.
- `update` writes a column with a default like any other, also with `0`. No change writes a computed column, whatever the field has.
- `assign_key` writes the values into the entity, and after an `update` those of the computed columns, as `add` and `update` only borrow it. An entity without them is still understood: what stands for "not set" is no change. When the program sets its key and a query has returned the row too, the context cannot tell the two copies apart, and `save_changes` returns `QueryError::DefaultsNotAssigned`.
- The SQL names columns, not fields. `computed`, `default_sql` and `check` are for SQLite, and it checks them when the table is created.
- A computed column has the type of its field in the database, so that a `Decimal` compares as a number. Entity Framework gives it none.
- A key, a foreign key, a row version and a concurrency token cannot have a default or be computed, since the context has to know them. Entity Framework allows it for a key.
- A row that a check refuses fails the save with the error of the database, which names the check. Correct the entity and save again.

### Entities from a database

`cargo linqrs dbcontext scaffold` writes the entities and the context for a database that is there already, like `dotnet ef dbcontext scaffold`:

```sh
cargo linqrs dbcontext scaffold postgres://localhost/shop --context ShopDb --output src/model.rs
cargo linqrs dbcontext scaffold "Server=(localdb)\mssqllocaldb;Database=shop;Trusted_Connection=True"
cargo linqrs dbcontext scaffold app.db --table users --table orders
cargo linqrs dbcontext scaffold postgres://localhost/shop --schema sales --table hr.people
```

It reads the tables of all schemas, or those that `--schema` and `--table` name, as `dotnet ef` does.

`scaffold("ShopDb", &[])` and `scaffold_async` on a `SharedConnection` or `BlockingConnection` return the same text. Read it and keep it: it is a program like one that you have written.

```rust
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "orders")]
pub struct Order {
    pub id: i32,
    #[entity(foreign_key = Customer)]
    pub customer_id: i64,
    #[entity(default = 7)]
    pub number: i32,
    pub customer: Option<Customer>,
    pub order_notes: Vec<OrderNote>,
}
```

- It writes keys, foreign keys with their navigations, indexes, defaults, computed columns, checks and views. What an entity cannot say, such as an index on an expression or a foreign key to another column than the key, is left out with a comment.
- A navigation is left out where two foreign keys lead to the same table, or where a struct would contain itself.
- A column with a type that no field has by itself gets `sql_type`. SQLite does not tell a `bool` or a date from a number or a text, unless the column was declared as `BOOLEAN` or `DATETIME`, so change these types by hand.
- The next `migrations add` for PostgreSQL, MySQL or SQL Server would create all of these tables, as it does in Entity Framework. Add a first migration, empty its SQL and keep its comments, and they are taken for there. On SQLite, the SQL counts and not a comment: keep it, and record the migration in that database with `migrations script`, of which you run only the two statements about `__linqrs_migrations`.
- The types need the features `time`, `uuid`, `rust_decimal` and `json`, and `serde_json` in your `Cargo.toml` for a JSON column.

### New rows that refer to each other

`add` saves an entity with the new ones in its [navigations](#loading-related-rows), and with those in theirs, as `Add` of Entity Framework does. One `save_changes` writes them all, each after those it refers to, with the keys that the database generates:

```rust
let owner = Author { id: 0, name: "Eve".into(), blogs: Vec::new() };
let first = Post { id: 0, title: "First".into(), stars: 5, blog_id: 0, author_id: None, blog: None, author: None };
let mut blog = Blog { id: 0, name: "Rust".into(), owner_id: 0, owner, posts: vec![first] };

let added = db.blog.add(&blog);
db.save_changes_async().await?;     // INSERT INTO "authors", then "blogs", then "posts"

added.assign_key(&mut blog);        // blog.id, blog.owner_id, blog.posts[0].blog_id and the others are the real keys
```

- The entity in a navigation counts, and not the foreign key beside it, as in Entity Framework: a post in `blog.posts` gets the key of that blog, whatever its `blog_id` was. So does a post with `blog: Some(blog)`. Where the navigation is `None`, the foreign key counts.
- The context does not add an entity again that it knows: one that a query loaded, that is saved, or that waits to be saved. So `Post { blog: Some(blog), .. }` adds only the post when the blog was loaded. The blog stays as it is, and the context does not look into it. A post that the context knows moves to a new blog that has it in `posts`, and its other changes are saved too.
- An entity that the context does not know is new, also when it has a key, as in Entity Framework. The save fails when its row exists already, such as for a blog that another context or an `as_no_tracking` query loaded. Load it with this context, or leave the field `None` and set the foreign key. In a field without `Option`, an empty entity such as `Author::default()` is none when the foreign key beside it is set.
- Each value is an entity of its own, so two posts that each hold a new `Author` add two authors, also when these are equal. For one author, add it first and give both posts its temporary key, below. Entities whose key you choose, such as a tag with its name as the key, are the same one when they have the same key.
- `assign_key` finds the entities of a list by their values, so call it before you change them. Those that it does not find keep the keys that they have.
- After a save that failed, correct the entities and add the first one again by its temporary key: with `blog.id = added.temporary_key()`, `db.blog.add(&blog)` takes the place of what was added before. `detach` and `remove` with that key take all of it back, but not what another new entity refers to.

Without a navigation, `temporary_key` is the value of the key until the database has generated it, for the foreign keys of other new entities. Entity Framework gives such a key a temporary value too:

```rust
let author = db.author.add(&Author { id: 0, name: "Eve".into(), blogs: Vec::new() });
let mut post = Post { id: 0, title: "Second".into(), stars: 4, blog_id: blog.id, author_id: Some(author.temporary_key()), blog: None, author: None };
let added = db.post.add(&post);
db.save_changes_async().await?;

added.assign_key(&mut post);        // post.id and post.author_id are the real keys
```

| Entity Framework | linqrs |
| --- | --- |
| `blog.Posts.Add(post)`, `post.Blog = blog`, before `Add` | `blog.posts.push(post)`, `post.blog = Some(blog)`, before `add` |
| One new `author` for two posts | `author_id: Some(author.temporary_key())` in both, where `let author = db.author.add(&author)` |
| `db.Entry(blog).Property(b => b.Id).CurrentValue` | `added.temporary_key()` |
| `post.Id` and `post.BlogId` after `SaveChanges` | `added.assign_key(&mut post)`, also on the `Updated` of `update` |

- `save_changes` puts the real key into every foreign key that leads to the table: one of a row that is there already, one of several fields, and one that is a key itself, such as the `user_id` of a `Profile`, to which others may refer in turn. The foreign keys must be [declared](#indexes-and-foreign-keys).
- The temporary key also finds the new entity itself: `update`, `remove`, `detach` and `add` take a copy that has it, such as to correct the entity after a save that failed. Once it is saved, `temporary_key` returns the real key, and the temporary one still stands for it in this context until `discard_changes`.
- It is a number that no database generates, near `i64::MIN` or `i32::MIN`, or near the highest number of an unsigned key, as in Entity Framework. A key of less than 32 bits has none, which does not compile. A query does not find it, since the row is not there yet.
- A save that cannot replace one writes nothing and fails with `QueryError::TemporaryKey`: a column that is no foreign key to the table has it, no change adds the row any more, or two new rows each need the other one first, which Entity Framework refuses too. Then add one without the other, and `update` it by its temporary key in the same save.

### Saving a changed graph

`update` goes through the [navigations](#loading-related-rows) too, as `SaveChanges` of Entity Framework finds out what has changed in the entities that it tracks. It adds the new ones, updates the columns that you have changed in the others, and deletes those that you have taken out, on every level:

```rust
let mut blog = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).where_(|b| b.id == 1)).single_async().await?;
blog.posts.remove(1);
blog.posts[0].title = "Changed".into();
blog.posts.push(Post { id: 0, title: "New".into(), stars: 0, blog_id: 0, author_id: None, blog: None, author: None });

let updated = db.blog.update(&blog);
db.save_changes_async().await?;     // UPDATE "posts" SET "title" = ?, INSERT INTO "posts" and DELETE FROM "posts"

updated.assign_key(&mut blog);      // the id and the blog_id of the new post
```

| Entity Framework | linqrs |
| --- | --- |
| `blog.Posts[0].Title = "Changed"`, `blog.Posts.Add(post)` | the same on `blog.posts`, then `db.blog.update(&blog)` |
| `blog.Posts.Remove(post)`, `blog.Posts.Clear()` | `blog.posts.remove(0)`, `blog.posts.clear()`, then `update`, which deletes the posts |
| `other.Posts.Add(blog.Posts[0])` | `other.posts.push(blog.posts.remove(0))`, then `update` for both blogs, in any order |
| `post.Author = author`, `post.AuthorId = 2` | `post.author = Some(author)`, `post.author_id = Some(2)`: what has changed counts, and the navigation when both have. It is no change to put the author there whose key the post has already |
| `post.Author = null` | `post.author_id = None`, and `post.author = None` |

- An entity has changed when it is not as the same place of the graph was when the context last saw it: when a query returned the graph, or `add` or `update` was given it. So a graph can be older than what another copy of a row has saved since, and it takes nothing back. The entity that you pass itself is compared with its row, as [above](#tracking-and-concurrency).
- A post that moves back to its first blog counts as new there once the context has seen that blog without it, or once `assign_key` has given the post the key of the other blog. So pass both blogs when a post moves.
- Entity Framework has one instance for each row, and your code can have more copies. Each can be given to `update`, and the new entities of all of them are added. The context tells the copies apart by the lists that a query has returned, by what is in them, and then by where they are in memory. There is nothing to tell apart when you save before you go on with another copy, and start each unit of work with `discard_changes` or a new context, as Entity Framework advises. Otherwise, four things can go wrong, unless a [row version](#tracking-and-concurrency) makes the copies different:
  - Two copies that are alike count as one when they are in the same variable one after the other, such as in a loop. The new entities of the first one are lost.
  - A new entity that you have changed, or taken out of a copy, may be added as it was. When the context cannot tell which copy it is given, it takes nothing out, and deletes nothing.
  - An entity that you change back to what another copy has may not be saved, unless one of its lists is still the one that a query has returned.
  - When you change several clones of a blog by turns, or go on with an older copy than the last four, the context may take one for another, and delete a post that only the other one has. The blog that a query has returned is no such one: the memory of its lists tells which one it is, so it deletes nothing that a clone has added.
- An entity is new without a key, which is `0` for one that the database generates, or with a key of your own that the context does not know. One with a generated key that the context does not know has a row, as for `Update` of Entity Framework: all its columns are written. So a graph of an `as_no_tracking` query, or one that a client sent as JSON, can be passed as it is.
- An entity that another one refers to, such as an author, only gives its key when it comes from elsewhere: another query, or a value with the key and nothing else. Call `update` for its own changes. Entity Framework saves these too, and overwrites the whole row of one that it does not know.
- An entity that you take out of a list is deleted, and the database deletes what refers to it, as for `remove`. When its foreign key is an `Option`, the entity stays, and the key becomes `NULL`. Both are as in Entity Framework, whatever `on_delete` says about the key. Only when that is `Restrict` or `NoAction`, and the key cannot be `NULL`, nothing can become of the entity: `save_changes` fails with `QueryError::Severed`, where Entity Framework throws. An `Option` such as `blog.header` holds one entity, so another one in its place deletes it.
- It stays when it comes into another list before the save, or into the same one again, or when you pass it to `update` itself. What you have of it still has the old foreign key, which counts then.
- `update` deletes only what a list surely held: a query loaded it with `include` or [`load`](#loading-related-rows-later), or the context added the blog with it. The list of a blog that was loaded without its posts only adds, and so does an empty `Vec` that nobody has filled, such as `Vec::new()` or what `std::mem::take` leaves. A `None` says nothing either. A `Vec` that you empty with `clear`, `remove`, `retain` or `drain` has still its memory, which tells the context that all is taken out.
- A list that a query has returned is known by its memory, until you have put two or more into it. When another query has returned the blog too, a list that you have made anew, or that has grown so, may also be one for that copy. So the context may delete nothing when such a list has only new posts, or posts that a query has returned on their own, or when it is just as the list of that copy. Load what you do not give back with `as_no_tracking()`. After a `load`, the blog as it was before counts as another copy, since a clone is still so. The list has room for twice as many posts then, and 16 more.
- A blog from elsewhere, such as the body of a request, is taken for the one that the context has loaded, so that the posts that it lacks are deleted. So is another copy of the blog into which you put some of the posts that have come with the loaded one. Entity Framework refuses a second instance. A context that has loaded nothing deletes nothing.
- Before the save, `update` can be called again: its new entities take the place of those that the last call added. They have no keys yet, so the context finds out which one each is by what is in them and by their order: as little as possible has changed. When you change so much that nobody could tell them apart, save in between. After a save that failed, correct the graph and pass it once more.
- After the save, call `assign_key`. A new entity that was saved, and that `update` is given again without its key, would be added twice: the save fails with `QueryError::KeyNotAssigned` instead. `assign_key` also writes the new row versions of the entities in the navigations. It writes into the graph that you give it, so call it for a clone from before too, or clone the graph afterwards.
- An entity without `#[entity(key)]` has no other identity than its values, so one that has changed is a new one.

### Passing a connection

A query without a source runs with `to_list_on(&connection)`. An operator that returns one value, such as `first`, `count` or `sum`, runs with `execute_on(&connection)`. The `_async` forms, `to_list_on_async` and `execute_on_async`, also take a `&mut SqliteConnection`, which cannot be a bound source because it cannot be shared.

```rust
use linqrs::query::rusqlite::Connection;

let connection = Connection::open("app.db")?;
let adults: Vec<User> = query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name)).to_list_on(&connection)?;
let names: Vec<(i64, String)> = query!(User::query().select(|u| (u.id, u.name))).to_list_on(&connection)?;
let eve: Option<User> = query!(User::query().where_(|u| u.name == "Eve")).first_or_default().execute_on(&connection)?;

let mut transaction = pool.begin().await?;
let count: usize = User::query().count().execute_on_async(&mut *transaction).await?;
```

| Runs on | Blocking (`db-sqlite`) | Async (`db-sqlite-async`) |
| --- | --- | --- |
| A connection | `&rusqlite::Connection` | `&mut sqlx::SqliteConnection` |
| A transaction | `&rusqlite::Transaction` | `&mut *transaction` |
| A pool | | `&sqlx::SqlitePool` |

With `db-postgres`, `&mut sqlx::PgConnection`, `&mut *transaction` and `&sqlx::PgPool` take their place, with `db-mysql`, `&mut sqlx::MySqlConnection`, `&mut *transaction` and `&sqlx::MySqlPool`, and with `db-sqlserver`, `&mut SqlServerConnection` and `&SqlServerPool`.

### PostgreSQL

The feature `db-postgres` runs everything above on PostgreSQL, as the provider Npgsql does for Entity Framework. A context stays the same but for its connection:

```rust
use linqrs::query::sqlx::PgConnection;
use linqrs::query::{BlockingConnection, DataSource, DbContext, SharedConnection, Table};

#[derive(DbContext)]
struct AppDb<S: DataSource> {
    user: Table<User, S>,
}

// Async, like `UseNpgsql(...)`
let db = AppDb::new(SharedConnection::connect_postgres("postgres://app:secret@localhost/shop").await?);
db.ensure_created_async().await?;
db.save_changes_async().await?;

// Blocking
let db = AppDb::new(BlockingConnection::open_postgres("postgres://app:secret@localhost/shop")?);
db.ensure_created()?;
db.save_changes()?;
```

In a web server, take a connection from a `sqlx::PgPool` for each request with `SharedConnection::acquire(&pool)`, or bind the tables to the pool to read only. `BlockingConnection` runs the async driver on a runtime of its own, so do not use it in async code, where it panics.

`ensure_created` gives each column the type that Npgsql gives it. `#[entity(sql_type = "...")]` is used as it stands, as in `sql_type = "varchar(100)"` or `"jsonb"`. `TableSchema::of::<User>().for_database(Database::Postgres)` returns the statements.

| Rust | PostgreSQL |
| --- | --- |
| `bool` | `boolean` |
| `i8`, `u8`, `i16`; `u16`, `i32`; `u32`, `i64`, `u64` | `smallint`; `integer`; `bigint` |
| `f32`, `f64`, `Decimal` | `real`, `double precision`, `numeric` |
| `String`, `Vec<u8>`, `Uuid` | `text`, `bytea`, `uuid` |
| `Date`, `Time`, `Duration` | `date`, `time`, `interval` |
| `PlainDateTime` | `timestamp without time zone` |
| `UtcDateTime`, `OffsetDateTime` | `timestamp with time zone` |
| An enum, `#[db_enum(text)]`, `BitFlags` | `integer`, `text`, the type of its number |
| `Json<T>` | `jsonb` |
| A key that the database generates | `bigint GENERATED BY DEFAULT AS IDENTITY` |

What differs from SQLite:

- Times have six digits of a second, not seven, and a `timestamp with time zone` keeps the moment and not the offset: an `OffsetDateTime` comes back in UTC. Its `year()`, `hour()` and other parts are those in UTC too, whatever the time zone of the session is. Npgsql does the same.
- `NULL` sorts last, and first with `order_by_descending`. On SQLite it is the reverse. How texts sort, and which letters `to_uppercase` knows, depends on the collation of the database.
- `ensure_created` creates tables in the first schema of the `search_path`, unless an entity has a `schema`. `ensure_deleted` drops all tables and views there, and in the schemas that the entities name. The database itself has to be there. Another schema is chosen in the URL, as in `?options[search_path]=shop`.
- A migration runs in one transaction, and only one connection at a time migrates. Its SQL is that of PostgreSQL. [Generated migrations](#generating-migrations) work without a server.
- `set_command_timeout` ends a statement that takes longer, as in Entity Framework. It is 30 seconds on a connection from `connect_postgres` or `open_postgres`, also for a migration, unless the URL has `?options[statement_timeout]=5min`. A connection from a pool has what the options of the pool say.
- A `CompiledQuery` is made with `CompiledQuery::on(&Postgres, ...)`.
- For TLS, add `sqlx` to your `Cargo.toml` with one of its TLS features, such as `tls-rustls`.

### MySQL

The feature `db-mysql` does the same for MySQL 8, with the column types of the provider Pomelo for Entity Framework. It is tested with 8.4. `intersect` and `except` need 8.0.31, and MariaDB is not tested. The connection is `SharedConnection::connect_mysql`, `BlockingConnection::open_mysql` or a `sqlx::MySqlPool`:

```rust
let db = AppDb::new(SharedConnection::connect_mysql("mysql://app:secret@localhost/shop").await?);
let db = AppDb::new(BlockingConnection::open_mysql("mysql://app:secret@localhost/shop")?);
```

| Rust | MySQL |
| --- | --- |
| `bool` | `tinyint(1)` |
| `i8`, `u8`, `i16`; `u16`, `i32`; `u32`, `i64`, `u64` | `smallint`; `int`; `bigint` |
| `f32`, `f64`, `Decimal` | `float`, `double`, `decimal(65,30)` |
| `String`, `Vec<u8>` | `longtext`, `longblob`; in a key, foreign key or index `varchar(255)`, `varbinary(255)` |
| `Uuid` | `char(36)` |
| `Date`, `Time` and `Duration` | `date`, `time(6)` |
| `PlainDateTime`, `UtcDateTime`, `OffsetDateTime` | `datetime(6)`, in UTC for the last two |
| An enum, `#[db_enum(text)]`, `BitFlags` | `int`, `longtext`, the type of its number |
| `Json<T>` | `json` |
| A key that the database generates | `bigint AUTO_INCREMENT` |

What differs from SQLite:

- Texts are equal without regard to case, and `contains` and the others find them so, with the default collation of the server: `"ann" == "Ann"`. A unique index takes them for the same, too. Choose another collation for the database, such as `utf8mb4_0900_as_cs`, or for a column in its `sql_type`.
- A `time(6)` holds up to 838 hours, so a longer `Duration` cannot be stored in a column. Queries calculate with longer ones. For longer ones in a column, use an `i64` with the seconds.
- Times have six digits of a second, and an `OffsetDateTime` comes back in UTC, as on PostgreSQL.
- There is no `RETURNING`. The key comes from the server with the `INSERT`, and for [defaults and computed columns](#defaults-computed-columns-and-checks) `save_changes` runs one more query for each row, as Entity Framework does, and adds rows with such columns one by one. A computed column cannot read a key that the database generates.
- A statement such as `CREATE TABLE` commits the open transaction, so `ensure_created`, `ensure_deleted` and `migrate` refuse to run in one. A migration that fails keeps what the statements before the failure have changed in the tables, as in Entity Framework, and has no record: repair the database by hand and run it again. Keep migrations small. A lock of the server lets only one connection at a time migrate.
- After a deadlock, the server has already rolled the whole transaction back. What the program does in it afterwards is not written, and `commit` is an error. Use an [`ExecutionStrategy`](#locks-retries-and-compiled-queries) around the whole transaction.
- `set_command_timeout` limits a `SELECT`, and how long a change waits for another transaction. It is 30 seconds on a connection from `connect_mysql` or `open_mysql`.
- `execute_update` and `execute_delete` may read the table that they change, which MySQL refuses: the crate reads the rows in a subquery first.
- A user with the default `caching_sha2_password` needs TLS, or the RSA encryption of the password: add `sqlx` to your `Cargo.toml` with the feature `tls-rustls` or `mysql-rsa`.
- `NULL` sorts first, as on SQLite. An index with a `filter` is an error, since MySQL has none.
- `CompiledQuery::on(&MySql, ...)` translates for it, and [`cargo linqrs`](#generating-migrations) writes its migrations.

### SQL Server

The feature `db-sqlserver` does the same for SQL Server, as the provider `Microsoft.EntityFrameworkCore.SqlServer` does for Entity Framework. The driver is `tiberius`, since `sqlx` has none, and the connection string is that of ADO.NET:

```rust
use linqrs::query::{BlockingConnection, SharedConnection, SqlServerPool};

// Async, like `UseSqlServer(...)`
let db = AppDb::new(SharedConnection::connect_sqlserver("Server=localhost,1433;Database=shop;User Id=app;Password=secret;TrustServerCertificate=True").await?);
// Blocking, on LocalDB
let db = AppDb::new(BlockingConnection::open_sqlserver(r"Server=(localdb)\mssqllocaldb;Database=shop;Trusted_Connection=True")?);
// A connection of a pool for each request
let pool = SqlServerPool::new("Server=localhost;Database=shop;User Id=app;Password=secret");
let db = AppDb::new(SharedConnection::acquire_sqlserver(&pool).await?);
```

| Rust | SQL Server |
| --- | --- |
| `bool` | `bit` |
| `i8`, `u8`, `i16`; `u16`, `i32`; `u32`, `i64`, `u64` | `smallint`; `int`; `bigint` |
| `f32`, `f64`, `Decimal` | `real`, `float`, `decimal(18,2)` |
| `String`, `Vec<u8>` | `nvarchar(max)`, `varbinary(max)`; in a key, foreign key or index `nvarchar(450)`, `varbinary(900)` |
| `Uuid` | `uniqueidentifier` |
| `Date`, `Time`, `PlainDateTime` | `date`, `time`, `datetime2` |
| `UtcDateTime`, `OffsetDateTime` | `datetimeoffset`, which keeps the offset |
| `Duration` | `bigint`, in microseconds |
| An enum, `#[db_enum(text)]`, `BitFlags` | `int`, `nvarchar(max)`, the type of its number |
| `Json<T>` | `nvarchar(max)` |
| A key that the database generates | `bigint IDENTITY` |

What differs from SQLite:

- A `decimal(18,2)` has two digits after the point, as in Entity Framework, and the server rounds the others away without a word. Say `#[entity(sql_type = "decimal(18,4)")]` where you need more.
- A `TimeSpan` of Entity Framework is a `time`, which has no sign and less than a day. A `Duration` has both, so it is a number here. For a `time` column, use `Time`.
- Texts are equal without regard to case, and to spaces at the end, with the default collation: `"ann" == "Ann "`. A `sql_type` with a `COLLATE` changes that for a column. `len` counts UTF-16 units.
- A table cannot be reached by two foreign keys that delete, or by a circle of them: the server refuses to create the second one. Say `on_delete = NoAction` for one, as in Entity Framework.
- A query waits for the transaction of another connection that has written what it reads, unless the database has `READ_COMMITTED_SNAPSHOT`. Entity Framework turns that on when it creates a database. Do so for yours: `ALTER DATABASE shop SET READ_COMMITTED_SNAPSHOT ON`.
- A unique index leaves the rows out that have `NULL`, of which there could be only one otherwise. `Restrict` is `NoAction` there.
- A key of your own in a column that the server numbers is written with `IDENTITY_INSERT`, which Entity Framework leaves to you. New rows that are saved together go in one `MERGE`, as there.
- An error such as a deadlock or a text that is no number ends the whole transaction. Whatever the program does in it from then on is an error, until it is rolled back, so that nothing is written on its own.
- `set_command_timeout` is how long the server may take to answer: 30 seconds at first. The connection goes on after it, and so does the transaction.
- A cancelled operation ends on the server before the next one begins, and its result is not read.
- In a script of `execute_sql`, `migrate` and the generated migrations, a line `GO` ends a part, as in the tools of SQL Server. Generated migrations drop and create what stands in the way of a change to a column, such as an index or a default. A column of a table that is there can only begin to count when the table is made anew, which they do, too.
- JSON documents are texts, and need SQL Server 2016. A text in a document is `NULL` in a query when it has more than 4,000 characters, as with `JSON_VALUE` in Entity Framework. `min` and `max` of two values need 2022, and the rest 2017.
- A `rowversion` has no counterpart: `scaffold` leaves the column out, and `#[entity(row_version)]` is a number that `save_changes` increases.
- On Linux, `tiberius` encrypts with OpenSSL, whose headers have to be there to compile it. A login as a user of Windows works on Windows.

### Dates, times, GUIDs and decimals

With the `time`, `uuid` and `rust_decimal` features, entities can have date, time, GUID and decimal fields. On [PostgreSQL](#postgresql), [MySQL](#mysql) and [SQL Server](#sql-server), they have types of their own. On SQLite, they are stored as text in the formats Entity Framework Core and Microsoft.Data.Sqlite use there, so a database written by an ASP.NET Core application reads back the same, and the reverse.

| .NET | Rust | Stored as |
| --- | --- | --- |
| `DateTime` | `time::PlainDateTime`, or `time::UtcDateTime` for a UTC time | `2024-03-01 12:34:56.1234567`, with up to seven digits of a second and no trailing zeros |
| `DateTimeOffset` | `time::OffsetDateTime` | `2024-03-01 12:34:56.5+02:00` |
| `DateOnly` | `time::Date` | `2024-03-01` |
| `TimeOnly` | `time::Time` | `08:30:00`, or `08:30:00.2500000` with a fraction |
| `TimeSpan` | `time::Duration` | `01:30:00`, or `-1.02:03:04.5000000` with days and a fraction |
| `Guid` | `uuid::Uuid` | `7E3A0F44-1B2C-4D5E-8F60-718293A4B5C6` |
| `decimal` | `rust_decimal::Decimal`, with the `rust_decimal` feature | `12.5`, `1.0`: at least one decimal and no trailing zeros |

Reading also accepts ISO 8601 with `T` and `Z`, SQLite's `datetime()` format, GUIDs in lowercase, and GUIDs stored as the 16 bytes of .NET's `Guid.ToByteArray`. Like .NET, times keep ticks of 100 nanoseconds: finer digits are dropped when they are written. A leap second, `23:59:60`, is an error, since the types of `time` have none.

Dates and times without an offset sort as text in time order. Decimals and times with an offset do not, and SQLite has no type for them, so queries use functions that the crate defines on the connection, as Entity Framework does for decimals with `ef_compare` and `EF_DECIMAL`:

- Decimals compare, sort, group and calculate as numbers, without rounding to floating point: `query!(db.line.sum(|l| l.price * Decimal::from(l.quantity)))` is exact. `average` returns an `f64`. A result that does not fit a `Decimal`, or text that is not a number, is an error, and a division by zero is `NULL`, as for other numbers in SQLite.
- Times with an offset compare, sort and group as moments, so `10:00+02:00` equals `08:00+00:00`. Entity Framework refuses these comparisons on SQLite.

#### Parts of dates and times

A query closure takes a date or time apart with the methods of the crate `time`:

```rust
use time::{Month, Weekday};

let march = query!(db.event.where_(|e| e.at.year() == 2024 && e.at.month() == Month::March)).to_list_async().await?;
let today = query!(db.event.where_(|e| e.at.date() == now.date())).count_async().await?;
let sundays = query!(db.event.where_(|e| e.ended.unwrap().weekday() == Weekday::Sunday)).to_list_async().await?;     // ended: Option<PlainDateTime>
let months = query!(db.event.group_by(|e| (e.at.year(), e.at.month())).select(|g| (g.key().0, g.key().1, g.count()))).to_list_async().await?;
```

| .NET | Rust | Type |
| --- | --- | --- |
| `Year`, `Day` | `year()`, `day()` | `i32`, `u8` |
| `Month` | `month()` | `time::Month`; `e.at.month() as i32` is the number from 1 to 12 |
| `DayOfYear` | `ordinal()` | `u16` |
| `DayOfWeek` | `weekday()` | `time::Weekday` |
| `Hour`, `Minute`, `Second` | `hour()`, `minute()`, `second()` | `u8` |
| `Millisecond` | `millisecond()`, `microsecond()`, `nanosecond()` | `u16`, `u32`, `u32`: each is the whole fraction of the second in that unit, while `Microsecond` and `Nanosecond` in .NET are only its last digits |
| `Date`, `DateOnly.FromDateTime(e.At)` | `date()` | `Date` |
| `TimeOfDay`, `TimeOnly.FromDateTime(e.At)` | `time()` | `Time` |

- They are what the same method of the value returns in Rust. On SQLite, Entity Framework rounds `Millisecond` and `TimeOfDay` to three digits, so that they can differ from .NET.
- The parts of a `Time` and of an `OffsetDateTime`, which has those of its own offset, are translated too. Entity Framework cannot use them in a `Where` on SQLite.
- An `Option` needs `unwrap()`, like `.Value`. Without a value, the part is `NULL`: no year is equal to it, and `!=` is true. To read it with `select`, write `Some(e.ended.unwrap().year())`, which is an `Option`.
- A part of a column uses no index. For many rows, compare the column with the two ends: `e.at >= start && e.at < end`.
- A `Month` and a `Weekday` can be columns as well. They are stored as numbers, a weekday from 0 for Sunday as in .NET.

#### Calculating with dates and times

`+` and `-` do in a query what they do with the values of the crate `time`, on SQLite:

```rust
use linqrs::query::functions;
use time::Duration;

let recent = query!(db.event.where_(|e| e.at + Duration::days(7) > now)).to_list_async().await?;
let expired = query!(db.event.where_(|e| e.at + Duration::days(e.trial_days) <= now)).to_list_async().await?;        // trial_days: i32
let long = query!(db.event.where_(|e| e.ended.unwrap() - e.at > Duration::hours(2))).to_list_async().await?;
let seconds = query!(db.event.average(|e| (e.ended.unwrap() - e.at).as_seconds_f64())).execute_async().await?;
let due = query!(db.event.where_(|e| functions::add_months(e.at, 1) < now)).to_list_async().await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `e.At.AddDays(7)`, `AddHours`, `AddMinutes`, `AddSeconds` | `e.at + Duration::days(7)`, or `- Duration::days(7)` |
| `e.At.AddDays(e.TrialDays)` | `e.at + Duration::days(e.trial_days)`, with an integer column. Also `weeks`, `hours`, `minutes`, `seconds`, `milliseconds` and `microseconds` |
| `e.At.AddMonths(1)`, `AddYears(1)` | `functions::add_months(e.at, 1)`, `functions::add_years(e.at, 1)` |
| `e.Ended - e.At` | `e.ended.unwrap() - e.at`, a `Duration` |
| `(e.Ended - e.At).TotalSeconds` | `as_seconds_f64()`, and `whole_weeks()`, `whole_days()`, `whole_hours()`, `whole_minutes()`, `whole_seconds()` without the fraction |
| `TimeSpan` as a property | `time::Duration`, stored in the same text, such as `1.02:03:04.5000000` |

- Results are exact to 100 nanoseconds. On SQLite, Entity Framework rounds them to milliseconds, and January 31 plus one month is March 2 there. Here it is February 29, as `AddMonths` returns in .NET.
- Entity Framework cannot add a `TimeSpan` to a column on SQLite, nor compare the difference of two columns or a `TimeSpan` other than with `==`. Here durations compare, sort and group by their length.
- As in Rust, a `Date` moves by the whole days of a duration, a `Time` goes on after midnight, and the difference of two `Time` is negative when the first one is earlier.
- A result before the year 1 or after 9999 is `NULL`, so a row whose time stands for "never", such as `9999-12-31`, does not fail the query, but is not found either.
- No index is used for a calculated column. Calculate with the value where you can: `e.at > now - Duration::days(7)`.
- On PostgreSQL, they are its own, such as `at + CAST($1 AS INTERVAL)`, exact to a microsecond. A result out of range is an error there. On MySQL, they are `DATE_ADD` and `TIMESTAMPDIFF`, and on SQL Server `DATEADD` and `DATEDIFF_BIG`, with durations as numbers of microseconds.
- `SeaQuery` panics for these calculations, which it does not translate. `Dialect::date_math` adds them to a dialect of your own.

A type of your own that wraps one of them, such as `struct Price(Decimal)`, sets `const KIND: ValueKind = ValueKind::Decimal` in its `FromValue`, and `const SQL_TYPE: &'static str = Decimal::SQL_TYPE` and `const STORE: StoreType = Decimal::STORE` for the tables that `ensure_created` creates on SQLite and on other databases. To calculate with it in a query, implement `Number` for it, with `const TYPE: NumberType = NumberType::Decimal`.

### Enums

`#[derive(DbEnum)]` makes an enum the type of a column. A variant is stored as its number, as Entity Framework stores an enum by default. `#[db_enum(text)]` stores its name instead, like `HasConversion<string>()`:

```rust
use linqrs::query::{DbEnum, Entity};

#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
enum Status {
    New,                              // 0
    Paid,                             // 1
    Cancelled = 10,
}

#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
#[db_enum(text)]
enum Carrier {
    Post,                             // 'Post'
    #[db_enum(name = "bike courier")]
    Bike,                             // 'bike courier'
}

#[derive(Entity)]
#[entity(table = "shipments")]
struct Shipment {
    id: i64,
    status: Status,                   // INTEGER NOT NULL
    carrier: Option<Carrier>,         // TEXT
}

let open = [Status::New, Status::Paid];
let shipments = query!(db.shipment.where_(|s| open.contains(&s.status) && s.carrier != Some(Carrier::Post))).to_list()?;
let totals: Vec<(Status, usize)> = query!(db.shipment.group_by(|s| s.status).select(|g| (g.key(), g.count()))).to_list()?;
query!(db.shipment.where_(|s| s.id == 7).execute_update(|s| s.status.set(Status::Cancelled)))?;
```

| Entity Framework | linqrs |
| --- | --- |
| An enum property, stored as a number | `#[derive(DbEnum)]` on the enum |
| `Properties<Carrier>().HaveConversion<string>()` | `#[db_enum(text)]` on the enum |
| A converter with other names | `#[db_enum(name = "...")]` on a variant |
| `(int)s.Status` | `s.status as i32`, for an enum stored as its number |

- The enum decides how it is stored, in every column. `HasConversion<string>()` decides for one property in Entity Framework; here a value in a closure does not know the column it is compared with, only its type. `#[entity(sql_type = "TEXT")]` on a field sets the type of the column and nothing more, while `[Column(TypeName = "TEXT")]` makes Entity Framework store the name.
- An enum sorts and compares by what is stored: `order_by(|s| s.status)` by the number, and for a text enum by the name, as text, as in Entity Framework.
- A number or name without a variant is an error, `QueryError::Conversion`. An enum in C# can hold any number, one in Rust only its variants. A text enum reads what Entity Framework reads: the name, also in other letter case, or the number that the column held before it held names, and an empty text as the variant `0`. A filter finds the exact name only.
- The numbers count from the first variant, so a new variant at the front or in the middle changes the ones after it, as in C#: add it at the end, or write the numbers.
- An enum can be the key of an entity or a concurrency token. The database does not generate an enum key, also when it is a number.

### Flags

With the `enumflags2` feature, a field of the type `BitFlags<T>` holds a set of flags, as one of an enum with `[Flags]` does in C#. The crate [`enumflags2`](https://docs.rs/enumflags2) provides the type, and `#[bitflags]` for the enum:

```rust
use enumflags2::{BitFlags, bitflags};

#[bitflags]
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Permission {
    Read,                             // 1
    Write,                            // 2
    Delete,                           // 4
}

#[derive(Entity)]
#[entity(table = "members")]
struct Member {
    id: i64,
    granted: BitFlags<Permission>,    // INTEGER NOT NULL
}

let writers = query!(db.member.where_(|m| m.granted.contains(Permission::Write))).to_list()?;
// SELECT "id", "granted" FROM "members" WHERE ("granted" & ?) = ?
query!(db.member.where_(|m| m.id == 7).execute_update(|m| m.granted.set(m.granted | Permission::Delete)))?;
query!(db.member.where_(|m| m.id == 7).execute_update(|m| m.granted.set(m.granted & !Permission::Write)))?;
```

| Entity Framework | linqrs |
| --- | --- |
| `[Flags] enum Permission { Read = 1, Write = 2 }` | `#[bitflags] #[repr(u32)] enum Permission { Read, Write }`, and `BitFlags<Permission>` for the field |
| `m.Granted.HasFlag(Permission.Write)` | `m.granted.contains(Permission::Write)` |
| `m.Granted.HasFlag(Permission.Read \| Permission.Write)`, both of them | `m.granted.contains(Permission::Read \| Permission::Write)` |
| `(m.Granted & (Permission.Read \| Permission.Write)) != 0`, one of them | `m.granted.intersects(Permission::Read \| Permission::Write)` |
| `m.Granted == 0` | `m.granted.is_empty()` |
| `m.Granted == Permission.Read`, this one only | `m.granted == BitFlags::from(Permission::Read)` |
| `m.Granted \| Permission.Write`, `m.Granted & ~Permission.Write` | `m.granted \| Permission::Write`, `m.granted & !Permission::Write` |

- The column holds the number of the set, the sum of its flags, as Entity Framework stores it. The enum needs no `#[derive(DbEnum)]`, which is for a column that holds one variant; it may have both.
- A number with a bit that is no flag of the enum is an error, `QueryError::Conversion`, where an enum in C# takes any number.
- Without the feature, an integer column holds flags as well: `|m| m.mask & 4 != 0`.

### Owned types and inheritance

A struct in an entity can be columns of its table, like an owned or complex type of Entity Framework, and an enum stores what inheritance does there:

```rust
use linqrs::query::{Entity, Owned};

#[derive(Owned)]
struct Address {
    street: Option<String>,
    city: String,
}

#[derive(Owned)]
enum Payment {
    Card { number: String, year: i32 },
    Transfer { iban: String },
    Cash,
}

#[derive(Entity)]
#[entity(table = "orders")]
struct Order {
    id: i64,
    #[entity(owned)]
    ship_to: Address,            // ship_to_street, ship_to_city
    #[entity(owned)]
    bill_to: Option<Address>,    // bill_to_street, bill_to_city, all NULL for None
    #[entity(owned)]
    payment: Payment,            // payment, payment_card_number, payment_card_year, payment_transfer_iban
}

let orders = query!(db.order.where_(|o| o.ship_to.city == "Huế" && matches!(o.payment, Payment::Card { year: 2030.., .. }))).to_list_async().await?;
let moved = query!(db.order.where_(|o| o.id == 7).execute_update_async(|o| o.ship_to.city.set("Đà Nẵng"))).await?;
```

| Entity Framework | linqrs |
| --- | --- |
| `OwnsOne(o => o.ShipTo)`, `ComplexProperty(o => o.ShipTo)` | `#[entity(owned)] ship_to: Address`, with `#[derive(Owned)]` on `Address` |
| Columns named `ShipTo_City` | `ship_to_city`. `#[entity(owned, column = "to")]` and `#[owned(column = "town")]` make it `to_town` |
| An owned type in an owned type | `#[owned(owned)]` on the field |
| A base class `Payment` with `Card` and `Transfer`, table per hierarchy | an enum. What all of them have belongs into the entity |
| The column `Discriminator` | the column with the name of the field. `#[owned(name = "card")]` on a variant is its value |
| `db.Payments.OfType<Card>()`, `p is Card { Year: > 2029 }` | `where_(\|o\| matches!(o.payment, Payment::Card { year: 2030.., .. }))` |

- The columns of owned fields come after the others in the table. `update` writes the changed ones, as those of any field.
- An `Option` of an owned type needs a field in that type that is no `Option`: its column tells whether there is a value. `o.bill_to == None` asks for it.
- The columns of a variant are `NULL` in every other one, so all of them are nullable. In `select`, `Some(o.payment.card.year)` reads such a value.
- A variant may have a struct with `#[derive(Owned)]` instead of fields: `Card(CardPayment)`.
- `matches!` also asks about any other column: `matches!(o.status, Status::Open | Status::Paid)`, `matches!(o.age, 18..=65)`, `matches!(o.email, Some(_))`. A pattern gives no names to values.
- An owned field has no key, foreign key, index or default. Put a column that needs one into the entity itself.
- Table per type and table per concrete type have no counterpart. For several tables, use an entity for each and a navigation.

### JSON documents

With the feature `json`, a field `Json<T>` is a column that holds a document, like a complex type with `ToJson()` or a list of values in Entity Framework. `T` is what `serde` reads and writes: a struct, a `Vec`, a map or a `serde_json::Value`. The column is `jsonb` on PostgreSQL, `json` on MySQL, `nvarchar(max)` on SQL Server and `TEXT` on SQLite.

```rust
use linqrs::query::{Json, JsonType};

#[derive(Serialize, Deserialize, JsonType)]
struct Details { views: i32, author: Author, items: Vec<Item> }     // Author and Item derive the same

#[derive(Entity)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    tags: Json<Vec<String>>,
    details: Json<Details>,
}

let rust = query!(db.post.where_(|p| p.tags.contains("rust") && p.tags.len() > 1)).to_list()?;
let popular = query!(db.post.where_(|p| p.details.views > 100 && p.details.author.name == "Ann")).to_list()?;
let costly = query!(db.post.where_(|p| p.details.items.where_(|i| i.price > 9.5).any())).to_list()?;
query!(db.post.where_(|p| p.id == 1).execute_update(|p| p.details.views.set(p.details.views + 1)))?;

post.tags.push("new".into());      // a `Json<T>` derefs to its `T`
db.post.update(&post);
```

| Entity Framework | linqrs |
| --- | --- |
| `List<string> Tags { get; set; }` | `tags: Json<Vec<String>>` |
| `p.Tags.Contains("rust")`, `p.Tags.Count > 1`, `!p.Tags.Any()` | `p.tags.contains("rust")`, `p.tags.len() > 1`, `p.tags.is_empty()` |
| `ComplexProperty(p => p.Details, d => d.ToJson())` | `details: Json<Details>`, and `#[derive(JsonType)]` on `Details` |
| `p.Details.Author.Name == "Ann"`, `p.Tags[0]` | `p.details.author.name == "Ann"`, `p.tags[0]` |
| `p.Details.Items.Any(i => i.Price > 9.5)`, `p.Details.Items.Count(...)` | `p.details.items.where_(\|i\| i.price > 9.5).any()`, `....count()`, and the other operators of a [navigation](#loading-related-rows) to many |
| `SetProperty(p => p.Details.Views, 5)` | `p.details.views.set(5)` |
| `EF.Functions.JsonValue(...)` | `functions::json_value::<i32, _>(p.details, "$.views") > Some(100)`, for a type without `JsonType` |

- `JsonType` takes the names from `serde`: it knows `rename`, `rename_all` and `flatten`. A query cannot use a field that `serde` skips or writes with a function of yours. An enum without fields in its variants is compared as a value: `p.details.state == State::Public`. Dates in a document need `json_value`, since their form there is a matter of `serde`.
- What is missing in a document is `NULL`, also below an `Option`: `p.details.author.name` of a post without an author is not `"Ann"`, and `p.details.author == None` finds that post.
- `p.tags[9]` is `NULL` after the end of the list. The position is a value of the program and part of the SQL.
- `set` leaves the rest of the document as it is, and does nothing where the struct or list around the value is missing. `p.tags[9].set(...)` after the end is left to the database: PostgreSQL, MySQL and SQL Server add the value to the list.
- `update` writes only the values of a document that have changed, so that another writer may change others at the same time. A list that has changed is written as a whole, where Entity Framework writes a property of an element by its position, which may be that of another element by then. The document is written as a whole where the row lacks one of these values, such as a field that the struct has got since, where more than 16 have changed that no object holds together, and for a column with a `sql_type`.
- Npgsql stores a `List<string>` as an array, `text[]`. Here it is `jsonb`, so a table that Entity Framework has made needs a type of your own.
- The names of a map are written in their order, so that a `HashMap` with the same content is no change.

### Rows and errors

Rows are read in the order of the select list:

- `#[derive(Entity)]` implements `FromRow`, so an entity reads its columns in field order.
- A `select` reads one column type or a tuple of them.
- A join reads a tuple of entities. The inner side of a `left_join` is `None` when all its columns are `NULL`.
- Column types are the integer types, `f32`, `f64`, `bool`, `String`, `Vec<u8>`, enums, and `Option` of any of them. With the `time`, `uuid`, `rust_decimal` and `enumflags2` features, also dates, times, GUIDs, decimals and sets of flags, above. Implement `FromValue` to read your own, and `SqlValue` to write it. SQLite stores a `bool` as an integer, and any integer but 0 reads as `true`, as in Microsoft.Data.Sqlite.

Failures follow .NET and are returned as `QueryError`:

| .NET | `QueryError` |
| --- | --- |
| `First`, `Single`, `Last` or `ElementAt` on no rows: `InvalidOperationException` | `NoElements` |
| `Single` or `SingleOrDefault` on two rows: `InvalidOperationException` | `MoreThanOneElement` |
| `NULL` read into a non-nullable property, or a text that is no name of an enum | `Conversion`, with the column position, the Rust type and the value |
| `ExecuteUpdate` without a setter | `NothingToUpdate` |
| A database error, such as `SqliteException` | `Database`, with the driver's error |

`Executor` and `AsyncExecutor` are the traits behind every way of running a query. Implement them, and `DataSource` for a bound source, to run queries on another database. `rusqlite` and `sqlx` must link the same SQLite library, so the crate uses `rusqlite` 0.43 with `sqlx` 0.9 and re-exports both as `linqrs::query::rusqlite` and `linqrs::query::sqlx`. Use the re-exports, or depend on the same versions.

## What is not there yet

Against Entity Framework Core 10. The [comparison](docs/ef.md) has what is there but works in another way.

| Not there | Until then |
| --- | --- |
| Oracle, Cosmos DB and other databases | `translate(&SeaQuery)`, or a `Dialect` and `Executor` of your own |
| Inheritance over several tables: table per type (`UseTptMappingStrategy`), table per concrete type (`UseTpcMappingStrategy`) | One table with an [enum](#owned-types-and-inheritance), or an entity for each table with a navigation |
| One entity in several tables (`SplitToTable`) | An entity for each table with a navigation |
| A schema for all tables of a context (`HasDefaultSchema`) | `schema` on each entity, the `search_path` of the connection on PostgreSQL, or the default schema of the user on SQL Server |
| Lazy loading | `include` and [`load`](#loading-related-rows-later) |
| Shadow properties | A field of the entity |
| `OwnsMany` in a table of its own | `Json<Vec<T>>`, or an entity with a foreign key |
| Sequences (`HasSequence`, `UseHiLo`), comments (`HasComment`) | SQL in a migration |
| Inserts, updates and deletes by stored procedures | `execute_sql` |
| `HasData` | [`use_seeding`](#seeding), or `INSERT` in a migration |
| `migrations bundle` | `migrate` in the program, or `cargo linqrs database update` |
| Window functions, full-text search and recursive queries in a closure | [`sql!`](#sql-by-hand) |

There in part:

- [JSON documents](#json-documents): a closure cannot use a date in a document, a map by its keys, or an enum whose variants have fields. `json_value` reads what has a path.
- [Owned fields](#owned-types-and-inheritance) have no key, foreign key, index or default.
- [Query filters](#query-filters) do not apply to a `CompiledQuery`, and interceptors do not work on a pool.
- `SeaQuery` does not translate questions about JSON documents, nor calculations with dates.
- `update` tells the copies of an entity apart by what is in them. When a program reads a row twice, changes the foreign key of one copy, saves, and puts the former entity back into its navigation, `update` keeps the foreign key. Change the foreign key too, or call `discard_changes` and read the row again.

The tests run on Linux and Windows with SQLite, PostgreSQL 18, MySQL 8.4 and SQL Server 2022. MariaDB, Azure SQL, macOS and older versions of the databases are not tested.
