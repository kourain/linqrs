//! Queries inside query closures, like `Where(b => db.Posts.Any(p => p.BlogId == b.Id))` in Entity
//! Framework.

use std::fmt::Debug;

use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{
    DataSource, DbContext, Entity, Executor, FromRow, MySql, OnModelCreating, Postgres, QuerySource, Queryable, RawSql, SeaQuery, SharedConnection, SqlQuery, Sqlite,
    Table, Value,
};
use linqrs::{Linq, expr, query, sql};
use sea_query::{MysqlQueryBuilder, PostgresQueryBuilder, SqliteQueryBuilder};

/// Blog 4 has no posts. Blog 2 has no owner, and blog 3 no rating.
const SCHEMA: &str = "
    CREATE TABLE blogs (id INTEGER PRIMARY KEY, name TEXT NOT NULL, owner TEXT, rating INTEGER, post_count INTEGER NOT NULL);
    CREATE TABLE posts (
        id INTEGER PRIMARY KEY, blog_id INTEGER NOT NULL, title TEXT NOT NULL, author TEXT, likes INTEGER NOT NULL, stars INTEGER,
        reply_to INTEGER, is_public INTEGER NOT NULL
    );
    CREATE TABLE tags (id INTEGER PRIMARY KEY, post_id INTEGER NOT NULL, name TEXT NOT NULL);
    INSERT INTO blogs VALUES (1, 'Rust', 'Anna', 5, 0), (2, 'SQL', NULL, 3, 0), (3, 'Go', 'Bob', NULL, 0), (4, 'Empty', 'Anna', 1, 0);
    INSERT INTO posts VALUES
        (1, 1, 'Traits', 'Anna', 10, 5, NULL, 1), (2, 1, 'Macros', 'Bob', 3, NULL, 1, 1), (3, 1, 'Async', NULL, 7, 4, 1, 0),
        (4, 2, 'Joins', NULL, 1, 2, NULL, 1), (5, 2, 'Indexes', 'Eve', 4, NULL, 4, 1), (6, 3, 'Channels', 'Bob', 0, 3, NULL, 0);
    INSERT INTO tags VALUES (1, 1, 'types'), (2, 1, 'language'), (3, 2, 'syntax'), (4, 4, 'types'), (5, 6, 'language');
";

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    name: String,
    owner: Option<String>,
    rating: Option<i64>,
    post_count: i64,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    blog_id: i64,
    title: String,
    author: Option<String>,
    likes: i64,
    stars: Option<i64>,
    reply_to: Option<i64>,
    is_public: bool,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tags")]
struct Tag {
    id: i64,
    post_id: i64,
    name: String,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    blog: Table<Blog, S>,
    post: Table<Post, S>,
    tag: Table<Tag, S>,
}

type Shared = SharedConnection<rusqlite::Connection>;

fn open() -> Db<Shared> {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    Db::new(SharedConnection::new(connection))
}

async fn open_async() -> Db<SharedConnection<SqliteConnection>> {
    let db = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.execute_sql_async(RawSql::trusted(SCHEMA)).await.unwrap();
    db
}

/// The rows that the query returns, after a check that the SQL of sea-query returns the same.
fn rows<E: QuerySource, T: FromRow + PartialEq + Debug, O>(query: &Queryable<E, T, O, Shared>) -> Vec<T> {
    let connection = query.source().lock();
    let text = query.translate(&SeaQuery).to_string(SqliteQueryBuilder);
    let built = query.to_sql(&Sqlite);
    let by_sea_query = connection.fetch(&SqlQuery { sql: text.clone(), params: Vec::new() }).unwrap_or_else(|error| panic!("{error}\n{text}"));
    assert_eq!(connection.fetch(&built).unwrap_or_else(|error| panic!("{error}\n{}", built.sql)), by_sea_query, "{}\n{text}", built.sql);
    drop(connection);
    query.to_list().unwrap()
}

/// The part of the SQL after the first `WHERE`.
fn condition(sql: &str) -> &str {
    sql.split_once(" WHERE ").map_or(sql, |(_, condition)| condition)
}

/// What a panic says.
fn panic_of<T>(run: impl FnOnce() -> T) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err().expect("a panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string)).unwrap()
}

// Quantifiers

#[test]
fn any_and_all_ask_for_rows() {
    let db = open();
    let with_posts = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).any()).order_by(|b| b.id).select(|b| b.id));
    let text = r#"SELECT "id" FROM "blogs" WHERE EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id") ORDER BY "id""#;
    assert_eq!(with_posts.to_sql(&Sqlite).sql, text);
    assert_eq!(with_posts.to_sql(&Postgres).sql, text);
    assert_eq!(with_posts.to_sql(&MySql).sql, text.replace('"', "`"));
    assert_eq!(rows(&with_posts), [1, 2, 3]);

    // Whether there are rows does not depend on their order.
    let ordered = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.title).any()).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(ordered.to_sql(&Sqlite).sql, text);

    let without = query!(db.blog.where_(|b| !db.post.where_(|p| p.blog_id == b.id).any()).select(|b| b.id));
    assert_eq!(condition(&without.to_sql(&Sqlite).sql), r#"NOT EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id")"#);
    assert_eq!(rows(&without), [4]);

    // `all` holds without a row, and `!` turns it into a search for a row again.
    let public = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).all(|p| p.is_public)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(
        condition(&public.to_sql(&Sqlite).sql),
        r#"NOT EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND NOT "t0"."is_public") ORDER BY "id""#
    );
    assert_eq!(rows(&public), [2, 4]);
    let hidden = query!(db.blog.where_(|b| !db.post.where_(|p| p.blog_id == b.id).all(|p| p.is_public)).order_by(|b| b.id).select(|b| b.id));
    assert!(condition(&hidden.to_sql(&Sqlite).sql).starts_with("EXISTS ("));
    assert_eq!(rows(&hidden), [1, 3]);
}

#[test]
fn whether_there_are_rows_is_compared_with_a_column() {
    let db = open();
    // `=` binds as tightly as `IN`, and tighter than `NOT`.
    let tagged = query!(db.post.where_(|p| p.is_public == db.tag.where_(|t| t.post_id == p.id).any()).order_by(|p| p.id).select(|p| p.id));
    assert!(condition(&tagged.to_sql(&Sqlite).sql).starts_with(r#""is_public" = EXISTS (SELECT 1 FROM "#), "{}", tagged.to_sql(&Sqlite).sql);
    assert_eq!(rows(&tagged), [1, 2, 3, 4]);
    let tagged = query!(db.post.where_(|p| p.is_public == db.tag.select(|t| t.post_id).contains(&p.id)).order_by(|p| p.id).select(|p| p.id));
    assert!(condition(&tagged.to_sql(&Sqlite).sql).starts_with(r#""is_public" = ("id" IN (SELECT "#), "{}", tagged.to_sql(&Sqlite).sql);
    assert_eq!(rows(&tagged), [1, 2, 3, 4]);
    let untagged = query!(db.post.where_(|p| p.is_public == db.tag.all(|t| t.post_id != p.id)).order_by(|p| p.id).select(|p| p.id));
    assert!(condition(&untagged.to_sql(&Sqlite).sql).starts_with(r#""is_public" = (NOT EXISTS (SELECT 1 FROM "#), "{}", untagged.to_sql(&Sqlite).sql);
    assert_eq!(rows(&untagged), [5, 6]);
}

#[test]
fn a_subquery_compares_missing_values_as_any_condition_does() {
    let db = open();
    // A post without an author is by somebody else than the owner, and so are all posts when there is no owner.
    let by_others = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id && p.author != b.owner).any()).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&by_others), [1, 2]);
    let by_owner = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id && p.author == b.owner).any()).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&by_owner), [1, 2, 3]);
    let only_by_owner = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).all(|p| p.author == b.owner)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&only_by_owner), [3, 4]);
    // The test of an outer column holds in the subquery.
    let owned = query!(db.blog.where_(|b| db.post.where_(|p| b.owner.is_some() && p.title != "x" && b.owner != Some("Bob")).any()).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(
        condition(&owned.to_sql(&Sqlite).sql),
        r#"EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "blogs"."owner" IS NOT NULL AND "t0"."title" <> ? AND "blogs"."owner" <> ?) ORDER BY "id""#
    );
    assert_eq!(rows(&owned), [1, 4]);
}

