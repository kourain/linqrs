//! Query filters: `has_query_filter` and `ignore_query_filters`, like `HasQueryFilter` and
//! `IgnoreQueryFilters` in Entity Framework.

use futures_util::StreamExt;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{DataSource, DbContext, Entity, OnModelCreating, Postgres, QueryError, SeaQuery, SharedConnection, Sqlite, Table, Value};
use linqrs::{query, sql};
use sea_query::SqliteQueryBuilder;

const SCHEMA: &str = "
    CREATE TABLE blogs (id INTEGER PRIMARY KEY, tenant_id INTEGER NOT NULL, name TEXT NOT NULL, is_deleted INTEGER NOT NULL);
    CREATE TABLE posts (id INTEGER PRIMARY KEY, blog_id INTEGER NOT NULL, title TEXT NOT NULL, stars INTEGER, is_deleted INTEGER NOT NULL);
    CREATE TABLE tags (id INTEGER PRIMARY KEY, post_id INTEGER NOT NULL, name TEXT NOT NULL);
    INSERT INTO blogs VALUES (1, 1, 'Rust', 0), (2, 1, 'Old', 1), (3, 2, 'Go', 0), (4, 1, 'SQL', 0);
    INSERT INTO posts VALUES (1, 1, 'Traits', 5, 0), (2, 1, 'Draft', NULL, 1), (3, 2, 'Lost', 3, 0), (4, 3, 'Channels', 4, 0), (5, 1, 'Macros', NULL, 0);
    INSERT INTO tags VALUES (1, 1, 'types'), (2, 2, 'todo'), (3, 5, 'syntax');
";

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    tenant_id: i64,
    name: String,
    is_deleted: bool,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    blog_id: i64,
    title: String,
    stars: Option<i64>,
    is_deleted: bool,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tags")]
struct Tag {
    id: i64,
    post_id: i64,
    name: String,
}

/// The context of one tenant, on any source.
#[derive(DbContext)]
struct Db<S: DataSource> {
    blog: Table<Blog, S>,
    post: Table<Post, S>,
    tag: Table<Tag, S>,
    tenant: i64,
}

impl<S: DataSource> OnModelCreating for Db<S> {
    fn on_model_creating(&mut self) {
        query!(self
            .blog
            .has_query_filter("SoftDeletion", |b| !b.is_deleted)
            .has_query_filter("Tenant", |b| b.tenant_id == self.tenant));
        query!(self.post.has_query_filter("SoftDeletion", |p| !p.is_deleted));
    }
}

impl<S: DataSource> Db<S> {
    fn of_tenant(source: S, tenant: i64) -> Self {
        let mut db = Self::new(source);
        db.set_tenant(tenant);
        db
    }

    fn set_tenant(&mut self, tenant: i64) {
        self.tenant = tenant;
        self.on_model_creating();
    }
}

fn open() -> Db<SharedConnection<rusqlite::Connection>> {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    Db::of_tenant(SharedConnection::new(connection), 1)
}

async fn open_async() -> Db<SharedConnection<SqliteConnection>> {
    let db = Db::of_tenant(SharedConnection::connect("sqlite::memory:").await.unwrap(), 1);
    db.execute_sql_async(linqrs::query::RawSql::trusted(SCHEMA)).await.unwrap();
    db
}

