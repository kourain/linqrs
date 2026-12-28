# Entity Framework style data access

`linqrs` gives Rust the data layer that an ASP.NET Core developer knows: a `DbContext` with its tables, LINQ queries, change tracking, `SaveChanges`, `Include` and migrations. It follows Entity Framework Core 10, and every operation that reaches the database has a blocking and an async form. This page sets each part of Entity Framework beside its Rust form, and says where the two differ and why.

Queries run on SQLite, [PostgreSQL](../README.md#postgresql), [MySQL](../README.md#mysql) and [SQL Server](../README.md#sql-server). The [README](../README.md#running-queries) explains each feature at length, and [LINQ on iterators](linq_iterator.md) covers LINQ on lists in memory.

| Part | What it covers |
| --- | --- |
| [Context and connection](#context-and-connection) | `DbContext`, `DbSet<T>`, one connection or a pool |
| [Queries](#queries) | The operators of `IQueryable<T>`, streams, subqueries, and what a closure can contain |
| [Related entities](#related-entities) | `Include`, `ThenInclude`, filtered includes, `AutoInclude` |
| [Saving](#saving) | Change tracking, `SaveChanges`, related entities, generated keys, concurrency tokens |
| [Transactions and batches](#transactions-and-batches) | `BeginTransaction`, several queries on one state of the database |
| [Bulk updates and deletes](#bulk-updates-and-deletes) | `ExecuteUpdate`, `ExecuteDelete` |
| [Query filters](#query-filters) | `HasQueryFilter`, for soft deletion and tenants |
| [SQL by hand](#sql-by-hand) | `FromSql`, `SqlQuery<T>`, `ExecuteSql` |
| [Tables and migrations](#tables-and-migrations) | `EnsureCreated`, `Migrate`, `dotnet ef`, indexes, foreign keys, defaults, checks |
| [Column types](#column-types) | Dates, GUIDs, decimals, enums, flags, owned types, inheritance |
| [Locks, retries and compiled queries](#locks-retries-and-compiled-queries) | `SetCommandTimeout`, `EnableRetryOnFailure`, `EF.CompileQuery` |
| [Logging and interceptors](#logging-and-interceptors) | `LogTo`, `AddInterceptors` |
| [Errors](#errors) | What an exception becomes |
| [What is missing](#what-is-missing) | Parts of Entity Framework that are not there, and what to use instead |

## Start

No Cargo feature is on by default. Choose the blocking driver, the async one or both, and `dbctx` for the context:

```toml
[dependencies]
linqrs = { path = "../linqrs", features = ["dbctx", "db-sqlite-async"] }    # async, with sqlx and Tokio
# linqrs = { path = "../linqrs", features = ["dbctx", "db-sqlite"] }        # blocking, with rusqlite
# linqrs = { path = "../linqrs", features = ["dbctx", "db-postgres"] }      # PostgreSQL, async and blocking
# linqrs = { path = "../linqrs", features = ["dbctx", "db-mysql"] }         # MySQL, async and blocking
# linqrs = { path = "../linqrs", features = ["dbctx", "db-sqlserver"] }     # SQL Server, async and blocking
```

```rust
use linqrs::query;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{DbContext, Entity, SharedConnection, Table};

#[derive(Entity)]
#[entity(table = "users")]
struct User {
    id: i64,
    name: String,
    age: i32,
    email: Option<String>,
}

#[derive(DbContext)]
struct AppDb {
    user: Table<User, SharedConnection<SqliteConnection>>,
}

let db = AppDb::new(SharedConnection::connect("sqlite:app.db").await?);
db.ensure_created_async().await?;

db.user.add(&User { id: 0, name: "Eve".into(), age: 29, email: None });
db.save_changes_async().await?;

let mut eve = query!(db.user.where_(|u| u.name == "Eve")).first_async().await?;
eve.age += 1;
db.user.update(&eve);
db.save_changes_async().await?;    // UPDATE "users" SET "age" = ? WHERE "id" = ?
```

## What is different everywhere

| Entity Framework | linqrs | Reason |
| --- | --- | --- |
| The compiler hands a query its lambdas as expression trees. | `query!(...)` around the chain does it. | Rust cannot look into a closure when the program runs, so the macro reads it when the program is compiled. An expression without a translation is a compile error, not an exception. |
| `ToList()` and `ToListAsync()` | `to_list()` and `to_list_async()`. | The same for all operations. |
| `First()`, `Count()` and `Sum()` run at once. | `first()`, `count()` and `sum(...)` build a query. Run it with `execute()`, or use `first_async()` and the like. | So they can also be a subquery or a part of a batch. |
| `SaveChanges` finds out what changed. | Call `update(&entity)` first. It looks into the navigations too. | Your code owns the entity, and Rust lets nothing else look into it. |
| A context returns the same object for the same row. | Each query returns entities of its own. | Two owners of one object would need a lock or a counter around every entity. |
| Failures are exceptions. | Every operation returns a `Result` with a `QueryError`. | Rust has no exceptions. See [Errors](#errors). |
| `null` | `None`. A field that is no `Option` is `NOT NULL`. | Rust has no `null`. |
| An anonymous type | A tuple of up to eight values. | Rust has no anonymous types. |
| A table is named after its `DbSet` property. | It is named after the struct, `user` for `User`, unless `#[entity(table = "users")]` says otherwise. | The entity knows its table, also without a context. |

In the tables below, the C# column leaves out `await`, and the Rust column leaves out `query!(...)`, `.await` and `?`. Put `query!(...)` around every chain that contains a closure.

## Context and connection

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `class AppDb : DbContext`, `DbSet<User> Users` | `#[derive(DbContext)] struct AppDb`, `user: Table<User, S>` | `S` is the source: the type says whether the context is blocking or async. |
| `UseSqlite("Data Source=app.db")` | `SharedConnection::open("app.db")` or `SharedConnection::connect("sqlite:app.db")` | The first is blocking, the second async. Both create the file if it is missing. |
| `UseSqlServer("Server=...;Database=...")` | `SharedConnection::connect_sqlserver("Server=...;Database=...")`, `BlockingConnection::open_sqlserver(...)` | The connection string of ADO.NET. Its pool is one that you make: `SqlServerPool::new(...)`. |
| `AddDbContextPool<AppDb>(...)`, a context for each request | `AppDb::new(SharedConnection::acquire(&pool))` | There is no dependency injection: create the context where the request starts. The connection returns to the pool when the context is dropped. |
| `db.ChangeTracker.QueryTrackingBehavior = QueryTrackingBehavior.NoTracking` | `AppDb::new(pool)`, with `Table<User, SqlitePool>` | For contexts that mostly read: their queries run at the same time, each on a connection of the pool. They have no tracking, no `save_changes` and no transactions. |
| A constructor parameter, such as a tenant | `#[db_context(parameter)]` on a field | `new` takes the value after the source. |
| Two operations at once on one context throw | They wait for each other | A `SharedConnection` runs one operation at a time. |

## Queries

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Users.Where(u => u.Age >= 18)` | `db.user.where_(\|u\| u.age >= 18)` | `where` is a keyword in Rust. |
| `db.Users.Select(u => new { u.Id, u.Name })` | `db.user.select(\|u\| (u.id, u.name))` | A tuple instead of an anonymous type. |
| `db.Users.OrderBy(u => u.Age).ThenByDescending(u => u.Name)` | `db.user.order_by(\|u\| u.age).then_by_descending(\|u\| u.name)` | The same. |
| `db.Users.OrderBy(u => u.Id).Skip(10).Take(5)` | `db.user.order_by(\|u\| u.id).skip(10).take(5)` | The same. |
| `db.Users.Select(u => u.Age).Distinct()` | `db.user.select(\|u\| u.age).distinct()` | The same. |
| `a.Union(b)`, `Concat`, `Intersect`, `Except` | `a.union(&b)`, `concat`, `intersect`, `except` | The same. |
| `db.Users.Join(db.Orders, u => u.Id, o => o.UserId, (u, o) => new { u.Name, o.Total })` | `db.user.join(&db.order, \|u\| u.id, \|o\| o.user_id).select(\|(u, o)\| (u.name, o.total))` | The closures after a join get both tables as a tuple. The key is one value: for several, use `select_many` and `where_`. |
| `LeftJoin`, `RightJoin` (.NET 10) | `db.user.left_join(&db.order, \|u\| u.id, \|o\| o.user_id)`, `right_join` | The side that may be missing is an `Option`. |
| `db.Users.SelectMany(u => db.Orders, (u, o) => new { u, o })` | `db.user.select_many(&db.order)` | A `CROSS JOIN`. |
| `db.Users.GroupBy(u => u.Age).Where(g => g.Count() > 1).Select(g => new { g.Key, Last = g.Max(u => u.Name) })` | `db.user.group_by(\|u\| u.age).where_(\|g\| g.count() > 1).select(\|g\| (g.key(), g.max(\|u\| u.name)))` | A group has its key and aggregates, not its rows, since SQL returns one row for each group. |
| `db.Users.Find(1)` | `db.user.find(1).execute()`, `db.user.find_async(1)` | It always asks the database. Entity Framework returns an entity that it tracks without asking. |
| `First`, `Single`, `ElementAt` and their `OrDefault` forms | `db.user.first().execute()`, `db.user.first_or_default_async()` | The `or_default` forms return an `Option`, also for a number, where C# returns 0. |
| `db.Users.OrderBy(u => u.Age).Last()` | `db.user.order_by(\|u\| u.age).last().execute()` | Without `order_by`, `last` does not compile. In Entity Framework, it throws. |
| `db.Users.Count()`, `db.Users.Any(u => u.Age > 60)`, `db.Users.All(u => u.Age > 17)` | `db.user.count_async()`, `db.user.where_(\|u\| u.age > 60).any_async()`, `db.user.all_async(\|u\| u.age > 17)` | `where_` takes the condition of `Any` and `Count`. |
| `db.Orders.Sum(o => o.Total)`, `Min`, `Max`, `Average` | `db.order.sum_async(\|o\| o.total)`, `db.order.max_async(\|o\| o.total)` | `min`, `max` and `average` of no rows are `None`, where C# throws. An average is an `f64`. |
| `await foreach (var u in db.Users.AsAsyncEnumerable())` | `db.user.as_stream()` | A `Stream`, read with `StreamExt` of the crate `futures`. The connection is busy until it ends. |
| `foreach (var u in db.Users)` | `db.user.for_each(\|user\| println!("{}", user.name))` | A closure instead of a loop, so that the connection is free again after it. |
| `db.Users.ToQueryString()` | `db.user.to_sql(&Sqlite)` | The text and its parameters, also for `Postgres`, `MySql` and `SqlServer`. |

A query also runs without a context: `User::query()` starts it, and `to_list_on(&connection)` or `to_list_on_async(&pool)` runs it on a connection that you pass.

### In a closure

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `u.Email == null`, `u.Email != "a"` | `u.email == None`, `u.email != Some("a")` | The result is that of C#: users without an email are different from `"a"`. SQL alone would leave them out, so the crate adds the check for `NULL`, as Entity Framework does. |
| `u.Email ?? "none"` | `u.email.unwrap_or("none")` | The Rust name. |
| `ids.Contains(u.Id)` | `ids.contains(&u.id)` | The same. |
| `u.Name.StartsWith("E")`, `EndsWith` | `u.name.starts_with("E")`, `ends_with` | On SQLite, they ignore the case of the letters A to Z, as in Entity Framework. With a column, as in `u.name.starts_with(u.code)`, they do not, as there. |
| `u.Name.Contains("eve")` | `u.name.contains("eve")` | The same. It tells upper and lower case apart. |
| `u.Name + "!"` | `u.name + "!"` | The same. |
| `u.Email + "!"` | `u.email + Some("!")` | Both sides have the same type. A missing text is empty, as in C#. |
| `u.Name.ToLower()`, `Trim()`, `Replace("a", "b")`, `Length` | `u.name.to_lowercase()`, `trim()`, `replace("a", "b")`, `len()` | The Rust names. `len()` counts characters here, and bytes elsewhere in Rust. |
| `EF.Functions.Like(u.Name, "E%")`, `u.Name.Substring(0, 3)` | `functions::like(u.name, "E%")`, `functions::substring(u.name, 0, 3)` | Functions of `linqrs::query::functions`, as Rust has no such methods. |
| `u.Age >= 18 ? "adult" : "child"` | `if u.age >= 18 { "adult" } else { "child" }` | The same, as `CASE`. |
| `p.CreatedAt.Year`, `Day`, `Hour`, `DayOfYear` | `p.created_at.year()`, `day()`, `hour()`, `ordinal()` | The names of the crate `time`. A `Time` and an `OffsetDateTime` have them too, which Entity Framework cannot translate on SQLite. |
| `p.CreatedAt.Month == 3`, `p.CreatedAt.DayOfWeek == DayOfWeek.Sunday` | `p.created_at.month() == Month::March`, `p.created_at.weekday() == Weekday::Sunday` | The enums `Month` and `Weekday` of the crate `time`. `p.created_at.month() as i32` is the number. |
| `p.CreatedAt.Date`, `p.CreatedAt.TimeOfDay`, `Millisecond` | `p.created_at.date()`, `p.created_at.time()`, `millisecond()` | A `Date` and a `Time`. They are exact, where Entity Framework rounds the time to milliseconds on SQLite. |
| `p.CreatedAt.AddDays(7) > now`, `p.CreatedAt.AddDays(p.TrialDays)` | `p.created_at + Duration::days(7) > now`, `p.created_at + Duration::days(p.trial_days)` | The operators of the crate `time`, exact to 100 nanoseconds. Entity Framework rounds to milliseconds on SQLite. |
| `p.CreatedAt.AddMonths(1)`, `AddYears(1)` | `functions::add_months(p.created_at, 1)`, `functions::add_years(p.created_at, 1)` | The crate `time` has no such method. January 31 becomes February 29, as in .NET, and March 2 in Entity Framework on SQLite. |
| `p.Ended - p.Started > TimeSpan.FromHours(2)` | `p.ended - p.started > Duration::hours(2)` | Entity Framework cannot translate it on SQLite. |
| `p.SentAt.Value.Year` | `p.sent_at.unwrap().year()` | `NULL` without a value, and no panic. |
| `(double)u.Age`, `Math.Abs(u.Age)` | `u.age as f64`, `u.age.abs()` | Also `round`, `floor`, `ceil`, `trunc`, `sqrt`, `powi`, `powf`, `exp`, `ln`, `log10`, `signum` and the trigonometric functions. |
| `Math.Max(u.Age, 18)`, `EF.Functions.Greatest(...)` | `u.age.max(18)`, `min` | Methods of the value, as in Rust, also for dates and durations. |
| `u.Name.IndexOf("a")` | `u.name.find("a")` | An `Option` instead of -1, counted in characters. |
| `string.Join(", ", g.Select(u => u.Name))` | `g.join_text(\|u\| u.name, ", ")` | A method of the group. |

### Subqueries

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Users.Where(u => db.Orders.Any(o => o.UserId == u.Id))` | `db.user.where_(\|u\| db.order.where_(\|o\| o.user_id == u.id).any())` | The same, as `EXISTS`. |
| `db.Users.Select(u => new { u.Name, Orders = db.Orders.Count(o => o.UserId == u.Id) })` | `db.user.select(\|u\| (u.name, db.order.where_(\|o\| o.user_id == u.id).count()))` | The same. |
| `db.Users.Where(u => db.Orders.Select(o => o.UserId).Contains(u.Id))` | `db.user.where_(\|u\| db.order.select(\|o\| o.user_id).contains(&u.id))` | The same, as `IN`. |

A subquery returns one value. For a list of rows, load [related entities](#related-entities). Entities with [navigations](#navigations-in-closures) need no subquery for theirs.

## Related entities

```rust
#[derive(Entity)]
#[entity(table = "authors")]
struct Author {
    id: i64,
    name: String,
}

#[derive(Entity)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    name: String,
    #[entity(foreign_key = Author)]
    owner_id: i64,
    #[entity(auto_include)]
    owner: Author,             // always loaded
    posts: Vec<Post>,          // loaded by include(|b| b.posts)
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
    author: Option<Author>,    // loaded by include(|p| p.author)
}
```

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Blogs.Include(b => b.Posts)` | `db.blog.include(\|b\| b.posts)` | The foreign key must be declared, on either of the two entities. Without one, use a join. |
| `db.Blogs.Include(b => b.Posts).ThenInclude(p => p.Author)` | `db.blog.include(\|b\| b.posts).then_include(\|p\| p.author)` | The same. |
| `db.Blogs.Include(b => b.Posts.Where(p => p.Stars > 3).OrderBy(p => p.Id).Take(5))` | `db.blog.include(\|b\| b.posts.where_(\|p\| p.stars > 3).order_by(\|p\| p.id).take(5))` | The same: five posts of each blog. |
| `Author? Author` | `author: Option<Author>` | `None` without `include`. |
| `Navigation(b => b.Owner).AutoInclude()` | `#[entity(auto_include)] owner: Author` | A field that is no `Option` always needs a value, so every query that returns the entity joins it. Without `#[entity(auto_include)]`, the derive warns about that. |
| `[ForeignKey("AuthorId")]`, `[InverseProperty("Author")]` | `#[entity(navigation = author_id)]` | Needed only when several foreign keys lead to the same entity. |
| `HasMany(p => p.Tags).WithMany(t => t.Posts)` | `#[entity(many_to_many)] tags: Vec<Tag>` | The table between is `post_tag` with `post_id` and `tag_id`. `many_to_many(table = "PostTag", key = "PostsId", related = "TagsId")` has the names of Entity Framework. With more columns, declare an entity for it. |
| `post.Tags.Add(tag)`, `post.Tags.Remove(tag)` | `post.tags.push(tag)`, `post.tags.remove(0)`, then `db.post.update(&post)` | The same rows between are written. |
| One SQL query, or `AsSplitQuery()` | Always one query for each navigation | No row is sent twice. In a transaction, all of them see the same state of the database. |

Without `include`, a `Vec` is empty, as in Entity Framework. It does not tell whether there are posts.

### Loading them later

```rust
let mut blog = db.blog.find_async(1).await?.unwrap();
db.blog.entry(&mut blog).collection(|b| b.posts).load_async().await?;              // blog.posts
db.post.entries(&mut blog.posts).reference(|p| p.author).load_async().await?;      // the author of each post
```

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Blogs.Entry(blog).Collection(b => b.Posts).Load()` | `db.blog.entry(&mut blog).collection(\|b\| b.posts).load()`, `db.blog.entry(&mut blog).collection(\|b\| b.posts).load_async()` | The posts go into `blog.posts`, so the blog is passed with `&mut`. As in Entity Framework, what is in the list stays, and the others follow it. |
| `db.Posts.Entry(post).Reference(p => p.Author).Load()` | `db.post.entry(&mut post).reference(\|p\| p.author).load()` | The same, also after `post.author_id` has changed: then the other author comes. |
| `Collection(b => b.Posts).Query().Where(p => p.Stars > 3).Load()` | `db.blog.entry(&mut blog).collection(\|b\| b.posts.where_(\|p\| p.stars > 3)).load()` | The operators are in the closure, as for `include`. |
| `Collection(b => b.Posts).Query().Count()` | `db.blog.entry(&mut blog).collection(\|b\| b.posts).query().count_async()` | The same. |
| `Collection(b => b.Posts).IsLoaded` | `db.blog.entry(&mut blog).collection(\|b\| b.posts).is_loaded()` | The same. `load` runs no query then, also after a filtered `include`. To read the list once more, assign `Vec::new()` first. |
| `foreach (var post in posts) db.Entry(post).Reference(p => p.Author).Load();` | `db.post.entries(&mut posts).reference(\|p\| p.author).load()` | One query for all posts, and not one for each. |
| `Load()` twice for an entity that is not tracked | The same | No post comes twice, as it does in Entity Framework. |
| `db.Entry(newPost).Reference(p => p.Author).Load()`, then `db.Add(newPost)` | `db.post.entry(&mut new_post).reference(\|p\| p.author).load()`, then `db.post.add(&new_post)` | The author is not added again. In Entity Framework, it is when the post was not tracked. |
| `blog.Posts = newPosts` after `Load()` | `db.post.remove_range(&blog.posts)`, then `blog.posts = new_posts` | After `load`, another list only adds: the blog may be a clone from before, which has no posts. After `include`, the old posts are deleted, as in Entity Framework. |

### Navigations in closures

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Blogs.Where(b => b.Owner.Name == "Ann")` | `db.blog.where_(\|b\| b.owner.name == "Ann")` | The same, as `INNER JOIN`. |
| `db.Posts.Where(p => p.Author.Name != "Ann")` | `db.post.where_(\|p\| p.author.name != "Ann")` | The same, as `LEFT JOIN`. Posts without an author are found, too. |
| `db.Posts.Where(p => p.Author == null)` | `db.post.where_(\|p\| p.author == None)` | The same. |
| `db.Posts.Select(p => p.Author.Name)` | `db.post.select(\|p\| Some(p.author.name))` | A `String` cannot be missing in Rust. Without `Some`, a post without an author is an error. |
| `db.Blogs.OrderBy(b => b.Owner.Name)` | `db.blog.order_by(\|b\| b.owner.name)` | The same, as in `group_by`, `sum` and every other closure. |
| `db.Blogs.Where(b => b.Posts.Any(p => p.Stars > 3))` | `db.blog.where_(\|b\| b.posts.where_(\|p\| p.stars > 3).any())` | `any` has no condition of its own, as Rust has no overloads. The SQL is the same, `EXISTS`. |
| `db.Blogs.Select(b => new { b.Name, Posts = b.Posts.Count() })` | `db.blog.select(\|b\| (b.name, b.posts.count()))` | The same. |
| `db.Blogs.Where(b => b.Posts.Select(p => p.AuthorId).Contains(1))` | `db.blog.where_(\|b\| b.posts.select(\|p\| p.author_id).contains(&Some(1)))` | Both sides have the same type. |
| `db.Blogs.Select(b => new { b.Name, b.Posts })` | `db.blog.include(\|b\| b.posts)` | A closure returns values and no lists. |
| `db.Posts.Where(p => p.Author.Name == "Ann").ExecuteDelete()` | `db.post.where_(\|p\| p.author.name == "Ann").execute_delete()` | The same. |

## Saving

A context on a `SharedConnection` tracks the entities that its queries return.

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Users.Add(user)`, `AddRange` | `db.user.add(&user)`, `add_range` | The change waits for `save_changes`, as in Entity Framework. |
| `user.Id` after `SaveChanges` | `added.key()` or `added.assign_key(&mut user)`, where `let added = db.user.add(&user)` | `add` only borrows the entity, so the key does not appear in it by itself. |
| `user.Age++` | `user.age += 1; db.user.update(&user)` | `update` compares the entity with the values that were loaded. Only the changed columns are written, as in Entity Framework. |
| `db.Users.Update(user)` for an entity that is not tracked | `db.user.update(&user)` | The same: all columns are written. |
| `db.Users.Remove(user)` | `db.user.remove(&user)` | The same. |
| `db.SaveChanges()` | `db.save_changes()`, `db.save_changes_async()` | All changes or none. Rows are written in the order that foreign keys and unique indexes need, as in Entity Framework. |
| New rows are sent together | On a server, up to 512 rows of one table go in one `INSERT` | Updates and deletes are sent one by one, since the drivers cannot send several statements with values at once. SQLite runs in the process, so there is nothing to save. |
| `db.Users.AsNoTracking()` | `db.user.as_no_tracking()` | The same. |
| `db.Entry(user).Reload()` | `db.user.reload(&mut user)`, `db.user.reload_async(&mut user)` | It returns `false` when the row is gone. |
| `db.Entry(user).State = EntityState.Detached` | `db.user.detach(&user)` | The same. |
| `db.ChangeTracker.Clear()`, `HasChanges()` | `db.source().discard_changes()`, `db.source().has_changes()` | They belong to the connection, which all tables share. |
| `[ConcurrencyCheck]`, `[Timestamp]` | `#[entity(concurrency_token)]`, `#[entity(row_version)]` | A row version is an integer that each update raises by one, since SQLite has no type for it. |
| `DbUpdateConcurrencyException` | `QueryError::RowNotFound` | Nothing is written. `reload` the entity, change it again and save. |

### Saving related entities

`add` goes through the navigations of the entity, as `Add` does:

```rust
let first = Post { id: 0, title: "First".into(), stars: 5, blog_id: 0, author_id: None, author: None };
let owner = Author { id: 0, name: "Eve".into() };
let mut blog = Blog { id: 0, name: "Rust".into(), owner_id: 0, owner, posts: vec![first] };

let added = db.blog.add(&blog);    // the author, the blog and the post
db.save_changes_async().await?;
added.assign_key(&mut blog);       // every id and every foreign key
```

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Blogs.Add(blog)`, with new entities in `blog.Owner` and `blog.Posts` | `db.blog.add(&blog)` | The same: all of them are added, and those that the context knows are not. |
| `new Post { AuthorId = 1, Author = author }` | `Post { author_id: Some(1), author: Some(author), .. }` | The same for a new post: the author counts, and not the `1`. |
| A related entity with a key that the context does not track | The same | It is new, as in Entity Framework, so the save fails when its row exists. Load it, or set only the foreign key. |
| `post.Id` of `blog.Posts` after `SaveChanges` | `added.assign_key(&mut blog)` | It writes the keys into all entities that were added with the blog. |
| One new author in two posts | `db.author.add(&author).temporary_key()` as the `author_id` of both | A value has one owner in Rust, and two equal values are two authors. |
| `db.Blogs.Remove(blog)` before the blog is saved | `db.blog.remove(&blog)`, with `blog.id = added.temporary_key()` | All that was added with the blog is taken back too. Entity Framework keeps a new owner, which your code can still reach there. |

`update` goes through the navigations of an entity that is saved already, as `SaveChanges` does:

```rust
let mut blog = query!(db.blog.include(|b| b.posts)).first().execute_async().await?;
blog.posts.remove(1);
blog.posts[0].title = "Changed".into();
blog.posts.push(Post { id: 0, title: "New".into(), stars: 0, blog_id: 0, author_id: None, author: None });

let updated = db.blog.update(&blog);    // one post changes, one is new, and one is deleted
db.save_changes_async().await?;
updated.assign_key(&mut blog);          // the id and the blog_id of the new post
```

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `blog.Posts.Add(post)`, `blog.Posts[0].Stars++` | The same on `blog.posts`, then `db.blog.update(&blog)` | The same rows are written, on every level. |
| `other.Posts.Add(post)` | `other.posts.push(blog.posts.remove(0))`, then `db.blog.update_range([&blog, &other])` | The same: the post moves. The blog that it leaves is passed too, so that the context sees when the post comes back. |
| `post.Author = author` or `post.AuthorId = 2` | `post.author = Some(author)` or `post.author_id = Some(2)` | The one that has changed counts. When both have, the author does. As in Entity Framework, it is no change to put the author there whose key the post has already, when the context knows that. |
| `author.Name = "Ann"`, then `post.Author = author` | Also `db.author.update(&author)` | An author from elsewhere only gives its key, since an old copy, or one with nothing but the key, must not overwrite the row. |
| `post.Author = null` | `post.author = None; post.author_id = None` | A `None` may only not have been loaded, so it changes nothing by itself. |
| `blog.Posts.Remove(post)`, `blog.Posts.Clear()` | `blog.posts.remove(0)`, `blog.posts.clear()`, then `db.blog.update(&blog)` | The same: the post is deleted, or its foreign key becomes `NULL` when it is an `Option`. |
| `blog.Posts = new List<Post>()` | `blog.posts.clear()` | `Vec::new()` deletes nothing, as the posts may only not have been loaded. A `Vec` without memory looks the same then. |
| `db.Posts.Where(p => p.BlogId == 1).Load()`, which fills `blog.Posts` | [`load`](#loading-them-later) for `blog.posts` | A query does not reach the entities that you have. Only a list that a query loaded into the blog, or that was added with it, tells what you have taken out. One that you fill yourself only adds. |
| `blog.Posts.Remove(post)` for a required key with `DeleteBehavior.Restrict` | The same on `blog.posts` | Entity Framework throws an `InvalidOperationException`, and `save_changes` returns `QueryError::Severed`. |
| `author.Posts.Remove(post)`, then `post.AuthorId` is `null` | `post.author_id = None` for what you have of the post | The row gets the `NULL`. The context cannot reach your `post`, and its old key counts when you pass it to `update`. |
| `db.Blogs.Update(blog)` for a graph that is not tracked, such as one from a client | `db.blog.update(&blog)` | The same for the blog and its posts: those with a key are updated, the others added. An author only gives its key. |
| One instance for each row | A graph has copies | Each is compared with what it was, so an old copy takes nothing back that another one has saved, and takes out no entity of another one. The context knows the copies by the lists that a query has returned, by what is in them, and by where they are in memory. When it cannot tell which one it is given, it deletes nothing. A row version makes that certain, and `discard_changes` forgets old ones. |
| One instance for each new entity | `update` again before the save: the context finds out which new post each one is | They have no keys yet. What is in them and their order in the list tell, so that as little as possible has changed. |
| New keys appear in the entities | `updated.assign_key(&mut blog)` before the next `update` | Without its key, a saved post looks new. The next save says so with `QueryError::KeyNotAssigned`, and adds nothing twice. |

The database generates a key that is a single integer, when it is `0`. `[Key]` is `#[entity(key)]`, and without it the key is the field `id`, or `user_id` for a `User`. Entity Framework also generates `Guid` keys: here, set one yourself, with `Uuid::new_v4()`.

## Transactions and batches

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `using var tx = db.Database.BeginTransaction()` | `let tx = db.begin_transaction()`, `db.begin_transaction_async()` | It covers all tables of the context. |
| `tx.Commit()`, `tx.Rollback()` | `tx.commit()`, `tx.rollback()`, `commit_async()`, `rollback_async()` | A transaction that is dropped without a commit is rolled back, as a disposed one is. |
| `tx.CreateSavepoint("a")`, `tx.RollbackToSavepoint("a")`, `tx.ReleaseSavepoint("a")` | `tx.create_savepoint("a")`, `tx.rollback_to_savepoint("a")`, `tx.release_savepoint("a")`, `_async` | After the rollback, `update` writes an entity again whose save was taken back. Entity Framework takes it for saved. |
| `BeginTransaction(deferred: true)` of `SqliteConnection` | `db.source().begin_deferred_transaction()` | It takes the write lock only when it first writes. |
| `CancellationToken` | Drop the future, for example with a timeout | What the operation had begun is rolled back on the next use of the connection. Its changes stay queued. |
| Several queries in a transaction, to read one state of the database | `db.source().batch((db.user.count(), db.order.count()))`, `batch_async` | One call for a tuple of up to eight queries, or a `Vec`. It adds consistency, not speed: SQLite runs inside your program, so there are no round trips to save. |

## Locks, retries and compiled queries

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `SetCommandTimeout(5)` | `db.source().set_command_timeout(Duration::from_secs(5))`, `set_command_timeout_async` | The same: how long a statement waits for a lock, 30 seconds on a connection from `open` or `connect`. |
| `EnableRetryOnFailure()`, `CreateExecutionStrategy().Execute(...)` | `ExecutionStrategy::retry_on_failure().execute(\|\| ...)`, `execute_async` | Entity Framework has none for SQLite. The waits are the same as for SQL Server. |
| `EF.CompileQuery((Db db, int age) => ...)` | `CompiledQuery::new(\|(age,): (Param<i32>,)\| query!(...))`, then `to_list(&db, (18,))` | It starts from `User::query()`, without the query filters of a context. It saves only microseconds, as the closure is compiled anyway. |

## Logging and interceptors

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `LogTo(Console.WriteLine)`, `EnableSensitiveDataLogging()` | `db.source().log_to(\|line\| println!("{line}"))`, `log_to_with_values` | They belong to the connection. |
| `TagWith("Report")`, `TagWithCallSite()` | `tag_with("Report")`, `tag_with_call_site()` | A tag counts once, wherever it is in the query. `translate(&SeaQuery)` leaves tags out. |
| `AddInterceptors(...)`, `DbCommandInterceptor`, `SaveChangesInterceptor` | `db.source().add_interceptor(...)`, one trait `Interceptor` | It may change a statement, refuse it, and change what a save writes. |
| `entry.Property("ChangedAt").CurrentValue = now` in `SavingChanges` | `change.set("changed_at", now)` | The row gets it, and the entity in your code does not, since the context cannot reach that. |
| `entry.State = EntityState.Modified` for a soft delete | `change.update_instead("is_deleted", true)` | The same row is written. |

## Bulk updates and deletes

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Users.Where(u => u.Age < 18).ExecuteDelete()` | `db.user.where_(\|u\| u.age < 18).execute_delete()` | The same: it runs at once and returns the number of rows. |
| `ExecuteUpdate(s => s.SetProperty(u => u.Age, u => u.Age + 1))` | `db.user.execute_update(\|u\| u.age.set(u.age + 1))` | `set` belongs to the column. |
| `ExecuteUpdate(s => s.SetProperty(...).SetProperty(...))` | `db.user.execute_update(\|u\| (u.age.set(0), u.email.set(None)))` | A tuple of up to eight, or a `vec!`. |
| `ExecuteUpdate(s => { if (reset) s.SetProperty(u => u.Email, (string?)null); })` (EF Core 10) | `db.user.execute_update(\|u, s\| { if reset { s.set(u.email, None); } })` | When nothing is set, the result is `QueryError::NothingToUpdate`, and no SQL runs. |

All of them have an `_async` form. The context does not see such a change: `reload` the entities that it loaded before.

## Query filters

A context declares its filters in `on_model_creating`, which `new` calls:

```rust
use linqrs::query::OnModelCreating;

impl OnModelCreating for AppDb {
    fn on_model_creating(&mut self) {
        query!(self.post.has_query_filter("SoftDeletion", |p| !p.is_deleted));
    }
}
```

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `HasQueryFilter("SoftDeletion", p => !p.IsDeleted)` (EF Core 10) | `self.post.has_query_filter("SoftDeletion", \|p\| !p.is_deleted)` | A filter always has a name, so that a query can leave out one of several. |
| A filter that reads `this.tenantId` for each query | A filter keeps the value that it was given with | The closure becomes SQL when the filter is declared. Call `db.on_model_creating()` after the value has changed. |
| `db.Posts.IgnoreQueryFilters()` | `db.post.ignore_query_filters()` | It is about the tables that the query reads so far, so a table that is joined later keeps its filters. |
| `db.Posts.IgnoreQueryFilters(["SoftDeletion"])` (EF Core 10) | `db.post.ignore_query_filters_named(["SoftDeletion"])` | A name of its own, as Rust has no overloads. |

The filters also apply to subqueries, joins, includes and bulk changes. A filter belongs to the table of the context, so `Post::query()` has none.

## SQL by hand

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Users.FromSql($"SELECT * FROM users WHERE name = {name}")` | `db.user.from_sql(sql!("SELECT * FROM users WHERE name = {name}"))` | The same: `{name}` becomes a parameter, never text of the SQL. Entities are tracked, and operators can follow. |
| `db.Database.SqlQuery<int>($"SELECT age FROM users")` | `db.sql_query::<i32>(sql!("SELECT age FROM users"))` | Also for tuples and structs with `#[derive(Entity)]`. |
| `db.Database.ExecuteSql($"DELETE FROM users WHERE age > {limit}")` | `db.execute_sql(sql!("DELETE FROM users WHERE age > {limit}"))`, `execute_sql_async` | The same. |
| `FromSqlRaw(text)` | `db.user.from_sql(RawSql::trusted(text))` | The name says what the text has to be: never put what a user typed into it. |

## Tables and migrations

| Entity Framework | linqrs | Difference and reason |
| --- | --- | --- |
| `db.Database.EnsureCreated()` | `db.ensure_created()`, `db.ensure_created_async()` | It creates each table that is missing. Entity Framework does nothing when the database has any table. |
| `db.Database.EnsureDeleted()` | `db.ensure_deleted()`, `db.ensure_deleted_async()` | It drops all tables and views. Entity Framework deletes the file, which an open connection does not allow here. |
| `UseSeeding(...)`, `UseAsyncSeeding(...)` | `#[db_context(use_seeding(seed))]`, `use_async_seeding` | On the context. The function only gets the context, and not whether something was created. |
| `db.Database.Migrate()` | `db.migrate(MIGRATIONS)`, `db.migrate_async(MIGRATIONS)` | A migration is SQL, in a file or in the program. |
| `dotnet ef migrations add AddStars` | `cargo linqrs migrations add add_stars` | It writes an SQL file and not C#. Also `remove`, `list`, `script` and `has-pending-model-changes`. |
| `dotnet ef database update` | `cargo linqrs database update` | Also `database update add_stars` and `database update 0`, forward or back. The way back is a file `....down.sql` beside the migration. |
| `Migrator.Migrate("AddStars")` | `db.migrate_to(MIGRATIONS, "add_stars")`, `migrate_to_async` | On the context. |
| `dotnet ef dbcontext scaffold "..." Npgsql...` | `cargo linqrs dbcontext scaffold postgres://...` | It writes one file, with attributes on the structs. The URL tells the database. `--schema` and `--table` choose tables, as there. |
| `db.Database.HasPendingModelChanges()` | `AppDb::has_pending_model_changes(MIGRATIONS)` | It compares with what the migrations make in a database in memory, so there is no model snapshot, and SQL written by hand counts. For the databases on a server, comments in the migrations are the snapshot. |
| A renamed property | `--rename blogs.title=name` | Entity Framework guesses that it is a rename. Here you say so, since a wrong guess puts the values into another column. |
| A migration that loses data has a warning | It needs `--allow-data-loss` | So that no table is dropped by accident. |
| `ToTable("orders", "sales")`, `EnsureSchema("sales")` | `#[entity(table = "orders", schema = "sales")]` | For PostgreSQL and SQL Server. SQLite leaves it out in both. MySQL leaves it out here, while Pomelo refuses it unless told otherwise. `--rename orders=sales.orders` moves a table, like `RenameTable(..., newSchema: "sales")`. |
| `HasNoKey().ToView("writer_pages")` | `#[entity(view = "writer_pages")]` | The view itself is SQL in a migration, as in Entity Framework. |
| `ExcludeFromMigrations()` | `#[db_context(exclude_from_migrations("audit"))]` | On the context. |
| `dotnet ef migrations script --idempotent` | `cargo linqrs migrations script --idempotent` | Each migration is one block with its record, which is taken back as a whole when it fails, except for changes of tables on MySQL. |
| `__EFMigrationsHistory` | `__linqrs_migrations` | The name is fixed. It also has a checksum: a migration that was changed after it was applied is an error here, and Entity Framework does not notice. `database update --accept-changes` accepts it. |
| `[Index(nameof(Name))]`, `HasIndex(...).IsUnique()` | `#[entity(index)]`, `#[entity(unique)]` | On a field, or on the struct for several fields: `#[entity(index(blog_id, descending(stars)))]`. |
| `HasOne<Blog>().WithMany().HasForeignKey(p => p.BlogId)` | `#[entity(foreign_key = Blog)]` | On the field. The type is checked when the program is compiled. |
| `HasForeignKey(c => c.CountryCode).HasPrincipalKey(c => c.Code)`, `HasAlternateKey(c => c.Code)` | `#[entity(foreign_key = Country, principal_key = code)]`, and `#[entity(unique)]` on `code` | The alternate key is a unique index and not a unique constraint, `IX_countries_code` and not `AK_countries_code`. Entity Framework refuses to change its value. Here it can change, and the database refuses that while a row refers to it. |
| `HasDefaultValue(3)`, `HasDefaultValueSql("...")`, `HasSentinel(-1)` | `#[entity(default = 3)]`, `default_sql = "..."`, `sentinel = -1` | `add` leaves the column out while the field has its `Default`, as Entity Framework does for `default(T)`. An empty text is "not set" too, where Entity Framework takes `null`. A key cannot have one. |
| `HasComputedColumnSql("price * 2", stored: true)` | `#[entity(computed = "price * 2", stored)]` | The column has the type of the field, so that decimals compare. |
| `HasCheckConstraint("CK_price", "price >= 0")` | `#[entity(check("CK_price", "price >= 0"))]`, or `check = "price >= 0"` on the field | The one of a field is named after the table and the column. |
| `product.Stars` after `SaveChanges` | `added.assign_key(&mut product)`, `updated.assign_key(&mut product)` | They write what the database has made into the entity, too. |
| `OnDelete(DeleteBehavior.SetNull)` | `on_delete = SetNull` beside `foreign_key` | Also `Cascade`, `Restrict` and `NoAction`, with the defaults of Entity Framework. There is no `ClientSetNull`, since a delete does not change the entities that you hold. |

```rust
use linqrs::query::Migration;

const MIGRATIONS: &[Migration] = &[
    Migration::new("20240301_create_users", "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
    Migration::new("20240302_add_email", "ALTER TABLE users ADD COLUMN email TEXT"),
];

let applied = db.migrate_async(MIGRATIONS).await?;    // only those that the database does not have yet
```

With generated migrations, the constant is `linqrs::migrations!("migrations")`, the SQL files of that folder. The [README](../README.md#generating-migrations) shows how to set it up.

Each migration runs in a transaction of its own. The names of keys, indexes and foreign keys are those of Entity Framework, such as `IX_posts_blog_id`. In a database without tables, `ensure_created` and `migrate` turn on write-ahead logging, as Entity Framework does.

## Column types

Values are stored as Entity Framework stores them, on SQLite as text where it has no type, and on a server with the types of [Npgsql](../README.md#postgresql), [Pomelo](../README.md#mysql) and the provider for [SQL Server](../README.md#sql-server), so an ASP.NET Core application and a Rust one can use the same database.

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `int`, `long`, `double`, `bool`, `string`, `byte[]` | `i32`, `i64`, `f64`, `bool`, `String`, `Vec<u8>` | The same. |
| `string?`, `int?` | `Option<String>`, `Option<i32>` | The same. |
| `DateTime`, `DateTimeOffset`, `DateOnly`, `TimeOnly` | `PlainDateTime` (`UtcDateTime` in UTC), `OffsetDateTime`, `Date`, `Time` | Feature `time`, a crate for dates, which the standard library does not have. |
| `TimeSpan` | `Duration` | Feature `time`. Durations also compare and sort in a query, which Entity Framework cannot do on SQLite. |
| `Guid` | `Uuid` | Feature `uuid`. |
| `decimal` | `Decimal` | Feature `rust_decimal`. Sums and comparisons are exact, also inside SQLite. |
| `enum`, stored as a number | `#[derive(DbEnum)]` on the enum | A number without a variant is an error, since a Rust enum cannot hold one. |
| `OwnsOne`, `ComplexProperty` | `#[entity(owned)]` on the field, `#[derive(Owned)]` on its struct | The columns are named `address_city`. A closure uses them as `o.address.city`. |
| Inheritance in one table, `OfType<Card>()` | An enum with `#[derive(Owned)]`, `matches!(o.payment, Payment::Card { .. })` | Rust has no inheritance: what all have in common is in the entity, and the rest in the variants. |
| `HasConversion<string>()` | `#[db_enum(text)]` on the enum | It applies to the enum in every column, not to one property. |
| `[Flags] enum`, `HasFlag` | `BitFlags<T>`, `contains` | Feature `enumflags2`, a crate for sets of flags, which Rust enums are not. |
| `List<string>`, `ComplexProperty(...).ToJson()` | `Json<Vec<String>>`, `Json<Details>` | Feature `json`. With `#[derive(JsonType)]` on `Details`, closures use what is in the document: `p.details.author.name`, `p.tags[0]`, `p.details.items.where_(\|i\| i.price > 9.5).any()` and `p.details.views.set(5)`. `update` writes the values that have changed, and a list as a whole. |
| `HasConversion(...)` with your own functions | `FromValue` and `SqlValue` for a type of your own | The conversion belongs to the type, not to one property. |
| `[Column("full_name", TypeName = "TEXT")]` | `#[entity(column = "full_name", sql_type = "TEXT")]` | The type is only used to create the column. |

## Errors

| Entity Framework | `QueryError` |
| --- | --- |
| `InvalidOperationException` of `First`, `Single`, `Last` or `ElementAt` without a row | `NoElements` |
| `InvalidOperationException` of `Single` with a second row | `MoreThanOneElement` |
| `DbUpdateConcurrencyException` | `RowNotFound` |
| A value that the property cannot hold, such as `NULL` in an `int` | `Conversion`, with the column, the type and the value |
| A temporary key that cannot be replaced | `TemporaryKey` |
| None, as the keys appear in the entities | `KeyNotAssigned`: call `assign_key` after a save, before you pass new entities to `update` again |
| None, as the values appear in the entities | `DefaultsNotAssigned`: call `assign_key` after a save of an entity with [defaults](../README.md#defaults-computed-columns-and-checks) whose key you set |
| `InvalidOperationException` for a relationship that has been severed | `Severed`: put the entity into another list, or `remove` it |
| `ExecuteUpdate` that sets nothing | `NothingToUpdate` |
| A migration that fails | `Migration`, with its id and the cause |
| A migration that `dotnet ef` warns about | `MigrationNotAdded`, which says what to tell `add_migration` |
| `SqliteException`, `DbUpdateException` | `Database`, with the error of the driver |

After a save fails, its changes stay queued. Correct the entity and pass it to `update` again, or drop its changes with `detach`.

## What is missing

The README has [the whole list](../README.md#what-is-not-there-yet), with what is only there in part and what has not been tried.

| Entity Framework | Instead |
| --- | --- |
| Oracle, Cosmos DB and other databases | `translate(&SeaQuery)`, and run the SQL with a driver. To add a database, implement `Dialect` and `Executor` or `AsyncExecutor`. |
| Lazy loading | `include`, or [`load`](#loading-them-later) where the code needs the related entities. A field cannot run a query in Rust. |
| `migrations bundle` | The program itself, which calls `migrate`, or `cargo linqrs database update`. |
| `HasData(...)` | [`use_seeding`](../README.md#seeding), or `INSERT` in a migration. |
| `OwnsMany(...)` | `Json<Vec<Item>>`, or an entity with a foreign key. |
| Table per type, table per concrete type, shadow properties | An entity for each table with a navigation, and fields of the entity itself. |