// One value

#[test]
fn a_count_or_an_aggregate_is_a_value() {
    let db = open();
    let counted = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).count() > 1).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(condition(&counted.to_sql(&Sqlite).sql), r#"(SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id") > ? ORDER BY "id""#);
    assert_eq!(rows(&counted), [1, 2]);

    let numbers = query!(db.blog.order_by(|b| b.id).select(|b| (
        b.id,
        db.post.where_(|p| p.blog_id == b.id).count(),
        db.post.where_(|p| p.blog_id == b.id).sum(|p| p.likes),
        db.post.where_(|p| p.blog_id == b.id).min(|p| p.likes),
        db.post.where_(|p| p.blog_id == b.id).max(|p| p.stars),
        db.post.where_(|p| p.blog_id == b.id).average(|p| p.likes),
    )));
    let text = numbers.to_sql(&Sqlite).sql;
    assert!(text.starts_with(r#"SELECT "id", (SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id"), (SELECT COALESCE(SUM("t1"."likes"), ?) FROM "posts" AS "t1" WHERE"#), "{text}");
    let found = rows(&numbers);
    // Without a post, the count and the sum are 0, and the others are missing.
    assert_eq!(found[0], (1, 3, 20, Some(3), Some(5), Some(20.0 / 3.0)));
    assert_eq!(found[1..], [(2, 2, 5, Some(1), Some(2), Some(2.5)), (3, 1, 0, Some(0), Some(3), Some(0.0)), (4, 0, 0, None, None, None)]);

    // A count and a sum are never `NULL`, so nothing asks whether they are.
    let other = query!(db.blog.where_(|b| b.post_count != db.post.where_(|p| p.blog_id == b.id).long_count()));
    assert!(!other.to_sql(&Sqlite).sql.contains("NULL"));
    let other = query!(db.blog.where_(|b| b.post_count != db.post.where_(|p| p.blog_id == b.id).sum(|p| p.likes)).order_by(|b| b.id).select(|b| b.id));
    assert!(!other.to_sql(&Sqlite).sql.contains("NULL"));
    assert_eq!(rows(&other), [1, 2]);
    let best = query!(db.blog.where_(|b| b.rating != db.post.where_(|p| p.blog_id == b.id).max(|p| p.stars)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&best), [2, 3, 4]);
    let same = query!(db.blog.where_(|b| b.rating == db.post.where_(|p| p.blog_id == b.id).max(|p| p.stars)).select(|b| b.id));
    assert_eq!(rows(&same), [1]);
}

#[test]
fn one_column_of_the_first_row_is_a_value() {
    let db = open();
    let titles = query!(db.blog.order_by(|b| b.id).select(|b| (b.id, db.post.where_(|p| p.blog_id == b.id).order_by_descending(|p| p.likes).select(|p| p.title).first_or_default())));
    assert_eq!(
        titles.to_sql(&Sqlite).sql,
        concat!(
            r#"SELECT "id", (SELECT "t0"."title" FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" ORDER BY "t0"."likes" DESC LIMIT 1) "#,
            r#"FROM "blogs" ORDER BY "id""#
        )
    );
    let some = |title: &str| Some(title.to_owned());
    assert_eq!(rows(&titles), [(1, some("Traits")), (2, some("Indexes")), (3, some("Channels")), (4, None)]);

    // `NULL` is both a missing row and the missing value of a row, as `null` is in C#.
    let authors = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.likes).select(|p| p.author).first_or_default()));
    assert_eq!(rows(&authors), [some("Bob"), None, some("Bob"), None]);
    let filled = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.title).max_by(|p| p.id).unwrap_or("-")));
    assert_eq!(rows(&filled), ["Async", "Indexes", "Channels", "-"]);
}

#[test]
fn every_operator_of_one_row_is_a_value() {
    let db = open();
    let ids = query!(db.blog.order_by(|b| b.id).select(|b| (
        db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.likes).select(|p| p.id).last_or_default(),
        db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.likes).select(|p| p.id).element_at_or_default(1),
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.id).min_by(|p| p.title),
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.id).max_by(|p| p.title),
        db.post.where_(|p| p.blog_id == b.id && p.stars == Some(3)).select(|p| p.id).single_or_default(),
    )));
    assert_eq!(rows(&ids), [(Some(1), Some(3), Some(3), Some(1), None), (Some(5), Some(5), Some(5), Some(4), None), (Some(6), None, Some(6), Some(6), Some(6)), (None, None, None, None, None)]);
    // SQL cannot say that there is no row, or a second one: the value is missing, or the first.
    let first = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.title).first() == "Traits").select(|b| b.id));
    assert_eq!(rows(&first), [1]);
    let single = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.id).single() < 5).order_by(|b| b.id).select(|b| b.id));
    assert!(single.to_sql(&Sqlite).sql.contains(r#"ORDER BY "t0"."id" LIMIT 1) < ?"#));
    assert_eq!(rows(&single), [1, 2]);
    let last = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.id).last() == 6).select(|b| b.id));
    assert_eq!(rows(&last), [3]);
    let second = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.id).element_at(1) == 5).select(|b| b.id));
    assert_eq!(rows(&second), [2]);
    // A value that is missing does not read as one that cannot be.
    let titles = query!(db.blog.select(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.title).first()));
    let error = titles.to_list().unwrap_err().to_string();
    assert!(error.starts_with("column 0: cannot read Null"), "{error}");
}

#[test]
fn a_subquery_takes_the_methods_of_its_value() {
    let db = open();
    let names = query!(db.blog.order_by(|b| b.id).select(|b| (
        db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.title).first_or_default().unwrap_or("nothing").to_uppercase(),
        db.post.where_(|p| p.blog_id == b.id).max(|p| p.stars).is_some(),
        db.post.where_(|p| p.blog_id == b.id).count() * 10 + 1,
        if db.post.where_(|p| p.blog_id == b.id).any() { b.name } else { "none" },
    )));
    let row = |title: &str, starred, count, name: &str| (title.to_owned(), starred, count, name.to_owned());
    assert_eq!(rows(&names), [row("TRAITS", true, 31, "Rust"), row("JOINS", true, 21, "SQL"), row("CHANNELS", true, 11, "Go"), row("NOTHING", false, 1, "none")]);
    let starts = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).select(|p| p.title).first().starts_with("J")).select(|b| b.id));
    assert_eq!(rows(&starts), [2]);
    // Text to look in, and text to look for.
    let within = query!(db.tag.where_(|t| db.post.where_(|p| p.id == 1).select(|p| p.title).first().to_lowercase().contains("rait") && t.id == 1).select(|t| t.id));
    assert_eq!(rows(&within), [1]);
    let part = query!(db.post.where_(|p| p.title.contains(db.tag.where_(|t| t.id == 9).select(|t| t.name).first_or_default().unwrap_or("cr"))).select(|p| p.id));
    assert_eq!(rows(&part), [2]);
    // The operand of a `CAST`, and of `CASE`.
    let share = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.blog_id == b.id).count() as f64 / 2.0));
    assert_eq!(rows(&share), [1.5, 1.0, 0.5, 0.0]);
}

// Contains

