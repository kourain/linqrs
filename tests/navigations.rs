//! Navigations in the closures of a query: `p.blog.name` and `b.posts.any()`, like `p.Blog.Name` and
//! `b.Posts.Any()` in a query of Entity Framework.

use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{
    DataSource, DbContext, Entity, Executor, FromRow, MySql, Node, OnModelCreating, Postgres, QueryError, QuerySource, Queryable, RawSql, SeaQuery, SharedConnection, SqlQuery, Sqlite,
    Statement, Table, Translator, Value,
};
use linqrs::{query, sql};
use sea_query::SqliteQueryBuilder;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "owners")]
struct Owner {
    id: i64,
    name: String,
    blogs: Vec<Blog>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(foreign_key = Owner)]
    owner_id: Option<i64>,
    name: String,
    motto: Option<String>,
    owner: Option<Owner>,
    posts: Vec<Post>,
    /// The foreign key is on the other side.
    #[entity(navigation)]
    header: Option<Header>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "headers")]
struct Header {
    id: i64,
    #[entity(foreign_key = Blog, unique)]
    blog_id: i64,
    title: String,
    #[entity(auto_include)]
    blog: Box<Blog>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "people")]
struct Person {
    id: i64,
    name: String,
    #[entity(navigation = author_id)]
    written: Vec<Post>,
    #[entity(navigation = editor_id)]
    edited: Vec<Post>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    #[entity(foreign_key = Blog)]
    blog_id: Option<i64>,
    #[entity(foreign_key = Person, column = "written_by")]
    author_id: i64,
    #[entity(foreign_key = Person)]
    editor_id: Option<i64>,
    title: String,
    stars: i64,
    blog: Option<Blog>,
    /// Always there and always read.
    #[entity(auto_include, navigation = author_id)]
    author: Person,
    #[entity(navigation = editor_id)]
    editor: Option<Person>,
    comments: Vec<Comment>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "comments")]
struct Comment {
    id: i64,
    #[entity(foreign_key = Post)]
    post_id: i64,
    text: String,
    post: Option<Post>,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    owner: Table<Owner, S>,
    blog: Table<Blog, S>,
    header: Table<Header, S>,
    person: Table<Person, S>,
    post: Table<Post, S>,
    comment: Table<Comment, S>,
}

type Shared = SharedConnection<rusqlite::Connection>;

/// Blog 3 has no owner, blog 4 no posts, and blogs 2 and 4 no header. Post 6 has no blog, and posts 2
/// and 6 no editor.
const ROWS: &str = "
    INSERT INTO owners VALUES (1, 'Ann'), (2, 'Ben');
    INSERT INTO blogs VALUES (1, 1, 'Rust', NULL), (2, 1, 'SQL', 'Sets'), (3, NULL, 'Go', 'Channels'), (4, 2, 'Empty', NULL);
    INSERT INTO headers VALUES (1, 1, 'Welcome'), (2, 3, 'Gophers');
    INSERT INTO people VALUES (1, 'Mia'), (2, 'Tom'), (3, 'Zoe');
    INSERT INTO posts VALUES
        (1, 1, 1, 2, 'Traits', 5), (2, 1, 1, NULL, 'Macros', 3), (3, 1, 2, 1, 'Async', 4), (4, 2, 2, 2, 'Joins', 2), (5, 3, 1, 3, 'Channels', 1), (6, NULL, 3, NULL, 'Notes', 4);
    INSERT INTO comments VALUES (1, 1, 'Nice'), (2, 1, 'More'), (3, 4, 'Why'), (4, 6, 'Hm');
";

fn open() -> Db<Shared> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.source().lock().execute_batch(ROWS).unwrap();
    db
}

/// The rows of a query, which its SQL from sea-query finds too.
fn rows<E: QuerySource, R: FromRow + PartialEq + std::fmt::Debug, O>(query: &Queryable<E, R, O, Shared>) -> Vec<R> {
    let found = query.to_list().unwrap_or_else(|error| panic!("{error}\n{}", query.to_sql(&Sqlite).sql));
    let text = query.translate(&SeaQuery).to_string(SqliteQueryBuilder);
    let connection = query.source().lock();
    let read = |text: &str, params: &[Value]| connection.fetch(&SqlQuery { sql: text.to_owned(), params: params.to_vec() }).unwrap_or_else(|error| panic!("{error}\n{text}"));
    let own = query.to_sql(&Sqlite);
    assert_eq!(read(&text, &[]), read(&own.sql, &own.params), "{text}");
    found
}

fn condition(sql: &str) -> &str {
    sql.split_once(" WHERE ").expect("a condition").1
}

// To one entity