fn number<S>(db: &Db<S>, text: &'static str) -> i64
where
    S: DataSource,
    S::Target: linqrs::query::Executor,
{
    db.sql_query(linqrs::query::RawSql::trusted(text)).single().execute().unwrap()
}

/// What a panic says.
fn panic_of<T>(run: impl FnOnce() -> T) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err().expect("a panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string)).unwrap()
}

// Declaring filters

#[test]
fn new_declares_the_filters_of_a_context() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    let db = Db::new(&connection);
    assert_eq!(db.blog.to_sql(&Sqlite).params, [Value::Int(0)]);
    assert_eq!(db.post.to_delete_sql(&Sqlite).sql, r#"DELETE FROM "posts" WHERE NOT "is_deleted""#);
}

#[test]
fn every_query_of_a_table_applies_its_filters() {
    let db = open();
    let blogs = db.blog.to_sql(&Postgres);
    assert_eq!(blogs.sql, r#"SELECT "id", "tenant_id", "name", "is_deleted" FROM "blogs" WHERE NOT "is_deleted" AND "tenant_id" = $1"#);
    assert_eq!(blogs.params, [Value::Int(1)]);
    // What the query adds comes after them, also when it is an `OR`.
    let named = query!(db.blog.where_(|b| b.name == "Go" || b.name == "SQL").where_(|b| b.id > 0).order_by(|b| b.name).select(|b| b.name));
    assert_eq!(
        named.to_sql(&Postgres).sql,
        r#"SELECT "name" FROM "blogs" WHERE NOT "is_deleted" AND "tenant_id" = $1 AND ("name" = $2 OR "name" = $3) AND "id" > $4 ORDER BY "name""#
    );
    assert_eq!(named.to_list().unwrap(), ["SQL"]);

    // A table without filters is as it was.
    assert_eq!(db.tag.to_sql(&Postgres), Tag::query().to_sql(&Postgres));
    // Nor does a query that knows no context have any.
    assert_eq!(Blog::query().with_source(db.source().clone()).count().execute().unwrap(), 4);
}

#[test]
fn values_of_a_query_are_those_of_the_rows_it_shows() {
    let db = open();
    assert_eq!(db.blog.count().execute().unwrap(), 2);
    assert_eq!(db.post.long_count().execute().unwrap(), 4);
    assert!(!query!(db.blog.where_(|b| b.is_deleted)).any().execute().unwrap());
    assert!(query!(db.blog.all(|b| b.tenant_id == 1 && !b.is_deleted)).execute().unwrap());
    assert_eq!(query!(db.post.sum(|p| p.id)).execute().unwrap(), 13);
    assert_eq!(query!(db.post.max(|p| p.title)).execute().unwrap().as_deref(), Some("Traits"));
    assert!(!query!(db.blog.select(|b| b.name)).contains("Old").execute().unwrap());
    assert!(!query!(db.post.select(|p| p.stars)).contains(&Some(9)).execute().unwrap());
    assert_eq!(query!(db.blog.order_by_descending(|b| b.id)).first().execute().unwrap().name, "SQL");
    assert!(matches!(query!(db.blog.where_(|b| b.name == "Go")).single().execute(), Err(QueryError::NoElements)));
    assert_eq!(query!(db.post.min_by(|p| p.title)).execute().unwrap().unwrap().title, "Channels");
    let counts = query!(db.post.group_by(|p| p.blog_id).order_by(|g| g.key()).select(|g| (g.key(), g.count())));
    assert_eq!(counts.to_list().unwrap(), [(1, 2), (2, 1), (3, 1)]);
    let mut names = Vec::new();
    query!(db.blog.order_by(|b| b.id)).for_each(|blog| names.push(blog.name)).unwrap();
    assert_eq!(names, ["Rust", "SQL"]);
    // The filter comes before the page, and before the rows are combined.
    assert_eq!(query!(db.blog.order_by(|b| b.id).skip(1).take(1).where_(|b| b.id > 0).select(|b| b.name)).to_list().unwrap(), ["SQL"]);
    assert_eq!(db.blog.concat(&db.blog).count().execute().unwrap(), 4);
    assert_eq!(query!(db.blog.select(|b| b.id)).except(query!(db.post.select(|p| p.blog_id))).to_list().unwrap(), [4]);
    assert_eq!(db.source().batch((&db.blog, db.post.count())).unwrap().1, 4);
}

#[test]
fn a_filter_of_the_same_name_takes_the_place_of_the_first() {
    let mut db = open();
    db.set_tenant(2);
    assert_eq!(db.blog.to_sql(&Sqlite).params, [Value::Int(2)]);
    assert_eq!(query!(db.blog.select(|b| b.name)).to_list().unwrap(), ["Go"]);
    // The filters stay in the order of their first declaration.
    query!(db.blog.has_query_filter("SoftDeletion", |b| b.is_deleted));
    assert_eq!(db.blog.to_sql(&Sqlite).sql, r#"SELECT "id", "tenant_id", "name", "is_deleted" FROM "blogs" WHERE "is_deleted" AND "tenant_id" = ?"#);

    // A field has filters of its own, whatever another table of the same entity has.
    let mut deleted = Table::<Blog, _>::from_source(db.source().clone());
    query!(deleted.has_query_filter("Deleted", |b| b.is_deleted));
    assert_eq!(query!(deleted.select(|b| b.name)).to_list().unwrap(), ["Old"]);
}

#[test]
fn a_filter_treats_null_as_c_sharp_does() {
    let mut db = open();
    query!(db.post.has_query_filter("Stars", |p| p.stars != Some(5)));
    assert_eq!(db.post.to_sql(&Sqlite).sql, r#"SELECT "id", "blog_id", "title", "stars", "is_deleted" FROM "posts" WHERE NOT "is_deleted" AND ("stars" <> ? OR "stars" IS NULL)"#);
    assert_eq!(query!(db.post.order_by(|p| p.id).select(|p| p.id)).to_list().unwrap(), [3, 4, 5]);
}

#[test]
fn a_filter_is_for_a_table() {
    let message = "`has_query_filter` is for a table: call it on the field of the context, not on a query that `where_`, `take` or another operator returned";
    let db = open();
    for mut query in [query!(db.blog.where_(|b| b.id > 1)), db.blog.take(1), db.blog.distinct(), db.blog.union(&db.blog), db.blog.from_sql(sql!("SELECT * FROM blogs"))] {
        assert_eq!(panic_of(|| query!(query.has_query_filter("Tenant", |b| b.tenant_id == 1)).count()), message);
    }
    // A table keeps its settings.
    let mut untracked = db.blog.as_no_tracking();
    query!(untracked.has_query_filter("Tenant", |b| b.tenant_id == 2));
    assert_eq!((untracked.to_list().unwrap().len(), db.source().tracked_count()), (1, 0));
}

// Ignoring filters

#[test]
fn filters_are_ignored_together_or_by_name() {
    let db = open();
    let all = query!(db.blog.where_(|b| b.id > 1).order_by(|b| b.id).select(|b| b.name));
    assert_eq!(all.to_list().unwrap(), ["SQL"]);
    assert_eq!(all.ignore_query_filters().to_list().unwrap(), ["Old", "Go", "SQL"]);
    assert_eq!(all.ignore_query_filters_named(["SoftDeletion"]).to_list().unwrap(), ["Old", "SQL"]);
    assert_eq!(all.ignore_query_filters_named(&["Tenant".to_owned()]).to_list().unwrap(), ["Go", "SQL"]);
    assert_eq!(all.ignore_query_filters_named(["Tenant", "SoftDeletion"]).to_sql(&Sqlite), all.ignore_query_filters().to_sql(&Sqlite));
    assert_eq!(all.ignore_query_filters_named(["Tenants"]).to_sql(&Sqlite), all.to_sql(&Sqlite));
    assert_eq!(all.ignore_query_filters_named([""; 0]).to_sql(&Sqlite), all.to_sql(&Sqlite));

    // Where it is called makes no difference.
    let unfiltered = query!(Blog::query().where_(|b| b.id > 1).order_by(|b| b.id).select(|b| b.name)).to_sql(&Sqlite);
    assert_eq!(all.ignore_query_filters().to_sql(&Sqlite), unfiltered);
    assert_eq!(query!(db.blog.ignore_query_filters().where_(|b| b.id > 1).order_by(|b| b.id).select(|b| b.name)).to_sql(&Sqlite), unfiltered);
    // The table keeps its filters.
    assert_eq!(db.blog.count().execute().unwrap(), 2);
    assert_eq!(db.blog.ignore_query_filters().find(2).execute().unwrap().unwrap().name, "Old");
}

#[test]
fn filters_go_from_inside_a_query() {
    let db = open();
    let paged = query!(db.blog.order_by(|b| b.id).take(2).where_(|b| b.id > 1).select(|b| b.name));
    assert_eq!(paged.to_list().unwrap(), ["SQL"]);
    assert_eq!(paged.ignore_query_filters().to_list().unwrap(), ["Old"]);
    let combined = query!(db.blog.where_(|b| b.id < 3)).union(query!(db.blog.where_(|b| b.id > 2)));
    assert_eq!((combined.count().execute().unwrap(), combined.ignore_query_filters().count().execute().unwrap()), (2, 4));
    let counts = query!(db.post.group_by(|p| p.blog_id).where_(|g| g.count() > 2).select(|g| g.key()));
    assert_eq!((counts.to_list().unwrap(), counts.ignore_query_filters().to_list().unwrap()), (vec![], vec![1]));
}

// Joins and includes

#[test]
fn each_side_of_a_join_has_its_filters() {
    let db = open();
    let joined = query!(db.blog.join(&db.post, |b| b.id, |p| p.blog_id).order_by(|(_, p)| p.id).select(|(b, p)| (b.name, p.title)));
    let sql = joined.to_sql(&Sqlite);
    assert_eq!(
        sql.sql,
        r#"SELECT "j0"."name", "j1"."title" FROM (SELECT "id", "tenant_id", "name", "is_deleted" FROM "blogs" WHERE NOT "is_deleted" AND "tenant_id" = ?) AS "j0" INNER JOIN (SELECT "id", "blog_id", "title", "stars", "is_deleted" FROM "posts" WHERE NOT "is_deleted") AS "j1" ON "j0"."id" = "j1"."blog_id" ORDER BY "j1"."id""#
    );
    let rows = |rows: &[(&str, &str)]| rows.iter().map(|(blog, post)| (blog.to_string(), post.to_string())).collect::<Vec<_>>();
    assert_eq!(joined.to_list().unwrap(), rows(&[("Rust", "Traits"), ("Rust", "Macros")]));

    // Without filters, both sides are the tables again.
    let all = joined.ignore_query_filters();
    assert_eq!(all.to_sql(&Sqlite), query!(Blog::query().join(Post::query(), |b| b.id, |p| p.blog_id).order_by(|(_, p)| p.id).select(|(b, p)| (b.name, p.title))).to_sql(&Sqlite));
    assert_eq!(all.to_list().unwrap(), rows(&[("Rust", "Traits"), ("Rust", "Draft"), ("Old", "Lost"), ("Go", "Channels"), ("Rust", "Macros")]));
    assert_eq!(joined.ignore_query_filters_named(["SoftDeletion"]).to_list().unwrap(), rows(&[("Rust", "Traits"), ("Rust", "Draft"), ("Old", "Lost"), ("Rust", "Macros")]));

    // One side alone, and a table that is joined later.
    let with_drafts = query!(db.blog.join(db.post.ignore_query_filters(), |b| b.id, |p| p.blog_id));
    assert_eq!(with_drafts.count().execute().unwrap(), 3);
    let later = query!(db.blog.ignore_query_filters().join(&db.post, |b| b.id, |p| p.blog_id));
    assert_eq!(later.count().execute().unwrap(), 4);

    // An outer join has no match in a row that is filtered out.
    let blogs = query!(db.post.left_join(&db.blog, |p| p.blog_id, |b| b.id).order_by(|(p, _)| p.id)).to_list().unwrap();
    assert_eq!(blogs.into_iter().map(|(post, blog)| (post.id, blog.map(|blog| blog.id))).collect::<Vec<_>>(), [(1, Some(1)), (3, None), (4, None), (5, Some(1))]);
    let posts = query!(db.blog.right_join(&db.post, |b| b.id, |p| p.blog_id).order_by(|(_, p)| p.id)).to_list().unwrap();
    assert_eq!(posts.into_iter().map(|(blog, post)| (blog.map(|blog| blog.id), post.id)).collect::<Vec<_>>(), [(Some(1), 1), (None, 3), (None, 4), (Some(1), 5)]);
    let three = query!(db.blog.join(&db.post, |b| b.id, |p| p.blog_id).join(&db.tag, |(_, p)| p.id, |t| t.post_id).order_by(|(_, t)| t.id).select(|(_, t)| t.name));
    assert_eq!((three.to_list().unwrap(), three.ignore_query_filters().count().execute().unwrap()), (vec!["types".to_owned(), "syntax".to_owned()], 3));
}

#[test]
fn included_rows_are_filtered() {
    let db = open();
    let titles = |rows: Vec<(Blog, Vec<Post>)>| rows.into_iter().map(|(blog, posts)| (blog.name, posts.into_iter().map(|post| post.title).collect::<Vec<_>>().join(" "))).collect::<Vec<_>>();
    let rows = |rows: &[(&str, &str)]| rows.iter().map(|(blog, posts)| (blog.to_string(), posts.to_string())).collect::<Vec<_>>();
    let blogs = query!(db.blog.order_by(|b| b.id).include_many(query!(db.post.order_by(|p| p.id)), |b| b.id, |p| p.blog_id));
    assert_eq!(titles(blogs.to_list().unwrap()), rows(&[("Rust", "Traits Macros"), ("SQL", "")]));
    // Every query of the include, whether its rows are the first or the related ones.
    assert_eq!(titles(blogs.ignore_query_filters().to_list().unwrap()), rows(&[("Rust", "Traits Draft Macros"), ("Old", "Lost"), ("Go", "Channels"), ("SQL", "")]));
    assert_eq!(titles(blogs.ignore_query_filters_named(["Tenant"]).to_list().unwrap()), rows(&[("Rust", "Traits Macros"), ("Go", "Channels"), ("SQL", "")]));
    let page = query!(db.blog.order_by(|b| b.id).include_many(query!(db.post.order_by(|p| p.id).skip(1).take(1)), |b| b.id, |p| p.blog_id));
    assert_eq!(titles(page.to_list().unwrap()), rows(&[("Rust", "Macros"), ("SQL", "")]));
    assert_eq!(titles(page.ignore_query_filters().first().execute().map(|row| vec![row]).unwrap()), rows(&[("Rust", "Draft")]));

    // A parent that is filtered out is missing, and does not take the post with it.
    let posts = query!(db.post.order_by(|p| p.id).include_one(&db.blog, |p| p.blog_id, |b| b.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|(post, blog)| (post.id, blog.is_some())).collect::<Vec<_>>(), [(1, true), (3, false), (4, false), (5, true)]);
    // Inside another include.
    let nested = query!(db.blog.order_by(|b| b.id).include_many(db.post.include_many(&db.tag, |p| p.id, |t| t.post_id), |b| b.id, |p| p.blog_id));
    let tags = |(_, posts): (Blog, Vec<(Post, Vec<Tag>)>)| posts.into_iter().map(|(post, tags)| (post.id, tags.len())).collect::<Vec<_>>();
    assert_eq!(tags(nested.first().execute().unwrap()), [(1, 1), (5, 1)]);
    assert_eq!(tags(nested.ignore_query_filters().first().execute().unwrap()), [(1, 1), (2, 1), (5, 1)]);
    // What is included later keeps its filters.
    let later = query!(db.blog.order_by(|b| b.id).include_many(&db.tag, |b| b.id, |t| t.post_id).ignore_query_filters().include_many(&db.post, |b| b.id, |p| p.blog_id));
    assert_eq!(later.to_list().unwrap().into_iter().map(|(blog, _, posts)| (blog.id, posts.len())).collect::<Vec<_>>(), [(1, 2), (2, 1), (3, 1), (4, 0)]);
}

// Changes and SQL written by hand

#[test]
fn bulk_changes_leave_filtered_rows_alone() {
    let db = open();
    assert_eq!(query!(db.post.to_delete_sql(&Sqlite)).sql, r#"DELETE FROM "posts" WHERE NOT "is_deleted""#);
    assert_eq!(query!(db.blog.execute_update(|b| b.name.set(b.name.to_uppercase()))).unwrap(), 2);
    assert_eq!(number(&db, "SELECT count(*) FROM blogs WHERE name = upper(name)"), 2);
    // By key, since the query has a page.
    assert_eq!(query!(db.post.order_by(|p| p.id).skip(1).take(1)).execute_delete().unwrap(), 1);
    assert_eq!(number(&db, "SELECT count(*) FROM posts WHERE id IN (1, 2, 4, 5)"), 4);
    // Marking rows as deleted hides them.
    assert_eq!(query!(db.post.where_(|p| p.blog_id == 1).execute_update(|p| p.is_deleted.set(true))).unwrap(), 2);
    assert_eq!(query!(db.post.select(|p| p.id)).to_list().unwrap(), [4]);
    assert_eq!(db.post.ignore_query_filters().execute_delete().unwrap(), 4);
}

#[test]
fn rows_of_from_sql_are_filtered() {
    let db = open();
    let named = query!(db.blog.from_sql(sql!("SELECT * FROM blogs WHERE name <> {}", "Rust")).order_by(|b| b.id));
    assert_eq!(
        named.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."tenant_id", "j0"."name", "j0"."is_deleted" FROM (SELECT * FROM blogs WHERE name <> ?) AS "j0" WHERE NOT "j0"."is_deleted" AND "j0"."tenant_id" = ? ORDER BY "j0"."id""#
    );
    let names = |blogs: Vec<Blog>| blogs.into_iter().map(|blog| blog.name).collect::<Vec<_>>();
    assert_eq!(names(named.to_list().unwrap()), ["SQL"]);
    assert_eq!(names(named.ignore_query_filters().to_list().unwrap()), ["Old", "Go", "SQL"]);
    let changed = query!(db.post.from_sql(sql!("SELECT * FROM posts WHERE blog_id = {}", 1)).execute_update(|p| p.stars.set(Some(1))));
    assert_eq!((changed.unwrap(), number(&db, "SELECT count(*) FROM posts WHERE stars = 1")), (2, 2));
    let ignored_before = db.blog.ignore_query_filters().from_sql(sql!("SELECT * FROM blogs"));
    assert_eq!(ignored_before.count().execute().unwrap(), 4);
    // SQL that is no table of the context has no filters.
    assert_eq!(number(&db, "SELECT count(*) FROM blogs"), 4);
    assert_eq!(db.execute_sql(sql!("UPDATE posts SET stars = 1")).unwrap(), 5);
}

#[test]
fn an_entity_is_saved_and_reloaded_by_its_key() {
    let db = open();
    assert!(db.blog.find(2).execute().unwrap().is_none());
    assert_eq!(db.blog.find(1).execute().unwrap().unwrap().name, "Rust");

    // A row that the filters hide from now on is still the row of the entity.
    let mut blog = db.blog.find(4).execute().unwrap().unwrap();
    blog.is_deleted = true;
    db.blog.update(&blog);
    db.save_changes().unwrap();
    assert!(db.blog.find(4).execute().unwrap().is_none());
    assert!(db.blog.reload(&mut blog).unwrap());
    assert!(blog.is_deleted);
    blog.name.push('!');
    db.blog.update(&blog);
    db.save_changes().unwrap();
    assert_eq!(number(&db, "SELECT count(*) FROM blogs WHERE name = 'SQL!'"), 1);
    db.blog.remove(&blog);
    db.save_changes().unwrap();
    // As in Entity Framework, `remove` deletes the row.
    assert_eq!(number(&db, "SELECT count(*) FROM blogs"), 3);
}

// Other translators and sources

#[test]
fn sea_query_writes_the_filters() {
    let db = open();
    let titles = query!(db.blog.join(&db.post, |b| b.id, |p| p.blog_id).where_(|(b, _)| b.id < 9).select(|(_, p)| p.id));
    for (query, expected) in [(&titles, 2), (&titles.ignore_query_filters(), 5), (&titles.ignore_query_filters_named(["Tenant"]), 3)] {
        let text = query.translate(&SeaQuery).to_string(SqliteQueryBuilder);
        let rows: usize = db.sql_query(linqrs::query::RawSql::trusted(format!("SELECT count(*) FROM ({text})"))).single().execute().unwrap();
        assert_eq!((rows, query.count().execute().unwrap()), (expected, expected), "{text}");
    }
}

#[tokio::test]
async fn filters_on_an_async_context() {
    let mut db = open_async().await;
    assert_eq!(query!(db.blog.order_by(|b| b.id).select(|b| b.name)).to_list_async().await.unwrap(), ["Rust", "SQL"]);
    assert_eq!((db.blog.count_async().await.unwrap(), db.blog.ignore_query_filters().count_async().await.unwrap()), (2, 4));
    assert!(db.blog.find_async(3).await.unwrap().is_none());
    assert_eq!(query!(db.post.order_by(|p| p.id)).as_stream().map(|post| post.unwrap().id).collect::<Vec<_>>().await, [1, 3, 4, 5]);
    let blogs = query!(db.blog.order_by(|b| b.id).include_many(&db.post, |b| b.id, |p| p.blog_id));
    assert_eq!(blogs.first_async().await.unwrap().1.len(), 2);
    assert_eq!(blogs.ignore_query_filters().first_async().await.unwrap().1.len(), 3);
    assert_eq!(db.source().batch_async((&db.blog, db.post.count())).await.unwrap().1, 4);
    assert_eq!(query!(db.blog.execute_update_async(|b| b.is_deleted.set(true))).await.unwrap(), 2);
    assert!(!db.blog.any_async().await.unwrap());
    db.set_tenant(2);
    let mut go = db.blog.first_async().await.unwrap();
    assert_eq!(db.post.execute_delete_async().await.unwrap(), 4);
    assert_eq!(query!(db.blog.execute_update_async(|b| b.is_deleted.set(true))).await.unwrap(), 1);
    assert!(db.blog.reload_async(&mut go).await.unwrap());
    assert!(go.is_deleted);
}