#[test]
fn contains_looks_among_the_rows_of_a_query() {
    let db = open();
    let with_posts = query!(db.blog.where_(|b| db.post.select(|p| p.blog_id).contains(&b.id)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(with_posts.to_sql(&Sqlite).sql, r#"SELECT "id" FROM "blogs" WHERE "id" IN (SELECT "t0"."blog_id" FROM "posts" AS "t0") ORDER BY "id""#);
    assert_eq!(rows(&with_posts), [1, 2, 3]);
    let without = query!(db.blog.where_(|b| !db.post.select(|p| p.blog_id).contains(&b.id)).select(|b| b.id));
    assert_eq!(condition(&without.to_sql(&Sqlite).sql), r#"NOT "id" IN (SELECT "t0"."blog_id" FROM "posts" AS "t0")"#);
    assert_eq!(rows(&without), [4]);
    // The query may use the columns of the outer one as well, and be sorted and paged.
    let of_top_two = query!(db.post.where_(|p| {
        db.post.where_(|q| q.blog_id == p.blog_id).order_by_descending(|q| q.likes).take(2).select(|q| q.id).contains(&p.id)
    }));
    assert_eq!(rows(&query!(of_top_two.order_by(|p| p.id).select(|p| p.id))), [1, 3, 4, 5, 6]);
    // An order without a page has no effect.
    let sorted = query!(db.blog.where_(|b| db.post.order_by(|p| p.id).select(|p| p.blog_id).contains(&b.id)));
    assert!(!sorted.to_sql(&Sqlite).sql.contains("ORDER BY"));
}

#[test]
fn contains_finds_a_missing_value_among_missing_values() {
    let db = open();
    let ids = |query: Queryable<Blog, Blog, _, Shared>| rows(&query!(query.order_by(|b| b.id).select(|b| b.id)));
    // Neither side can be `NULL`, one of them, or both.
    let one = query!(db.blog.where_(|b| db.post.select(|p| p.author).contains(&Some(b.name))));
    assert_eq!(condition(&one.to_sql(&Sqlite).sql), r#""name" IN (SELECT "t0"."author" FROM "posts" AS "t0")"#);
    assert_eq!(ids(one), [0; 0]);
    let not_one = query!(db.blog.where_(|b| !db.post.select(|p| p.author).contains(&Some(b.name))));
    assert_eq!(condition(&not_one.to_sql(&Sqlite).sql), r#"NOT COALESCE("name" IN (SELECT "t0"."author" FROM "posts" AS "t0"), ?)"#);
    assert_eq!(ids(not_one), [1, 2, 3, 4]);
    assert_eq!(ids(query!(db.blog.where_(|b| db.post.select(|p| Some(p.id)).contains(&b.rating)))), [1, 2, 4]);
    assert_eq!(ids(query!(db.blog.where_(|b| !db.post.select(|p| Some(p.id)).contains(&b.rating)))), [3]);

    let both = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.author).contains(&b.owner)));
    assert_eq!(
        condition(&both.to_sql(&Sqlite).sql),
        concat!(
            r#""owner" IN (SELECT "t0"."author" FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id") OR "#,
            r#""owner" IS NULL AND EXISTS (SELECT "t1"."author" FROM "posts" AS "t1" WHERE "t1"."blog_id" = "blogs"."id" INTERSECT SELECT NULL)"#
        )
    );
    assert_eq!(ids(both), [1, 2, 3]);
    let liked = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id && p.likes > 2).select(|p| p.author).contains(&b.owner)));
    assert_eq!(ids(liked), [1]);
    let not_liked = query!(db.blog.where_(|b| !db.post.where_(|p| p.blog_id == b.id && p.likes > 2).select(|p| p.author).contains(&b.owner)));
    assert_eq!(ids(not_liked), [2, 3, 4]);
    // `None` itself, also among the first rows.
    assert_eq!(ids(query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.author).contains(&None)))), [1, 2]);
    let among_first = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).take(2).select(|p| p.author).contains(&None)));
    assert_eq!(ids(among_first), [2]);
    // As a value.
    let read = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.likes > 5).select(|p| p.author).contains(&b.owner)));
    assert_eq!(rows(&read), [true, true, false, true]);
}

// Queries around and inside