#[test]
fn a_navigation_joins_the_related_entity() {
    let db = open();
    let posts = query!(db.post.where_(|p| p.blog.name == "Rust").order_by(|p| p.id).select(|p| p.title));
    let joined = r#"FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" WHERE "j1"."name" ="#;
    assert_eq!(posts.to_sql(&Sqlite).sql, format!(r#"SELECT "j0"."title" {joined} ? ORDER BY "j0"."id""#));
    assert_eq!(posts.to_sql(&Postgres).sql, format!(r#"SELECT "j0"."title" {joined} $1 ORDER BY "j0"."id""#));
    assert_eq!(posts.to_sql(&MySql).sql, format!(r#"SELECT "j0"."title" {joined} ? ORDER BY "j0"."id""#).replace('"', "`"));
    assert_eq!(rows(&posts), ["Traits", "Macros", "Async"]);

    // A navigation that is no `Option` is always there.
    let posts = query!(db.post.where_(|p| p.author.name == "Mia").select(|p| p.id));
    assert_eq!(posts.to_sql(&Sqlite).sql, r#"SELECT "j0"."id" FROM "posts" AS "j0" INNER JOIN "people" AS "j1" ON "j0"."written_by" = "j1"."id" WHERE "j1"."name" = ?"#);
    assert_eq!(rows(&posts), [1, 2, 5]);
}

#[test]
fn a_path_has_its_tables_once() {
    let db = open();
    let posts = query!(db.post
        .where_(|p| p.blog.owner.name == "Ann" && p.editor.name != "Zoe")
        .order_by_descending(|p| p.blog.name)
        .then_by(|p| p.blog.owner.id + p.stars)
        .select(|p| (p.title, p.blog.name, p.blog.owner.name, Some(p.editor.name))));
    assert_eq!(
        posts.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."title", "j1"."name", "j2"."name", "j3"."name" FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" LEFT JOIN "owners" AS "j2" ON "j1"."owner_id" = "j2"."id" LEFT JOIN "people" AS "j3" ON "j0"."editor_id" = "j3"."id" WHERE "j2"."name" = ? AND ("j3"."name" <> ? OR "j3"."name" IS NULL) ORDER BY "j1"."name" DESC, "j2"."id" + "j0"."stars""#
    );
    let row = |title: &str, blog: &str, editor: Option<&str>| (title.to_owned(), blog.to_owned(), "Ann".to_owned(), editor.map(str::to_owned));
    assert_eq!(rows(&posts), [row("Joins", "SQL", Some("Tom")), row("Macros", "Rust", None), row("Async", "Rust", Some("Mia")), row("Traits", "Rust", Some("Tom"))]);
}

#[test]
fn what_is_missing_is_compared_as_in_rust() {
    let db = open();
    let ids = |found: Queryable<Post, Post, _, Shared>| rows(&query!(found.order_by(|p| p.id).select(|p| p.id)));
    // A post without a blog has no name of one either, so it is another one.
    assert_eq!(ids(query!(db.post.where_(|p| p.blog.name != "Rust"))), [4, 5, 6]);
    assert_eq!(ids(query!(db.post.where_(|p| !(p.blog.name == "Rust")))), [4, 5, 6]);
    assert_eq!(ids(query!(db.post.where_(|p| p.blog.motto == None))), [1, 2, 3, 6]);
    assert_eq!(ids(query!(db.post.where_(|p| p.blog.motto.unwrap_or("-") == "-"))), [1, 2, 3, 6]);
    assert_eq!(ids(query!(db.post.where_(|p| p.blog.id > 1))), [4, 5]);

    // The value of a column that is no `Option` is read as one where there may be no entity.
    let names = query!(db.post.order_by(|p| p.id).select(|p| Some(p.blog.name)));
    assert_eq!(rows(&names).last(), Some(&None));
    let names = query!(db.post.order_by(|p| p.id).select(|p| p.blog.name)).to_list();
    assert!(matches!(&names, Err(QueryError::Conversion { found: Value::Null, .. })), "{names:?}");
    let mottos: Vec<Option<String>> = query!(db.post.where_(|p| p.id > 4).order_by(|p| p.id).select(|p| p.blog.motto)).to_list().unwrap();
    assert_eq!(mottos, [Some("Channels".into()), None]);
}

#[test]
fn a_navigation_is_compared_with_none() {
    let db = open();
    let without = query!(db.post.where_(|p| p.blog == None).select(|p| p.id));
    assert_eq!(condition(&without.to_sql(&Sqlite).sql), r#""j1"."id" IS NULL"#);
    assert_eq!(rows(&without), [6]);
    assert_eq!(rows(&query!(db.post.where_(|p| p.blog.is_some() && p.editor.is_none()).select(|p| p.id))), [2]);
    // Also where the foreign key is on the other side.
    let plain = query!(db.blog.where_(|b| b.header.is_none()).select(|b| b.name));
    assert_eq!(plain.to_sql(&Sqlite).sql, r#"SELECT "j0"."name" FROM "blogs" AS "j0" LEFT JOIN "headers" AS "j1" ON "j0"."id" = "j1"."blog_id" WHERE "j1"."id" IS NULL"#);
    assert_eq!(rows(&plain), ["SQL", "Empty"]);
    assert_eq!(rows(&query!(db.post.where_(|p| p.blog.owner == None).order_by(|p| p.id).select(|p| p.id))), [5, 6]);
    // Two of them are the same entity when they have the same key.
    let own = query!(db.post.where_(|p| p.author == p.editor).select(|p| p.id));
    assert_eq!(condition(&own.to_sql(&Sqlite).sql), r#""j1"."id" = "j2"."id""#);
    assert_eq!(rows(&own), [4]);
    assert_eq!(rows(&query!(db.post.where_(|p| p.author != p.editor).order_by(|p| p.id).select(|p| p.id))), [1, 2, 3, 5, 6]);
}

#[test]
fn an_entity_is_read_without_what_its_condition_joins() {
    let db = open();
    // The author, which every post has, is the same row for the condition and for the entity.
    let posts = query!(db.post.where_(|p| p.author.name == "Mia" && p.blog.name == "Rust").order_by(|p| p.blog.id));
    assert_eq!(
        posts.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."blog_id", "j0"."written_by", "j0"."editor_id", "j0"."title", "j0"."stars", "j1"."id", "j1"."name" FROM "posts" AS "j0" INNER JOIN "people" AS "j1" ON "j0"."written_by" = "j1"."id" LEFT JOIN "blogs" AS "j2" ON "j0"."blog_id" = "j2"."id" WHERE "j1"."name" = ? AND "j2"."name" = ? ORDER BY "j2"."id""#
    );
    let found = rows(&posts);
    assert_eq!(found.iter().map(|post| (post.id, post.author.name.as_str(), post.blog.is_none())).collect::<Vec<_>>(), [(1, "Mia", true), (2, "Mia", true)]);
    let blogs = query!(db.blog.where_(|b| b.owner.name == "Ann"));
    assert_eq!(
        blogs.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."owner_id", "j0"."name", "j0"."motto" FROM "blogs" AS "j0" LEFT JOIN "owners" AS "j1" ON "j0"."owner_id" = "j1"."id" WHERE "j1"."name" = ?"#
    );
    assert_eq!(rows(&blogs).len(), 2);
    assert_eq!(query!(db.blog.where_(|b| b.owner.name == "Ben")).single().execute().unwrap().name, "Empty");
    assert_eq!(query!(db.blog.where_(|b| b.owner.name == "Ann")).distinct().to_list().unwrap().len(), 2);
    assert_eq!(query!(db.blog.where_(|b| b.owner.name == "Ann")).find(2).execute().unwrap().unwrap().name, "SQL");
}

#[test]
fn every_operator_takes_navigations() {
    let db = open();
    // Grouping, with the key in the result, in `HAVING` and in the order.
    let stars = query!(db.post
        .group_by(|p| Some(p.blog.name))
        .where_(|g| g.sum(|p| p.stars) > 1 && g.key() != Some("Go"))
        .order_by(|g| g.key())
        .select(|g| (g.key(), g.max(|p| p.author.id), g.count())));
    assert_eq!(
        stars.to_sql(&Sqlite).sql,
        r#"SELECT "j1"."name", MAX("j2"."id"), COUNT(*) FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" INNER JOIN "people" AS "j2" ON "j0"."written_by" = "j2"."id" GROUP BY "j1"."name" HAVING SUM("j0"."stars") > ? AND ("j1"."name" <> ? OR "j1"."name" IS NULL) ORDER BY "j1"."name""#
    );
    assert_eq!(rows(&stars), [(None, 3, 1), (Some("Rust".into()), 2, 3), (Some("SQL".into()), 2, 1)]);
    assert_eq!(query!(db.post.group_by(|p| p.blog.owner.name)).count().execute().unwrap(), 2);

    // Aggregates and quantifiers.
    let sum = query!(db.post.sum(|p| p.author.id + p.stars));
    assert_eq!(sum.to_sql(&Sqlite).sql, r#"SELECT COALESCE(SUM("j1"."id" + "j0"."stars"), ?) FROM "posts" AS "j0" INNER JOIN "people" AS "j1" ON "j0"."written_by" = "j1"."id""#);
    assert_eq!(sum.execute().unwrap(), 29);
    assert_eq!(query!(db.post.order_by(|p| p.id).take(3).max(|p| p.author.name)).execute().unwrap().as_deref(), Some("Tom"));
    assert!(query!(db.post.all(|p| p.author.name != "Eve")).execute().unwrap());
    assert!(!query!(db.post.where_(|p| p.blog.owner.name == "Ben")).any().execute().unwrap());
    assert_eq!(query!(db.post.where_(|p| p.blog.owner.name == "Ann")).count().execute().unwrap(), 4);
    assert!(query!(db.post.select(|p| p.author.name)).contains("Zoe").execute().unwrap());
    assert_eq!(query!(db.post.max_by(|p| p.author.name)).execute().unwrap().unwrap().id, 6);

    // After a page and between other queries.
    let page = query!(db.post.order_by(|p| p.blog.name).then_by(|p| p.id).skip(1).take(3).where_(|p| p.author.name == "Mia"));
    assert_eq!(rows(&page).iter().map(|post| post.id).collect::<Vec<_>>(), [5, 1, 2]);
    let (good, own) = (query!(db.post.where_(|p| p.blog.name == "Rust" && p.stars > 3)), query!(db.post.where_(|p| p.blog.owner.name == "Ann" && p.author.id == 2)));
    let both = query!(good.union(&own).order_by(|p| p.blog.name).then_by_descending(|p| p.id).select(|p| (p.id, p.blog.name)));
    assert_eq!(rows(&both), [(3, "Rust".to_owned()), (1, "Rust".to_owned()), (4, "SQL".to_owned())]);
    assert_eq!(query!(good.intersect(&own).select(|p| p.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(db.post.select(|p| p.author.name).distinct()).count().execute().unwrap(), 3);

    // On SQL written by hand.
    let by_hand = query!(db.post.from_sql(sql!("SELECT * FROM posts WHERE stars > {}", 2)).where_(|p| p.blog.name == "Rust").select(|p| (p.id, p.author.name)));
    assert_eq!(rows(&by_hand).len(), 3);
}

#[test]
fn both_sides_of_a_join_have_navigations() {
    let db = open();
    let pairs = query!(db.post
        .left_join(&db.header, |p| p.blog.id, |h| h.blog.id)
        .where_(|(p, h)| p.author.name == "Mia" && h.blog.owner.name != "Ben")
        .order_by(|(p, _)| p.id)
        .select(|(p, h)| (p.id, Some(h.title), Some(h.blog.name))));
    let sql = pairs.to_sql(&Sqlite).sql;
    // A condition of a join can use the tables before it, so that the key of the right side is a subquery.
    assert_eq!(
        sql,
        r#"SELECT "j0"."id", "j1"."title", "j4"."name" FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j2" ON "j0"."blog_id" = "j2"."id" INNER JOIN "people" AS "j3" ON "j0"."written_by" = "j3"."id" LEFT JOIN "headers" AS "j1" ON "j2"."id" = (SELECT "t0"."id" FROM "blogs" AS "t0" WHERE "t0"."id" = "j1"."blog_id") LEFT JOIN "blogs" AS "j4" ON "j1"."blog_id" = "j4"."id" LEFT JOIN "owners" AS "j5" ON "j4"."owner_id" = "j5"."id" WHERE "j3"."name" = ? AND ("j5"."name" <> ? OR "j5"."name" IS NULL) ORDER BY "j0"."id""#
    );
    assert_eq!(rows(&pairs), [(1, Some("Welcome".into()), Some("Rust".into())), (2, Some("Welcome".into()), Some("Rust".into())), (5, Some("Gophers".into()), Some("Go".into()))]);
    // The rows of a join are the entities with what they require, and nothing else.
    let found = query!(db.comment.join(&db.post, |c| c.post_id, |p| p.id).where_(|(c, p)| c.post.blog.name == "Rust" && p.blog.owner.name == "Ann")).to_list().unwrap();
    assert_eq!(found.iter().map(|(comment, post)| (comment.id, post.id, post.author.name.as_str())).collect::<Vec<_>>(), [(1, 1, "Mia"), (2, 1, "Mia")]);
    // One name for a joined row, with the number of its table.
    let names = query!(db.comment.join(&db.post, |c| c.post_id, |p| p.id).where_(|row| row.1.blog.name == "SQL").select(|row| (row.0.text, row.1.author.name)));
    assert_eq!(rows(&names), [("Why".to_owned(), "Tom".to_owned())]);
}

// To many entities

#[test]
fn a_list_of_related_entities_is_a_query() {
    let db = open();
    let with_posts = query!(db.blog.where_(|b| b.posts.any()).select(|b| b.name));
    assert_eq!(with_posts.to_sql(&Sqlite).sql, r#"SELECT "name" FROM "blogs" WHERE EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id")"#);
    assert_eq!(rows(&with_posts), ["Rust", "SQL", "Go"]);
    let least = 3;
    let good = query!(db.blog.where_(|b| b.posts.where_(|p| p.stars > least && p.title != b.name).count() > 1).select(|b| b.name));
    assert_eq!(
        condition(&good.to_sql(&Sqlite).sql),
        r#"(SELECT COUNT(*) FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND "t0"."stars" > ? AND "t0"."title" <> "blogs"."name") > ?"#
    );
    assert_eq!(rows(&good), ["Rust"]);

    let numbers = query!(db.blog.order_by_descending(|b| b.posts.count()).then_by(|b| b.id).select(|b| (
        b.name,
        b.posts.count(),
        b.posts.sum(|p| p.stars),
        b.posts.max(|p| p.stars),
        b.posts.order_by_descending(|p| p.stars).select(|p| p.title).first_or_default(),
        b.posts.all(|p| p.stars > 1),
    )));
    let row = |name: &str, count, sum, max, best: Option<&str>, all| (name.to_owned(), count, sum, max, best.map(str::to_owned), all);
    assert_eq!(
        rows(&numbers),
        [
            row("Rust", 3, 12, Some(5), Some("Traits"), true),
            row("SQL", 1, 2, Some(2), Some("Joins"), true),
            row("Go", 1, 1, Some(1), Some("Channels"), false),
            row("Empty", 0, 0, None, None, true)
        ]
    );
    let edited = query!(db.person.where_(|p| p.edited.select(|e| e.author_id).contains(&p.id)).select(|p| p.name));
    assert_eq!(condition(&edited.to_sql(&Sqlite).sql), r#""id" IN (SELECT "t0"."written_by" FROM "posts" AS "t0" WHERE "t0"."editor_id" = "people"."id")"#);
    assert_eq!(rows(&edited), ["Tom"]);
    let any = query!(db.person.where_(|p| p.written.concat(p.edited).where_(|q| q.title == "Traits").any()).order_by(|p| p.id).select(|p| p.name));
    assert_eq!(rows(&any), ["Mia", "Tom"]);
    let second = query!(db.blog.where_(|b| b.posts.order_by(|p| p.id).skip(1).take(1).where_(|p| p.stars == 3).any()).select(|b| b.id));
    assert_eq!(rows(&second), [1]);
}

#[test]
fn navigations_go_on_from_each_other() {
    let db = open();
    // To one, and from there to many: the other posts of the same blog.
    let others = query!(db.post.where_(|p| p.blog.posts.where_(|q| q.id != p.id && q.stars > p.stars).any()).select(|p| p.id));
    assert_eq!(
        others.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id" FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" WHERE EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "j1"."id" AND "t0"."id" <> "j0"."id" AND "t0"."stars" > "j0"."stars")"#
    );
    assert_eq!(rows(&others), [2, 3]);
    // To many, and from there to one.
    let by_tom = query!(db.blog.where_(|b| b.posts.where_(|p| p.author.name == "Tom" && p.stars > b.id).any()).select(|b| b.name));
    assert_eq!(
        condition(&by_tom.to_sql(&Sqlite).sql),
        r#"EXISTS (SELECT 1 FROM "posts" AS "t0" INNER JOIN "people" AS "t1" ON "t0"."written_by" = "t1"."id" WHERE "t0"."blog_id" = "blogs"."id" AND "t1"."name" = ? AND "t0"."stars" > "blogs"."id")"#
    );
    assert_eq!(rows(&by_tom), ["Rust"]);
    // Many of many, where the innermost one uses the outermost entity and its navigations.
    let owners = query!(db.owner.where_(|o| o.blogs.where_(|b| b.posts.where_(|p| p.comments.where_(|c| c.text != o.name && p.author.name != b.owner.name).count() > 1).any()).any()).select(|o| o.name));
    assert_eq!(rows(&owners), ["Ann"]);
    let texts = query!(db.comment.order_by(|c| c.id).select(|c| (c.id, c.post.blog.owner.blogs.count(), c.post.author.written.min(|p| p.title))));
    let row = |id, blogs, first: &str| (id, blogs, Some(first.to_owned()));
    assert_eq!(rows(&texts), [row(1, 2, "Channels"), row(2, 2, "Channels"), row(3, 2, "Async"), row(4, 0, "Notes")]);
    // The entity of an outer closure, in a query of another table.
    let same = query!(db.comment.where_(|c| db.person.where_(|p| p.name == c.post.author.name && p.edited.where_(|e| e.blog == c.post.blog).any()).any()).select(|c| c.id));
    assert_eq!(rows(&same), [1, 2, 3]);
    let sql = same.to_sql(&Sqlite).sql;
    assert!(sql.ends_with(r#"AND EXISTS (SELECT 1 FROM "posts" AS "t1" LEFT JOIN "blogs" AS "t2" ON "t1"."blog_id" = "t2"."id" WHERE "t1"."editor_id" = "t0"."id" AND ("t2"."id" = "j3"."id" OR "t2"."id" IS NULL AND "j3"."id" IS NULL)))"#), "{sql}");
}

// Changes

#[test]
fn changes_find_their_rows_by_navigations() {
    let db = open();
    let of_ann = query!(db.post.where_(|p| p.blog.owner.name == "Ann"));
    let delete = of_ann.to_delete_sql(&Sqlite);
    let ids = r#"(SELECT "j0"."id" FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" LEFT JOIN "owners" AS "j2" ON "j1"."owner_id" = "j2"."id" WHERE "j2"."name" = ?)"#;
    assert_eq!(delete.sql, format!(r#"DELETE FROM "posts" WHERE "id" IN {ids}"#));

    // A value is a subquery, which every database takes.
    let update = query!(of_ann.to_update_sql(&Postgres, |p| (p.title.set(p.blog.name + ": " + p.title), p.stars.set(p.blog.posts.sum(|q| q.stars)))));
    assert_eq!(
        update.sql,
        format!(
            r#"UPDATE "posts" SET "title" = COALESCE((SELECT "t0"."name" FROM "blogs" AS "t0" WHERE "t0"."id" = "posts"."blog_id"), $1) || $2 || "title", "stars" = (SELECT COALESCE(CAST(SUM("t1"."stars") AS BIGINT), $3) FROM "posts" AS "t1" WHERE "t1"."blog_id" = (SELECT "t2"."id" FROM "blogs" AS "t2" WHERE "t2"."id" = "posts"."blog_id")) WHERE "id" IN {}"#,
            ids.replace('?', "$4")
        )
    );
    let changed = query!(of_ann.execute_update(|p| (p.title.set(p.blog.name + ": " + p.title), p.stars.set(p.blog.posts.sum(|q| q.stars))))).unwrap();
    assert_eq!(changed, 4);
    let titles = query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.stars))).to_list().unwrap();
    let expected = [("Rust: Traits", 12), ("Rust: Macros", 12), ("Rust: Async", 12), ("SQL: Joins", 2), ("Channels", 1), ("Notes", 4)];
    assert_eq!(titles, expected.map(|(title, stars)| (title.to_owned(), stars)));

    // Statements of an update closure choose what to set.
    let shout = true;
    query!(db.post.where_(|p| p.blog == None).execute_update(|p, s| {
        if shout {
            s.set(p.title, p.author.name.to_uppercase());
        }
    }))
    .unwrap();
    assert_eq!(query!(db.post.where_(|p| p.id == 6).select(|p| p.title)).single().execute().unwrap(), "ZOE");
    assert_eq!(query!(db.comment.where_(|c| c.post.blog.owner.name == "Ann")).execute_delete().unwrap(), 3);
    assert_eq!(db.comment.count().execute().unwrap(), 1);
}

#[test]
fn a_table_without_a_key_is_changed_in_place() {
    #[derive(Entity)]
    #[entity(table = "visits")]
    struct Visit {
        #[entity(foreign_key = Blog)]
        blog_id: i64,
        visitor: String,
        blog: Option<Blog>,
    }

    let visits = query!(Visit::query().where_(|v| v.blog.owner.name == "Ann" || v.blog.posts.any()));
    assert_eq!(
        visits.to_delete_sql(&Sqlite).sql,
        r#"DELETE FROM "visits" WHERE (SELECT "t1"."name" FROM "blogs" AS "t0" LEFT JOIN "owners" AS "t1" ON "t0"."owner_id" = "t1"."id" WHERE "t0"."id" = "visits"."blog_id") = ? OR EXISTS (SELECT 1 FROM "posts" AS "t2" WHERE "t2"."blog_id" = (SELECT "t3"."id" FROM "blogs" AS "t3" WHERE "t3"."id" = "visits"."blog_id"))"#
    );
    let db = open();
    db.source().lock().execute_batch("CREATE TABLE visits (blog_id INTEGER NOT NULL, visitor TEXT NOT NULL); INSERT INTO visits VALUES (1, 'a'), (3, 'b'), (4, 'c');").unwrap();
    let connection = db.source().lock();
    assert_eq!(query!(visits.execute_update_on(&*connection, |v| v.visitor.set(v.blog.name))).unwrap(), 2);
    let names = Visit::query().to_list_on(&*connection).unwrap().into_iter().map(|visit| visit.visitor).collect::<Vec<_>>();
    assert_eq!(names, ["Rust", "Go", "c"]);
    assert_eq!(visits.execute_delete_on(&*connection).unwrap(), 2);
}

#[test]
fn a_key_of_several_columns_joins_on_all_of_them() {
    #[derive(Entity)]
    #[entity(table = "seats")]
    struct Seat {
        #[entity(key)]
        hall: String,
        #[entity(key)]
        number: i64,
        price: i64,
        bookings: Vec<Booking>,
    }

    #[derive(Entity)]
    #[entity(table = "bookings", foreign_key(hall, number, references = Seat))]
    struct Booking {
        id: i64,
        hall: String,
        number: i64,
        seat: Option<Seat>,
    }

    let bookings = query!(Booking::query().where_(|b| b.seat.price > 5 && b.seat.bookings.where_(|other| other.id != b.id).any()).select(|b| b.id));
    assert_eq!(
        bookings.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id" FROM "bookings" AS "j0" LEFT JOIN "seats" AS "j1" ON "j0"."hall" = "j1"."hall" AND "j0"."number" = "j1"."number" WHERE "j1"."price" > ? AND EXISTS (SELECT 1 FROM "bookings" AS "t0" WHERE "t0"."hall" = "j1"."hall" AND "t0"."number" = "j1"."number" AND "t0"."id" <> "j0"."id")"#
    );
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE seats (hall TEXT, number INTEGER, price INTEGER, PRIMARY KEY (hall, number)); CREATE TABLE bookings (id INTEGER PRIMARY KEY, hall TEXT NOT NULL, number INTEGER NOT NULL);
             INSERT INTO seats VALUES ('A', 1, 9), ('A', 2, 9), ('B', 1, 1); INSERT INTO bookings VALUES (1, 'A', 1), (2, 'B', 1), (3, 'A', 1), (4, 'A', 2), (5, 'B', 1), (6, 'C', 1);",
        )
        .unwrap();
    assert_eq!(bookings.to_list_on(&connection).unwrap(), [1, 3]);
    assert_eq!(query!(Booking::query().where_(|b| Some(b.seat.hall) == None).select(|b| b.id)).to_list_on(&connection).unwrap(), [6]);
}

// Includes

#[test]
fn an_include_filters_by_navigations() {
    let db = open();
    let blogs = query!(db.blog
        .include(|b| b.posts.where_(|p| p.author.name == "Mia" && p.comments.any()).order_by(|p| p.editor.name).take(5))
        .where_(|b| b.owner.name == "Ann")
        .order_by_descending(|b| b.posts.count()))
    .to_list()
    .unwrap();
    assert_eq!(blogs.iter().map(|blog| (blog.id, blog.posts.iter().map(|post| (post.id, post.author.name.as_str())).collect())).collect::<Vec<(i64, Vec<_>)>>(), [(1, vec![(1, "Mia")]), (2, vec![])]);
    let person = query!(db.person.include(|p| p.written.where_(|w| w.blog.name == "Rust"))).first().execute().unwrap();
    assert_eq!(person.written.iter().map(|post| post.id).collect::<Vec<_>>(), [1, 2]);
}

// Query filters

/// The context of one owner, who sees no archived blogs.
#[derive(DbContext)]
struct Filtered<S: DataSource> {
    owner: Table<Owner, S>,
    blog: Table<Blog, S>,
    post: Table<Post, S>,
    person: Table<Person, S>,
    comment: Table<Comment, S>,
}

impl<S: DataSource> OnModelCreating for Filtered<S> {
    fn on_model_creating(&mut self) {
        query!(self.blog.has_query_filter("Go", |b| b.name != "Go").has_query_filter("Motto", |b| b.motto == None));
        query!(self.post.has_query_filter("Blog", |p| p.blog.is_some()));
    }
}

fn open_filtered() -> Filtered<Shared> {
    Filtered::new(open().source().clone())
}

#[test]
fn navigations_have_the_query_filters_of_their_table() {
    let db = open_filtered();
    let filtered = r#"(SELECT "id", "owner_id", "name", "motto" FROM "blogs" WHERE "name" <> ? AND "motto" IS NULL)"#;
    // In a condition, and in the filter of the table that it starts from.
    let comments = query!(db.comment.where_(|c| c.post.blog.name != "SQL").order_by(|c| c.id).select(|c| c.id));
    let sql = comments.to_sql(&Sqlite).sql;
    assert!(sql.contains(&format!(r#"LEFT JOIN {filtered} AS "j2" ON "j1"."blog_id" = "j2"."id" WHERE"#)), "{sql}");
    assert!(sql.contains(&format!(r#"LEFT JOIN (SELECT "j0"."id", "j0"."blog_id", "j0"."written_by", "j0"."editor_id", "j0"."title", "j0"."stars" FROM "posts" AS "j0" LEFT JOIN {filtered} AS "j1" ON "j0"."blog_id" = "j1"."id" WHERE "j1"."id" IS NOT NULL) AS "j1" ON "j0"."post_id" = "j1"."id""#)), "{sql}");
    assert_eq!(rows(&comments), [1, 2, 3, 4]);
    assert_eq!(rows(&query!(db.comment.where_(|c| c.post.is_some()).order_by(|c| c.id).select(|c| c.id))), [1, 2]);
    assert_eq!(rows(&query!(db.post.order_by(|p| p.id).select(|p| p.id))), [1, 2, 3]);

    // A list of related entities, also one of an entity around it.
    let owners = query!(db.owner.order_by(|o| o.id).select(|o| (o.blogs.count(), o.blogs.where_(|b| b.posts.where_(|p| p.blog.owner_id == Some(o.id)).any()).count())));
    assert_eq!(rows(&owners), [(1, 1), (1, 0)]);
    let nested = query!(db.owner.where_(|o| db.person.where_(|p| o.blogs.where_(|b| b.id > p.id).count() == 1).count() == 3).select(|o| o.name));
    assert_eq!(rows(&nested), ["Ben"]);
    assert_eq!(query!(db.owner.sum(|o| o.blogs.count() as i64)).execute().unwrap(), 2);
    let page = query!(db.owner.order_by(|o| o.id).take(2).select(|o| o.id).where_(|o| o.blogs.any())).ignore_query_filters_named(["Go"]);
    assert_eq!(rows(&page), [1, 2]);

    // After a `select` and a page, a union and an aggregate of a page.
    let ids = query!(db.owner.order_by(|o| o.id).select(|o| o.id));
    assert_eq!(rows(&query!(ids.take(2).where_(|o| o.blogs.count() == 1))), [1, 2]);
    assert_eq!(rows(&query!(ids.union(&ids).where_(|o| o.blogs.count() == 1).order_by(|o| o.id))), [1, 2]);
    assert_eq!(query!(ids.take(2).sum(|o| o.blogs.count())).execute().unwrap(), 2);

    // And in changes.
    query!(db.comment.execute_update(|c| c.text.set(c.post.title.to_uppercase() + "!"))).unwrap();
    assert_eq!(query!(db.comment.order_by(|c| c.id).select(|c| c.text)).to_list().unwrap(), ["TRAITS!", "TRAITS!", "!", "!"]);
    assert_eq!(query!(db.comment.where_(|c| c.post.blog.name != "Rust")).execute_delete().unwrap(), 2);
}

#[test]
fn a_query_leaves_out_the_filters_of_its_navigations() {
    let db = open_filtered();
    let all = query!(db.owner.ignore_query_filters().order_by(|o| o.id).select(|o| (o.blogs.count(), o.blogs.select(|b| b.posts.count() as i64).max(|b| b.id))));
    let filters = |sql: &str| sql.matches("motto").count() + sql.matches(r#""name" <>"#).count();
    assert_eq!(filters(&all.to_sql(&Sqlite).sql), 0, "{}", all.to_sql(&Sqlite).sql);
    // Whether the filters are left out before or after the closure.
    let counts = query!(db.owner.order_by(|o| o.id).select(|o| o.blogs.count()));
    assert_eq!(rows(&counts), [1, 1]);
    assert_eq!(rows(&counts.ignore_query_filters()), [2, 1]);
    assert_eq!(rows(&counts.ignore_query_filters_named(["Motto"])), [2, 1]);
    assert_eq!(rows(&counts.ignore_query_filters_named(["Go", "SQL"])), [1, 1]);
    assert_eq!(counts.ignore_query_filters_named(["Motto"]).to_sql(&Sqlite).params, [Value::Text("Go".into())]);
    // One list alone.
    let some = query!(db.owner.order_by(|o| o.id).select(|o| (o.blogs.count(), o.blogs.ignore_query_filters().count(), o.blogs.take(9).ignore_query_filters_named(["Motto"]).count())));
    assert_eq!(rows(&some), [(1, 2, 2), (1, 1, 1)]);
    // The filter of a post uses its blog, which has filters of its own.
    let posts = query!(db.post.order_by(|p| p.id).select(|p| p.id));
    assert_eq!(rows(&posts.ignore_query_filters_named(["Motto"])), [1, 2, 3, 4]);
    assert_eq!(rows(&posts.ignore_query_filters_named(["Blog"])), [1, 2, 3, 4, 5, 6]);
    assert_eq!(rows(&posts.ignore_query_filters_named(["Go", "Motto"])), [1, 2, 3, 4, 5]);
}

#[test]
#[should_panic(expected = "the query filter of `blogs` leads back to `blogs` through navigations")]
fn filters_that_reach_each_other_panic() {
    #[derive(DbContext)]
    struct Endless<S: DataSource> {
        blog: Table<Blog, S>,
        post: Table<Post, S>,
    }

    impl<S: DataSource> OnModelCreating for Endless<S> {
        fn on_model_creating(&mut self) {
            query!(self.blog.has_query_filter("Posts", |b| b.posts.any()));
            query!(self.post.has_query_filter("Blog", |p| p.stars > 1 && p.comments.where_(|c| c.post.blog.name == p.title).any()));
        }
    }

    Endless::new(open().source().clone());
}

#[test]
fn filters_may_use_the_same_navigations() {
    #[derive(DbContext)]
    struct Shown<S: DataSource> {
        blog: Table<Blog, S>,
        post: Table<Post, S>,
        comment: Table<Comment, S>,
    }

    impl<S: DataSource> OnModelCreating for Shown<S> {
        fn on_model_creating(&mut self) {
            query!(self.blog.has_query_filter("Owner", |b| b.owner.name == "Ann"));
            query!(self.post.has_query_filter("Blog", |p| p.blog != None && p.blog.id < 9));
            query!(self.comment.has_query_filter("Post", |c| c.post != None && c.post.blog != None));
        }
    }

    let db = Shown::new(open().source().clone());
    assert_eq!(query!(db.comment.order_by(|c| c.id).select(|c| c.id)).to_list().unwrap(), [1, 2, 3]);
    assert_eq!(db.post.count().execute().unwrap(), 4);
}

// Asynchronous, and for other translators

#[tokio::test]
async fn navigations_run_asynchronously() {
    let db = Db::new(SharedConnection::<SqliteConnection>::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.execute_sql_async(RawSql::trusted(ROWS)).await.unwrap();
    let titles = query!(db.post.where_(|p| p.blog.owner.name == "Ann" && p.comments.any()).order_by(|p| p.id).select(|p| (p.title, p.author.name))).to_list_async().await.unwrap();
    assert_eq!(titles, [("Traits".to_owned(), "Mia".to_owned()), ("Joins".to_owned(), "Tom".to_owned())]);
    let post = query!(db.post.where_(|p| p.blog.name == "Go")).single_async().await.unwrap();
    assert_eq!((post.id, post.author.name.as_str()), (5, "Mia"));
    assert_eq!(query!(db.blog.sum_async(|b| b.posts.sum(|p| p.stars))).await.unwrap(), 15);
    assert!(query!(db.blog.all_async(|b| b.owner == None || b.owner.id < 3)).await.unwrap());
    assert_eq!(query!(db.post.where_(|p| p.blog.name == "Rust").execute_update_async(|p| p.title.set(p.blog.name))).await.unwrap(), 3);
    assert_eq!(query!(db.comment.where_(|c| c.post.title == "Rust")).execute_delete_async().await.unwrap(), 2);
}

#[test]
fn a_translator_finds_columns_of_joined_tables() {
    struct Columns;

    impl Translator for Columns {
        type Output = (Option<Node>, Option<u8>);

        fn translate(&self, statement: Statement<'_>) -> Self::Output {
            match statement {
                Statement::Select(model) | Statement::Count(model) | Statement::Exists(model) => (model.filter.clone(), model.returned_tables),
                _ => (None, None),
            }
        }
    }

    let found = query!(Blog::query().where_(|b| b.owner.id == b.id));
    let (Some(Node::Binary(_, left, right)), returned) = found.translate(&Columns) else { panic!("a condition") };
    assert!(matches!((&*left, &*right), (Node::Column { table: Some(1), name: "id", nullable: true, .. }, Node::Column { table: None, name: "id", nullable: false, .. })), "{left:?} {right:?}");
    assert_eq!(returned, Some(1));
    assert_eq!(found.count().translate(&Columns), found.any().translate(&Columns));
    // The model of the query keeps the navigation, and the translators of this crate join it there too.
    assert!(matches!(&found.model().filter, Some(Node::Binary(_, left, _)) if matches!(&**left, Node::Related { name: "id", .. })));
    assert_eq!(Sqlite.translate(Statement::Select(found.model())), found.to_sql(&Sqlite));
    assert_eq!(SeaQuery.translate(Statement::Select(found.model())).to_string(SqliteQueryBuilder), found.translate(&SeaQuery).to_string(SqliteQueryBuilder));
}