#[test]
fn a_table_can_be_in_a_subquery_of_itself() {
    let db = open();
    let with_replies = query!(db.post.where_(|p| db.post.where_(|r| r.reply_to == Some(p.id)).any()).order_by(|p| p.id).select(|p| p.id));
    assert_eq!(condition(&with_replies.to_sql(&Sqlite).sql), r#"EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."reply_to" = "posts"."id") ORDER BY "id""#);
    assert_eq!(rows(&with_replies), [1, 4]);
    let above_average = query!(
        db.post.where_(|p| Some(p.likes as f64) > db.post.where_(|q| q.blog_id == p.blog_id).average(|q| q.likes)).order_by(|p| p.id).select(|p| p.id)
    );
    assert_eq!(rows(&above_average), [1, 3, 5]);
    // The same name for both parameters is the one of the inner closure.
    let shadowed = query!(db.post.where_(|p| p.id == 1 && db.post.where_(|p| p.likes == 0).any()).select(|p| p.id));
    assert_eq!(rows(&shadowed), [1]);
}

#[test]
fn subqueries_nest() {
    let db = open();
    let typed = query!(
        db.blog
            .where_(|b| db.post.where_(|p| p.blog_id == b.id && db.tag.where_(|t| t.post_id == p.id && t.name == "types").any()).any())
            .order_by(|b| b.id)
            .select(|b| b.id)
    );
    assert_eq!(
        condition(&typed.to_sql(&Sqlite).sql),
        concat!(
            r#"EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND "#,
            r#"EXISTS (SELECT 1 FROM "tags" AS "t1" WHERE "t1"."post_id" = "t0"."id" AND "t1"."name" = ?)) ORDER BY "id""#
        )
    );
    assert_eq!(rows(&typed), [1, 2]);
    // The innermost query uses the columns of both around it.
    let across = query!(
        db.blog
            .where_(|b| db.post.where_(|p| db.tag.where_(|t| t.post_id == p.id && p.blog_id == b.id && t.id > b.id).any()).any())
            .order_by(|b| b.id)
            .select(|b| (b.id, db.post.where_(|p| p.blog_id == b.id).sum(|p| db.tag.where_(|t| t.post_id == p.id && t.id > b.id).long_count())))
    );
    assert_eq!(rows(&across), [(1, 2), (2, 1), (3, 1)]);
    // Three queries on one table.
    let deep = query!(db.post.where_(|a| db.post.where_(|b| b.reply_to == Some(a.id) && !db.post.where_(|c| c.id > b.id && c.blog_id == a.blog_id).any()).any()));
    assert_eq!(rows(&query!(deep.order_by(|p| p.id).select(|p| p.id))), [1, 4]);
}

#[test]
fn a_joined_query_has_subqueries() {
    let db = open();
    let joined = query!(db.post.join(&db.blog, |p| p.blog_id, |b| b.id).where_(|(p, b)| db.tag.where_(|t| t.post_id == p.id && t.id > b.id).any()));
    assert_eq!(condition(&joined.to_sql(&Sqlite).sql), r#"EXISTS (SELECT 1 FROM "tags" AS "t0" WHERE "t0"."post_id" = "j0"."id" AND "t0"."id" > "j1"."id")"#);
    assert_eq!(rows(&query!(joined.order_by(|(p, _)| p.id).select(|(p, b)| (p.id, b.name)))), [(1, "Rust".to_owned()), (2, "Rust".to_owned()), (4, "SQL".to_owned()), (6, "Go".to_owned())]);

    // Blog 4 has no post, so that the id of its post is missing and differs from every other.
    let differ = query!(db.blog.left_join(&db.post, |b| b.id, |p| p.blog_id).where_(|(_, p)| db.tag.where_(|t| t.post_id != p.id).count() == 5));
    assert_eq!(rows(&query!(differ.order_by(|(b, _)| b.id).select(|(b, _)| b.id))), [1, 2, 4]);
    // The key of a join.
    let by_count = query!(db.blog.join(&db.tag, |b| db.post.where_(|p| p.blog_id == b.id).long_count(), |t| t.id).order_by(|(b, _)| b.id).select(|(b, t)| (b.id, t.name)));
    assert_eq!(rows(&by_count), [(1, "syntax".to_owned()), (2, "language".to_owned()), (3, "types".to_owned())]);
}

#[test]
fn a_subquery_can_join() {
    let db = open();
    let speaking = query!(db.blog.where_(|b| db.post.join(&db.tag, |p| p.id, |t| t.post_id).where_(|(p, t)| p.blog_id == b.id && t.name == "language").any()));
    assert_eq!(
        condition(&speaking.to_sql(&Sqlite).sql),
        concat!(
            r#"EXISTS (SELECT 1 FROM "posts" AS "t0" INNER JOIN "tags" AS "t1" ON "t0"."id" = "t1"."post_id" "#,
            r#"WHERE "t0"."blog_id" = "blogs"."id" AND "t1"."name" = ?)"#
        )
    );
    assert_eq!(rows(&query!(speaking.order_by(|b| b.id).select(|b| b.id))), [1, 3]);
    // Both join, and the inner one a query that is filtered first.
    let both = query!(db.blog.join(&db.post, |b| b.id, |p| p.blog_id).order_by(|(_, p)| p.id).select(|(b, p)| (
        p.id,
        db.post.join(db.tag.where_(|t| t.name != "syntax"), |q| q.id, |t| t.post_id).where_(|(q, t)| q.blog_id == b.id && t.post_id == p.id).count(),
    )));
    assert_eq!(rows(&both), [(1, 2), (2, 0), (3, 0), (4, 1), (5, 0), (6, 1)]);
    let left = query!(db.blog.order_by(|b| b.id).select(|b| db.post.left_join(&db.tag, |p| p.id, |t| t.post_id).where_(|(p, t)| p.blog_id == b.id && t.name != "types").count()));
    assert_eq!(rows(&left), [3, 1, 1, 0]);
    let crossed = query!(db.blog.order_by(|b| b.id).select(|b| db.post.select_many(&db.tag).where_(|(p, t)| p.blog_id == b.id && t.id > p.id).long_count()));
    assert_eq!(rows(&crossed), [4 + 3 + 2, 1, 0, 0]);
    // A subquery of one that joins has a name of its own beside both tables.
    let shared = query!(db.blog.order_by(|b| b.id).select(|b| {
        db.post.join(&db.tag, |p| p.id, |t| t.post_id).where_(|(p, t)| p.blog_id == b.id && db.tag.where_(|other| other.name == t.name && other.id != t.id).any()).count()
    }));
    assert_eq!(rows(&shared), [2, 1, 1, 0]);
}

#[test]
fn a_page_has_subqueries_and_a_subquery_has_pages() {
    let db = open();
    let first_four = query!(db.post.order_by(|p| p.id).take(4));
    let tagged = query!(first_four.where_(|p| db.tag.where_(|t| t.post_id == p.id).any()).select(|p| p.id));
    assert_eq!(rows(&tagged), [1, 2, 4]);
    // The name of the page is known before the page is written.
    let counted = query!(first_four.where_(|_| true).select(|p| (p.id, db.tag.where_(|t| t.post_id == p.id).count())));
    let text = counted.to_sql(&Sqlite).sql;
    assert!(text.starts_with(r#"SELECT "id", (SELECT COUNT(*) FROM "tags" AS "t0" WHERE "t0"."post_id" = "t1"."id") FROM (SELECT "#), "{text}");
    assert!(text.contains(r#") AS "t1" WHERE "#), "{text}");
    assert_eq!(rows(&counted), [(1, 2), (2, 1), (3, 0), (4, 1)]);

    let of_best = query!(db.blog.order_by(|b| b.id).select(|b| {
        db.post.where_(|p| p.blog_id == b.id).order_by_descending(|p| p.likes).take(2).where_(|p| p.is_public).count()
    }));
    assert_eq!(rows(&of_best), [1, 2, 0, 0]);
    let skipped = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).order_by(|p| p.id).skip(2).any()).select(|b| b.id));
    assert!(skipped.to_sql(&Postgres).sql.contains(r#"SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" ORDER BY "t0"."id" OFFSET 2"#));
    assert_eq!(rows(&skipped), [1]);
    // The key of the page's order is a subquery, which the outer query repeats.
    let popular = query!(db.blog.order_by_descending(|b| db.post.where_(|p| p.blog_id == b.id).count()).take(3).where_(|b| b.name != "SQL").select(|b| b.id));
    assert_eq!(rows(&popular), [1, 3]);
}

#[test]
fn a_subquery_of_distinct_rows_counts_them() {
    let db = open();
    let kinds = query!(db.blog.order_by(|b| b.id).select(|b| (
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.is_public).distinct().count(),
        // The second of the distinct values, not of the rows.
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.is_public).distinct().skip(1).any(),
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.is_public).distinct().any(),
    )));
    assert!(!kinds.to_sql(&Sqlite).sql.contains("DISTINCT 1 "), "{}", kinds.to_sql(&Sqlite).sql);
    assert_eq!(rows(&kinds), [(2, true, true), (1, false, true), (1, false, true), (0, false, false)]);
    let second = query!(db.post.where_(|p| p.blog_id == 2).select(|p| p.is_public).distinct().skip(1).any());
    assert_eq!(
        second.to_sql(&Sqlite).sql,
        r#"SELECT EXISTS (SELECT 1 FROM (SELECT DISTINCT "is_public" FROM "posts" WHERE "blog_id" = ? LIMIT -1 OFFSET 1) AS "t0")"#
    );
    assert!(!second.execute().unwrap());
    let after_first = query!(db.blog.where_(|b| db.post.select(|p| p.blog_id).distinct().order_by(|p| p.blog_id).skip(1).contains(&b.id)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&after_first), [2, 3]);
    let values = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.is_public).distinct().order_by(|p| p.is_public).element_at_or_default(1)));
    assert_eq!(rows(&values), [Some(true), None, None, None]);
}

#[test]
fn set_operators_are_around_and_inside() {
    let db = open();
    let words = query!(db.blog.order_by(|b| b.id).select(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.title).union(db.tag.select(|t| t.name)).count()));
    assert_eq!(rows(&words), [6, 5, 4, 3]);
    // Both sides use the outer column.
    let both = query!(db.blog.order_by(|b| b.id).select(|b| {
        db.post.where_(|p| p.blog_id == b.id).select(|p| p.id).concat(db.post.where_(|q| q.likes < b.id).select(|q| q.id)).count()
    }));
    assert_eq!(rows(&both), [3 + 1, 2 + 2, 1 + 2, 3]);
    let extremes = query!(db.post.where_(|p| p.likes > 5).union(db.post.where_(|p| p.likes == 0)).where_(|p| db.tag.where_(|t| t.post_id == p.id).any()));
    assert_eq!(rows(&query!(extremes.order_by(|p| p.id).select(|p| p.id))), [1, 6]);
}

#[test]
fn sql_by_hand_is_around_and_inside() {
    let db = open();
    let liked = query!(db.blog.order_by(|b| b.id).select(|b| db.post.from_sql(sql!("SELECT * FROM posts WHERE likes > {}", 3)).where_(|p| p.blog_id == b.id).count()));
    assert_eq!(rows(&liked), [2, 1, 0, 0]);
    let around = query!(db.blog.from_sql(sql!("SELECT * FROM blogs WHERE id < {}", 4)).where_(|b| db.post.where_(|p| p.blog_id == b.id).count() > 1));
    assert!(around.to_sql(&Sqlite).sql.contains(r#""t0"."blog_id" = "j0"."id""#));
    assert_eq!(rows(&query!(around.order_by(|b| b.id).select(|b| b.id))), [1, 2]);
    let values = query!(db.blog.where_(|b| db.sql_query::<i64>(sql!("SELECT blog_id FROM posts WHERE likes > {}", 3)).contains(&b.id)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&values), [1, 2]);
    // A parameter that is a column itself, around and inside.
    let doubled = query!(db.sql_query::<i64>(sql!("SELECT id FROM blogs")).where_(|n| db.sql_query::<i64>(sql!("SELECT blog_id FROM posts")).where_(|m| m == n).count() == 2));
    assert_eq!(rows(&doubled), [2]);
}

#[test]
fn groups_have_subqueries() {
    let db = open();
    let of_anna = query!(
        db.post
            .group_by(|p| p.blog_id)
            .where_(|g| db.blog.where_(|b| b.id == g.key() && b.owner == Some("Anna")).any())
            .select(|g| (g.key(), g.count(), db.blog.where_(|b| b.id == g.key()).select(|b| b.name).first_or_default()))
    );
    let text = of_anna.to_sql(&Sqlite).sql;
    assert!(text.contains(r#" HAVING EXISTS (SELECT 1 FROM "blogs" AS "t1" WHERE "t1"."id" = "posts"."blog_id" AND "t1"."owner" = ?)"#), "{text}");
    assert_eq!(rows(&of_anna), [(1, 3, Some("Rust".to_owned()))]);
    // A part of a key of two columns.
    let pairs = query!(db.post.group_by(|p| (p.blog_id, p.is_public)).order_by(|g| g.key().0).then_by(|g| g.key().1).select(|g| (g.key().0, g.key().1, db.blog.where_(|b| b.id == g.key().0 && g.key().1).count())));
    assert_eq!(rows(&pairs), [(1, false, 0), (1, true, 1), (2, true, 1), (3, false, 0)]);
    // The key is a subquery, and so is what a group adds up.
    let by_count = query!(db.blog.group_by(|b| db.post.where_(|p| p.blog_id == b.id && p.is_public).count()).order_by(|g| g.key()).select(|g| (g.key(), g.count())));
    assert_eq!(rows(&by_count), [(0, 2), (2, 2)]);
    let tags = query!(db.post.group_by(|p| p.blog_id).order_by(|g| g.key()).select(|g| (g.key(), g.sum(|p| db.tag.where_(|t| t.post_id == p.id).long_count()))));
    assert_eq!(rows(&tags), [(1, 3), (2, 1), (3, 1)]);
    // Groups inside.
    let authors = query!(db.blog.order_by(|b| b.id).select(|b| (
        db.post.where_(|p| p.blog_id == b.id).group_by(|p| p.author).count(),
        db.post.where_(|p| p.blog_id == b.id).group_by(|p| p.is_public).where_(|g| g.count() > 1).any(),
        db.post.where_(|p| p.blog_id == b.id).group_by(|p| p.is_public).select(|g| g.sum(|p| p.likes * b.id)).max_by(|p| p.is_public),
    )));
    assert_eq!(rows(&authors), [(3, true, Some(13)), (2, true, Some(10)), (1, false, Some(0)), (0, false, None)]);
}

#[test]
fn an_aggregate_has_subqueries() {
    let db = open();
    let tags = query!(db.post.sum(|p| db.tag.where_(|t| t.post_id == p.id).long_count()));
    assert_eq!(tags.to_sql(&Sqlite).sql, r#"SELECT COALESCE(SUM((SELECT COUNT(*) FROM "tags" AS "t0" WHERE "t0"."post_id" = "posts"."id")), ?) FROM "posts""#);
    assert_eq!(tags.execute().unwrap(), 5);
    assert_eq!(query!(db.blog.max(|b| db.post.where_(|p| p.blog_id == b.id).count())).execute().unwrap(), Some(3));
    let of_page = query!(db.post.order_by(|p| p.id).take(2).sum(|p| db.tag.where_(|t| t.post_id == p.id).long_count()));
    assert_eq!(of_page.execute().unwrap(), 3);
    assert_eq!(query!(db.blog.count_by(|b| db.post.where_(|p| p.blog_id == b.id).any())).to_list().unwrap().len(), 2);
    assert!(query!(db.blog.where_(|b| b.id < 4).all(|b| db.post.where_(|p| p.blog_id == b.id).any())).execute().unwrap());
}

// Values that are known, and values of Rust

#[test]
fn a_query_kept_in_a_variable_is_a_subquery() {
    let db = open();
    let average = query!(db.post.average(|p| p.likes));
    let popular = query!(db.post.where_(|p| Some(p.likes as f64) > average).order_by(|p| p.id).select(|p| p.id));
    assert_eq!(condition(&popular.to_sql(&Sqlite).sql), r#"CAST("likes" AS REAL) > (SELECT AVG("t0"."likes") FROM "posts" AS "t0") ORDER BY "id""#);
    assert_eq!(rows(&popular), [1, 3]);
    let tagged = query!(db.tag.select(|t| t.post_id));
    assert_eq!(rows(&query!(db.post.where_(|p| tagged.contains(&p.id)).order_by(|p| p.id).select(|p| p.id))), [1, 2, 4, 6]);
    let reference = &tagged;
    assert_eq!(rows(&query!(db.post.where_(|p| !reference.contains(&p.id)).order_by(|p| p.id).select(|p| p.id))), [3, 5]);
    let (posts, any) = (db.post.long_count(), &db.tag.any());
    assert_eq!(rows(&query!(db.tag.where_(|t| t.id + 1 == posts && any).select(|t| t.id))), [5]);
    // Without a closure, only its type tells that it is a query, also as an operand of values of Rust.
    assert_eq!(rows(&query!(db.blog.where_(|b| b.id + 1 == db.tag.long_count()).select(|b| b.id))), [4]);
    let (yes, few) = (true, 3);
    let blogs = query!(db.blog.where_(|b| b.id > 2 && (yes && db.post.any()) && !(db.post.count() == few)).order_by(|b| b.id));
    assert_eq!(rows(&query!(blogs.select(|b| (b.id, db.post.count() as i64 - 1, Some(db.post.long_count()))))), [(3, 5, Some(6)), (4, 5, Some(6))]);
}

#[test]
fn a_query_without_columns_of_the_outer_one_is_translated_too() {
    let db = open();
    let latest = query!(db.post.where_(|p| p.likes == db.post.where_(|q| q.is_public).max(|q| q.likes).unwrap_or(0)).select(|p| p.id));
    assert_eq!(rows(&latest), [1]);
    let limit = 3;
    let mixed = query!(db.post.where_(|p| p.likes > limit + db.tag.where_(|t| t.name == "types").long_count()).order_by(|p| p.id).select(|p| p.id));
    assert_eq!(mixed.to_sql(&Sqlite).params, [Value::Int(3), Value::Text("types".into())]);
    assert_eq!(rows(&mixed), [1, 3]);
    let found = db.tag.select_name("types");
    assert_eq!(rows(&query!(db.tag.where_(|t| found.contains(&t.id) && db.post.where_(|p| p.id == 1).any()).order_by(|t| t.id).select(|t| t.id))), [1, 4]);
}

trait SelectName {
    fn select_name(&self, name: &str) -> Vec<i64>;
}

impl SelectName for Table<Tag, Shared> {
    fn select_name(&self, name: &str) -> Vec<i64> {
        query!(self.where_(|t| t.name == name).select(|t| t.id)).to_list().unwrap()
    }
}

#[test]
fn a_nested_macro_is_the_query_in_it() {
    let db = open();
    let correlated = query!(db.blog.where_(|b| query!(db.post.where_(|p| p.blog_id == b.id)).any()).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(rows(&correlated), [1, 2, 3]);
    let whole = query!(db.blog.where_(|b| linqrs::query!(db.post.where_(|p| p.blog_id == b.id).count()) == 2).select(|b| b.id));
    assert_eq!(rows(&whole), [2]);
    let alone = query!(db.blog.where_(|b| query!(db.post.where_(|p| p.likes > 5).select(|p| p.blog_id)).contains(&b.id)).select(|b| b.id));
    assert_eq!(rows(&alone), [1]);
    // It runs first when it says so, as it always did.
    let known = query!(db.blog.where_(|b| b.post_count + 5 == query!(db.tag.where_(|t| t.id > 0)).long_count().execute().unwrap()));
    assert_eq!(known.to_sql(&Sqlite).params, [Value::Int(5), Value::Int(5)]);
}

#[test]
fn a_closure_on_its_own_has_subqueries() {
    let db = open();
    let has_posts = expr!(|b: Blog| db.post.where_(|p| p.blog_id == b.id).any());
    assert_eq!(db.blog.where_(has_posts).count().execute().unwrap(), 3);
}

#[test]
fn iterators_stay_rust() {
    let db = open();
    let (names, numbers) = (["Rust", "Go"], [1i64, 2, 3]);
    let words = String::from("one two three");
    let query = query!(db.blog.where_(|b| {
        names.iter().all(|name| name.len() > 1) && b.id <= numbers.iter().where_(|n| **n < 3).select(|n| *n).max().unwrap_or(0) && (1..4).all(|n| n > 0)
            && b.id > words.split(' ').map(str::len).filter(|length| *length > 9).count() as i64
            && b.id < numbers.iter().copied().order_by(|n| -*n).first().unwrap_or(0)
    }));
    assert_eq!(query.to_sql(&Sqlite).params, [Value::Bool(true), Value::Int(2), Value::Bool(true), Value::Int(0), Value::Int(3)]);
    assert_eq!(rows(&query!(query.order_by(|b| b.id).select(|b| b.id))), [1, 2]);
    // The same operators on an iterator beside the query.
    let page = query!(db.blog.order_by(|b| b.id).take(numbers.iter().where_(|n| **n > 1).count() as u64).select(|b| b.id));
    assert_eq!(rows(&page), [1, 2]);
}

// Changes

#[test]
fn bulk_changes_use_other_tables() {
    let db = open();
    let count = query!(db.blog.to_update_sql(&Sqlite, |b| b.post_count.set(db.post.where_(|p| p.blog_id == b.id).long_count())));
    assert_eq!(count.sql, r#"UPDATE "blogs" SET "post_count" = (SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id")"#);
    assert_eq!(query!(db.blog.execute_update(|b| b.post_count.set(db.post.where_(|p| p.blog_id == b.id).long_count()))).unwrap(), 4);
    assert_eq!(rows(&query!(db.blog.order_by(|b| b.id).select(|b| b.post_count))), [3, 2, 1, 0]);
    let renamed = query!(db.blog.where_(|b| !db.post.where_(|p| p.blog_id == b.id).any()).execute_update(|b, s| {
        s.set(b.name, db.post.where_(|p| p.id > b.id).order_by(|p| p.id).select(|p| p.title).first());
        s.set(b.post_count, query!(db.post.where_(|p| p.id > b.id).long_count()) - 5);
    }));
    assert_eq!(renamed.unwrap(), 1);
    assert_eq!(rows(&query!(db.blog.where_(|b| b.id == 4).select(|b| (b.name, b.post_count)))), [("Indexes".to_owned(), -3)]);

    let untagged = query!(db.post.where_(|p| !db.tag.where_(|t| t.post_id == p.id).any()));
    assert_eq!(untagged.to_delete_sql(&Sqlite).sql, r#"DELETE FROM "posts" WHERE NOT EXISTS (SELECT 1 FROM "tags" AS "t0" WHERE "t0"."post_id" = "posts"."id")"#);
    // Only the last of them, by its key.
    let last = query!(untagged.order_by_descending(|p| p.id).take(1));
    assert_eq!(
        last.to_delete_sql(&Sqlite).sql,
        concat!(
            r#"DELETE FROM "posts" WHERE "id" IN (SELECT "id" FROM "posts" WHERE NOT EXISTS (SELECT 1 FROM "tags" AS "t0" WHERE "t0"."post_id" = "posts"."id") "#,
            r#"ORDER BY "id" DESC LIMIT 1)"#
        )
    );
    assert_eq!(last.execute_delete().unwrap(), 1);
    assert_eq!(rows(&query!(db.post.order_by(|p| p.id).select(|p| p.id))), [1, 2, 3, 4, 6]);
    assert_eq!(untagged.execute_delete().unwrap(), 1);
    assert_eq!(rows(&query!(db.post.order_by(|p| p.id).select(|p| p.id))), [1, 2, 4, 6]);
}

#[test]
fn an_update_reads_its_own_table_as_it_was() {
    let db = open();
    // On SQLite, a subquery in `SET` would see the rows that the statement has changed before.
    let update = query!(db.post.where_(|p| p.id > 1).to_update_sql(&Sqlite, |p| (p.likes.set(db.post.where_(|q| q.id <= p.id).sum(|q| q.likes)), p.stars.set(None))));
    assert_eq!(
        update.sql,
        concat!(
            r#"UPDATE "posts" SET "likes" = "t0"."c1", "stars" = "t0"."c2" FROM "#,
            r#"(SELECT "id" AS "c0", (SELECT COALESCE(SUM("t1"."likes"), ?) FROM "posts" AS "t1" WHERE "t1"."id" <= "posts"."id") AS "c1", ? AS "c2" FROM "posts" WHERE "id" > ?) AS "t0" "#,
            r#"WHERE "posts"."id" = "t0"."c0""#
        )
    );
    let changed = query!(db.post.where_(|p| p.id > 1).execute_update(|p| (p.likes.set(db.post.where_(|q| q.id <= p.id).sum(|q| q.likes)), p.stars.set(None))));
    assert_eq!(changed.unwrap(), 5);
    let likes = query!(db.post.order_by(|p| p.id).select(|p| (p.likes, p.stars)));
    assert_eq!(rows(&likes), [(10, Some(5)), (13, None), (20, None), (21, None), (25, None), (25, None)]);
    // Two of them, by a query that is paged, and by SQL whose tables are not known.
    let top = query!(db.post.order_by_descending(|p| p.id).take(2));
    let total = query!(top.execute_update(|p| p.likes.set(db.sql_query::<i64>(sql!("SELECT SUM(likes) FROM posts")).first() + p.id)));
    assert_eq!(total.unwrap(), 2);
    assert_eq!(rows(&query!(db.post.order_by(|p| p.id).select(|p| p.likes))), [10, 13, 20, 21, 114 + 5, 114 + 6]);
    // Other databases read before they write.
    let update = query!(db.post.to_update_sql(&Postgres, |p| p.likes.set(db.post.count() as i64)));
    assert_eq!(update.sql, r#"UPDATE "posts" SET "likes" = (SELECT COUNT(*) FROM "posts" AS "t0")"#);
}

/// The table of `Post`, by a name that SQLite takes for the same.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "POSTS")]
struct Loud {
    id: i64,
    likes: i64,
}

#[test]
fn an_update_finds_its_own_table_wherever_a_subquery_reads_it() {
    let db = open();
    let updates = [
        // In a part of the value.
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(p.likes + db.post.where_(|q| q.id < p.id).sum(|q| q.likes)))),
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(if db.post.where_(|q| q.likes > p.likes).any() { 1 } else { 0 }))),
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(if db.post.select(|q| q.likes).contains(&p.id) { 1 } else { 0 }))),
        // In a page, on the right side of a join and of a union.
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(db.post.where_(|q| q.id < p.id).order_by(|q| q.id).take(2).sum(|q| q.likes)))),
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(db.tag.join(&db.post, |t| t.post_id, |q| q.id).where_(|(t, _)| t.id < p.id).sum(|(_, q)| q.likes)))),
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(db.tag.select(|t| t.id).union(db.post.where_(|q| q.id < p.id).select(|q| q.likes)).long_count()))),
        // In a subquery of another table: in its condition, in a page, in the condition of a join and in a side of a union.
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(db.tag.where_(|t| db.post.where_(|q| q.id == t.post_id && q.id < p.id).any()).long_count()))),
        query!(db.post.to_update_sql(&Sqlite, |p| {
            p.likes.set(db.tag.where_(|t| db.post.where_(|q| q.id == t.post_id && q.id < p.id).any()).order_by(|t| t.id).take(2).long_count())
        })),
        query!(db.post.to_update_sql(&Sqlite, |p| {
            p.likes.set(db.tag.join(&db.blog, |t| db.post.where_(|q| q.id == t.post_id).sum(|q| q.likes), |b| b.id).where_(|(t, _)| t.id < p.id).long_count())
        })),
        query!(db.post.to_update_sql(&Sqlite, |p| {
            p.likes.set(db.tag.where_(|t| db.post.where_(|q| q.id == t.post_id).any()).select(|t| t.id).union(db.blog.select(|b| b.id)).long_count() + p.id)
        })),
        // By SQL whose tables are not known, and by another name.
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(db.sql_query::<i64>(sql!("SELECT likes FROM posts")).where_(|likes| likes < p.likes).long_count()))),
        query!(db.post.to_update_sql(&Sqlite, |p| p.likes.set(Loud::query().where_(|q| q.id < p.id).sum(|q| q.likes)))),
    ];
    for update in updates {
        assert!(update.sql.starts_with(r#"UPDATE "posts" SET "likes" = "t0"."c1" FROM (SELECT "id" AS "c0", "#), "{}", update.sql);
    }
}

/// A table without a key.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "readings")]
struct Reading {
    day: i64,
    total: i64,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "seats")]
struct Seat {
    #[entity(key)]
    hall: i64,
    #[entity(key)]
    number: i64,
    rank: i64,
}

#[test]
fn an_update_reads_its_own_table_whatever_its_key_is() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE readings (day INTEGER NOT NULL, total INTEGER NOT NULL);
             CREATE TABLE seats (hall INTEGER NOT NULL, number INTEGER NOT NULL, rank INTEGER NOT NULL, PRIMARY KEY (hall, number));
             INSERT INTO readings VALUES (1, 10), (2, 20), (2, 20), (3, 40);
             INSERT INTO seats VALUES (1, 1, 1), (1, 2, 2), (2, 1, 4), (2, 2, 8);",
        )
        .unwrap();
    let source = SharedConnection::new(connection);
    let (reading, seat): (Table<Reading, Shared>, Table<Seat, Shared>) = (Table::from_source(source.clone()), Table::from_source(source));

    // Two rows are equal, and still each of them is changed once.
    let update = query!(reading.where_(|r| r.day > 1).to_update_sql(&Sqlite, |r| r.total.set(reading.where_(|o| o.day <= r.day).sum(|o| o.total))));
    assert!(update.sql.contains(r#"(SELECT "rowid" AS "c0", (SELECT"#), "{}", update.sql);
    assert!(update.sql.ends_with(r#"WHERE "readings"."rowid" = "t0"."c0""#), "{}", update.sql);
    assert_eq!(query!(reading.where_(|r| r.day > 1).execute_update(|r| r.total.set(reading.where_(|o| o.day <= r.day).sum(|o| o.total)))).unwrap(), 3);
    assert_eq!(rows(&query!(reading.order_by(|r| r.day).select(|r| (r.day, r.total)))), [(1, 10), (2, 50), (2, 50), (3, 90)]);

    let update = query!(seat.to_update_sql(&Sqlite, |s| s.rank.set(seat.where_(|o| o.hall == s.hall).sum(|o| o.rank))));
    assert!(update.sql.starts_with(r#"UPDATE "seats" SET "rank" = "t0"."c2" FROM (SELECT "hall" AS "c0", "number" AS "c1", (SELECT"#), "{}", update.sql);
    assert!(update.sql.ends_with(r#"WHERE "seats"."hall" = "t0"."c0" AND "seats"."number" = "t0"."c1""#), "{}", update.sql);
    assert_eq!(query!(seat.execute_update(|s| s.rank.set(seat.where_(|o| o.hall == s.hall).sum(|o| o.rank)))).unwrap(), 4);
    let ranks = query!(seat.order_by(|s| s.hall).then_by(|s| s.number).select(|s| s.rank));
    assert_eq!(rows(&ranks), [3, 3, 12, 12]);
    // A page finds its rows by the whole key.
    let last = query!(seat.order_by_descending(|s| s.hall).then_by_descending(|s| s.number).take(1));
    assert_eq!(query!(last.execute_update(|s| s.rank.set(seat.max(|o| o.rank).unwrap_or(0) + s.number))).unwrap(), 1);
    assert_eq!(rows(&ranks), [3, 3, 12, 14]);
}

#[test]
fn an_include_filters_by_another_table() {
    let db = open();
    let tagged = query!(db.post.where_(|p| db.tag.where_(|t| t.post_id == p.id && t.name != "syntax").any()).order_by(|p| p.id));
    let blogs = query!(db.blog.order_by(|b| b.id).include_many(&tagged, |b| b.id, |p| p.blog_id)).to_list().unwrap();
    let ids = |posts: &[Post]| posts.iter().map(|post| post.id).collect::<Vec<_>>();
    assert_eq!(blogs.iter().map(|(_, posts)| ids(posts)).collect::<Vec<_>>(), [vec![1], vec![4], vec![6], vec![]]);
    // The best post of each blog, numbered by a subquery.
    let most_tags = query!(db.post.order_by_descending(|p| db.tag.where_(|t| t.post_id == p.id).count()).then_by(|p| p.id).take(1));
    let blogs = query!(db.blog.order_by(|b| b.id).include_many(&most_tags, |b| b.id, |p| p.blog_id)).to_list().unwrap();
    assert_eq!(blogs.iter().map(|(_, posts)| ids(posts)).collect::<Vec<_>>(), [vec![1], vec![4], vec![6], vec![]]);
    // A key that is a subquery: the tags of the most liked post, and the blog of a tag, which only its post has.
    let best = query!(db.blog.order_by(|b| b.id).include_many(
        db.tag.order_by(|t| t.id),
        |b| db.post.where_(|p| p.blog_id == b.id).order_by_descending(|p| p.likes).select(|p| p.id).first_or_default(),
        |t| Some(t.post_id)
    ));
    let names = |tags: &[Tag]| tags.iter().map(|tag| tag.id).collect::<Vec<_>>();
    assert_eq!(best.to_list().unwrap().iter().map(|(_, tags)| names(tags)).collect::<Vec<_>>(), [vec![1, 2], vec![], vec![5], vec![]]);
    let blogs = query!(db.tag.order_by(|t| t.id).include_one(&db.blog, |t| db.post.where_(|p| p.id == t.post_id).select(|p| p.blog_id).first_or_default(), |b| Some(b.id)));
    assert_eq!(blogs.to_list().unwrap().iter().map(|(_, blog)| blog.as_ref().map(|blog| blog.id)).collect::<Vec<_>>(), [Some(1), Some(1), Some(1), Some(2), Some(3)]);
    let tags = query!(db.blog.order_by(|b| b.id).include_many(db.tag.order_by(|t| t.id), |b| Some(b.id), |t| db.post.where_(|p| p.id == t.post_id).select(|p| p.blog_id).first_or_default()));
    assert_eq!(tags.to_list().unwrap().iter().map(|(_, tags)| names(tags)).collect::<Vec<_>>(), [vec![1, 2, 3], vec![4], vec![5], vec![]]);
}

// Query filters

/// Posts are shown with their blog, and blogs with an owner.
#[derive(DbContext)]
struct Filtered<S: DataSource> {
    blog: Table<Blog, S>,
    post: Table<Post, S>,
    tag: Table<Tag, S>,
}

impl<S: DataSource> OnModelCreating for Filtered<S> {
    fn on_model_creating(&mut self) {
        query!(self.blog.has_query_filter("Owned", |b| b.owner.is_some()));
        query!(self.post.has_query_filter("OfBlog", |p| self.blog.where_(|b| b.id == p.blog_id).any()));
        query!(self.post.has_query_filter("Public", |p| p.is_public));
    }
}

#[test]
fn a_query_filter_uses_another_table() {
    let db = Filtered::new(open().source().clone());
    let shown = query!(db.post.order_by(|p| p.id).select(|p| p.id));
    assert_eq!(
        shown.to_sql(&Sqlite).sql,
        concat!(
            r#"SELECT "id" FROM "posts" WHERE EXISTS (SELECT 1 FROM "blogs" AS "t0" WHERE "t0"."owner" IS NOT NULL AND "t0"."id" = "posts"."blog_id") "#,
            r#"AND "is_public" ORDER BY "id""#
        )
    );
    assert_eq!(rows(&shown), [1, 2]);
    // A subquery applies the filters of its tables, those with a subquery too.
    let counts = query!(db.blog.order_by(|b| b.id).select(|b| (b.id, db.post.where_(|p| p.blog_id == b.id).count())));
    assert_eq!(rows(&counts), [(1, 2), (3, 0), (4, 0)]);
    let tags = query!(db.tag.where_(|t| db.post.where_(|p| p.id == t.post_id).any()).order_by(|t| t.id).select(|t| t.id));
    assert_eq!(rows(&tags), [1, 2, 3]);

    // Ignoring them is about every table of the query, wherever it is.
    assert_eq!(rows(&counts.ignore_query_filters()), [(1, 3), (2, 2), (3, 1), (4, 0)]);
    assert_eq!(rows(&counts.ignore_query_filters_named(["Public"])), [(1, 3), (3, 1), (4, 0)]);
    assert_eq!(rows(&counts.ignore_query_filters_named(["Owned"])), [(1, 2), (2, 2), (3, 0), (4, 0)]);
    assert_eq!(rows(&tags.ignore_query_filters()), [1, 2, 3, 4, 5]);
    assert_eq!(rows(&tags.ignore_query_filters_named(["Owned"])), [1, 2, 3, 4]);
    assert_eq!(rows(&shown.ignore_query_filters_named(["Owned", "Public"])), [1, 2, 3, 4, 5, 6]);
    // The subquery alone.
    let all_posts = query!(db.blog.order_by(|b| b.id).select(|b| db.post.ignore_query_filters().where_(|p| p.blog_id == b.id).count()));
    assert_eq!(rows(&all_posts), [3, 1, 0]);
    // In every clause.
    let everywhere = query!(
        db.blog
            .group_by(|b| db.post.where_(|p| p.blog_id == b.id).count())
            .where_(|g| db.post.where_(|p| p.likes >= 0).count() > g.key())
            .order_by(|_| db.post.any())
            .select(|g| (g.key(), g.count(), db.post.count()))
    );
    let plain = open();
    let without = query!(
        plain.blog
            .group_by(|b| plain.post.where_(|p| p.blog_id == b.id).count())
            .where_(|g| plain.post.where_(|p| p.likes >= 0).count() > g.key())
            .order_by(|_| plain.post.any())
            .select(|g| (g.key(), g.count(), plain.post.count()))
    );
    assert_ne!(everywhere.model(), without.model());
    assert_eq!(everywhere.ignore_query_filters().model(), without.model());
    let joined = |db: &Filtered<Shared>| query!(db.tag.join(&db.blog, |t| db.post.where_(|p| p.id == t.post_id).long_count(), |b| b.id));
    let unfiltered = joined(&db).ignore_query_filters().to_sql(&Sqlite).sql;
    assert!(!unfiltered.contains("is_public") && !unfiltered.contains("owner\" IS"), "{unfiltered}");
    // Bulk changes keep to the filter.
    assert_eq!(db.post.execute_delete().unwrap(), 2);
}

#[test]
fn a_query_filter_uses_its_own_table() {
    let mut db = open();
    // The table itself is changed meanwhile, so the subquery starts from the entity.
    query!(db.post.has_query_filter("Answered", |p| Post::query().where_(|r| r.reply_to == Some(p.id)).any()));
    assert_eq!(rows(&query!(db.post.order_by(|p| p.id).select(|p| p.id))), [1, 4]);
    assert_eq!(rows(&query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).any()).order_by(|b| b.id).select(|b| b.id))), [1, 2]);
}

// Text

#[test]
fn every_dialect_writes_subqueries() {
    let min = 2;
    let blogs = query!(Blog::query().where_(|b| b.id >= min && Post::query().where_(|p| p.blog_id == b.id && p.likes > min).count() > 1 && Tag::query().select(|t| t.post_id).contains(&b.id)));
    let built = blogs.to_sql(&Postgres);
    assert_eq!(
        condition(&built.sql),
        concat!(
            r#""id" >= $1 AND (SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND "t0"."likes" > $2) > $3 "#,
            r#"AND "id" IN (SELECT "t1"."post_id" FROM "tags" AS "t1")"#
        )
    );
    assert_eq!(built.params, [Value::Int(2), Value::Int(2), Value::Int(1)]);
    let (sql, _) = blogs.translate(&SeaQuery).build(PostgresQueryBuilder);
    assert_eq!(
        condition(&sql),
        concat!(
            r#""id" >= $1 AND (SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND "t0"."likes" > $2) > $3 "#,
            r#"AND "id" IN (SELECT "t1"."post_id" FROM "tags" AS "t1")"#
        )
    );
    let missing = query!(Blog::query().where_(|b| !Post::query().where_(|p| p.blog_id == b.id).any()).select(|b| b.id));
    let sql = missing.translate(&SeaQuery).to_string(MysqlQueryBuilder);
    assert_eq!(sql, "SELECT `id` FROM `blogs` WHERE NOT EXISTS(SELECT 1 FROM `posts` AS `t0` WHERE `t0`.`blog_id` = `blogs`.`id`)");
}

/// Subqueries name their tables `t0`, `t1` and so on.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "T0")]
struct Numbered {
    id: i64,
    x: i64,
}

#[test]
fn a_table_can_have_the_name_of_an_alias() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch("CREATE TABLE T0 (id INTEGER PRIMARY KEY, x INTEGER NOT NULL); INSERT INTO T0 VALUES (1, 5), (2, 7), (3, 7)").unwrap();
    let numbers: Table<Numbered, Shared> = Table::from_source(SharedConnection::new(connection));
    let twice = query!(numbers.where_(|n| numbers.where_(|m| m.x == n.x).count() == 2).order_by(|n| n.id).select(|n| n.id));
    assert!(twice.to_sql(&Sqlite).sql.contains(r#"FROM "T0" AS "t1" WHERE "t1"."x" = "T0"."x""#));
    assert_eq!(rows(&twice), [2, 3]);
    assert_eq!(query!(numbers.execute_update(|n| n.x.set(numbers.where_(|m| m.id < n.id).sum(|m| m.x)))).unwrap(), 3);
    assert_eq!(rows(&query!(numbers.order_by(|n| n.id).select(|n| n.x))), [0, 5, 12]);
}

// What panics

#[test]
fn a_subquery_uses_only_columns_that_are_there() {
    let db = open();
    let ids = query!(db.post.select(|p| p.blog_id).distinct().order_by(|p| p.blog_id).take(5));
    let found = query!(ids.where_(|p| db.blog.where_(|b| b.id == p.blog_id && b.id < 3).any()));
    assert_eq!(rows(&found), [1, 2]);
    let message = panic_of(|| query!(ids.where_(|p| db.blog.where_(|b| b.id == p.id).any())));
    assert!(message.starts_with("the query has no column `id` here"), "{message}");
    let message = panic_of(|| query!(ids.where_(|p| db.blog.where_(|b| db.tag.where_(|t| t.id == b.id && t.name == p.title).any()).any())));
    assert!(message.starts_with("the query has no column `title` here"), "{message}");
}

#[test]
fn an_aggregate_of_outer_columns_alone_panics() {
    let db = open();
    let message = panic_of(|| query!(db.blog.select(|b| db.post.where_(|p| p.blog_id == b.id).sum(|_| b.post_count))));
    assert!(message.starts_with("an aggregate in a subquery needs a column of the subquery"), "{message}");
    let message = panic_of(|| query!(db.blog.select(|b| db.post.group_by(|p| p.blog_id).select(|g| g.max(|_| b.post_count)).first_or_default())));
    assert!(message.starts_with("an aggregate in a subquery needs a column of the subquery"), "{message}");
    // Beside a column of the subquery, they are fine, and so is a value.
    let weighted = query!(db.blog.order_by(|b| b.id).select(|b| (db.post.where_(|p| p.blog_id == b.id).sum(|p| p.likes * b.id), db.post.where_(|p| p.blog_id == b.id).sum(|_| 1i64))));
    assert_eq!(rows(&weighted), [(20, 3), (10, 2), (0, 1), (0, 0)]);
}

// Async

#[tokio::test]
async fn subqueries_run_asynchronously() {
    let db = open_async().await;
    let with_posts = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).any()).order_by(|b| b.id).select(|b| (b.id, db.post.where_(|p| p.blog_id == b.id).count())));
    assert_eq!(with_posts.to_list_async().await.unwrap(), [(1, 3), (2, 2), (3, 1)]);
    let owners = query!(db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).select(|p| p.author).contains(&b.owner)).order_by(|b| b.id).select(|b| b.id));
    assert_eq!(owners.to_list_async().await.unwrap(), [1, 2, 3]);
    assert_eq!(query!(db.blog.execute_update_async(|b| b.post_count.set(db.post.where_(|p| p.blog_id == b.id).long_count()))).await.unwrap(), 4);
    assert_eq!(query!(db.blog.sum_async(|b| b.post_count)).await.unwrap(), 6);
    assert_eq!(query!(db.post.where_(|p| !db.tag.where_(|t| t.post_id == p.id).any())).execute_delete_async().await.unwrap(), 2);
    assert!(query!(db.post.all_async(|p| db.tag.where_(|t| t.post_id == p.id).any())).await.unwrap());
    let filtered = Filtered::new(db.source().clone());
    assert_eq!(query!(filtered.post.order_by(|p| p.id).select(|p| p.id)).to_list_async().await.unwrap(), [1, 2]);
    assert_eq!(filtered.post.ignore_query_filters().count_async().await.unwrap(), 4);
}
