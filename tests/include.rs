//! Navigations: fields of an entity that hold its related entities. `include` and `then_include` load
//! them, like `Include` and `ThenInclude` with `AsSplitQuery()`, and those without `Option` are always
//! loaded, like the ones with `AutoInclude()`.

use std::cell::RefCell;

use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{
    DataSource, DbContext, Dialect, Entity, EntityValues, Executor, Include, MySql, OnModelCreating, Postgres, QueryError, RawSql, SeaQuery, SharedConnection, SqlQuery, Sqlite,
    Table, Value,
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
    // A navigation between columns does not move them.
    owner: Option<Owner>,
    name: String,
    posts: Vec<Post>,
    /// The foreign key is on the other side, so its type alone does not tell that it is a navigation.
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
    blog: Option<Box<Blog>>,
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
    blog_id: i64,
    #[entity(foreign_key = Person, column = "written_by")]
    author_id: i64,
    #[entity(foreign_key = Person)]
    editor_id: Option<i64>,
    title: String,
    stars: i64,
    blog: Option<Blog>,
    #[entity(navigation = author_id)]
    author: Option<Person>,
    #[entity(navigation = editor_id)]
    editor: Option<Person>,
    comments: Vec<Comment>,
}

/// Always read with its writer.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "comments")]
struct Comment {
    id: i64,
    #[entity(foreign_key = Post)]
    post_id: i64,
    #[entity(foreign_key = Person)]
    writer_id: i64,
    #[entity(auto_include)]
    writer: Person,
    text: String,
    post: Option<Post>,
}

/// Always read with its comment and the writer of that.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "likes")]
struct Like {
    id: i64,
    #[entity(foreign_key = Comment)]
    comment_id: i64,
    #[entity(foreign_key = Person)]
    fan_id: i64,
    #[entity(auto_include)]
    comment: Box<Comment>,
    #[entity(auto_include, navigation = fan_id)]
    fan: Person,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    owner: Table<Owner, S>,
    blog: Table<Blog, S>,
    header: Table<Header, S>,
    person: Table<Person, S>,
    post: Table<Post, S>,
    comment: Table<Comment, S>,
    like: Table<Like, S>,
}

type Shared = SharedConnection<rusqlite::Connection>;

/// Blog 3 has no owner, blog 4 no posts, and blogs 2 and 4 no header. Post 2 has no editor.
const ROWS: &str = "
    INSERT INTO owners VALUES (1, 'Ann'), (2, 'Ben');
    INSERT INTO blogs VALUES (1, 1, 'Rust'), (2, 1, 'SQL'), (3, NULL, 'Go'), (4, 2, 'Empty');
    INSERT INTO headers VALUES (1, 1, 'Welcome'), (2, 3, 'Gophers');
    INSERT INTO people VALUES (1, 'Mia'), (2, 'Tom'), (3, 'Zoe');
    INSERT INTO posts VALUES (1, 1, 1, 2, 'Traits', 5), (2, 1, 1, NULL, 'Macros', 3), (3, 1, 2, 1, 'Async', 4), (4, 2, 2, 2, 'Joins', 2), (5, 3, 1, 3, 'Channels', 1);
    INSERT INTO comments VALUES (1, 1, 2, 'Nice'), (2, 1, 3, 'More'), (3, 4, 1, 'Why');
    INSERT INTO likes VALUES (1, 1, 1), (2, 3, 3), (3, 3, 2);
";

fn open() -> Db<Shared> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.source().lock().execute_batch(ROWS).unwrap();
    db
}

async fn open_async() -> Db<SharedConnection<SqliteConnection>> {
    let db = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.execute_sql_async(RawSql::trusted(ROWS)).await.unwrap();
    db
}

fn ids(posts: &[Post]) -> Vec<i64> {
    posts.iter().map(|post| post.id).collect()
}

/// What a panic says.
fn panic_of<T>(run: impl FnOnce() -> T) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err().expect("a panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string)).unwrap()
}

// Navigations are no columns

#[test]
fn a_navigation_is_no_column() {
    assert_eq!(Blog::COLUMNS, ["id", "owner_id", "name"]);
    assert_eq!(Post::COLUMNS, ["id", "blog_id", "written_by", "editor_id", "title", "stars"]);
    assert_eq!(Blog::query().to_sql(&Sqlite).sql, r#"SELECT "id", "owner_id", "name" FROM "blogs""#);
    let blog = Blog { id: 7, owner_id: None, owner: None, name: "New".into(), posts: Vec::new(), header: None };
    assert_eq!(blog.values(), [Value::Int(7), Value::Null, Value::Text("New".into())]);

    let db = open();
    let blogs = db.blog.to_list().unwrap();
    assert_eq!(blogs.len(), 4);
    assert!(blogs.iter().all(|blog| blog.posts.is_empty() && blog.owner.is_none() && blog.header.is_none()), "nothing is loaded without `include`");
}

// One include

#[test]
fn include_fills_a_list_of_every_entity() {
    let db = open();
    let blogs: Vec<Blog> = query!(db.blog.include(|b| b.posts)).to_list().unwrap();
    assert_eq!(blogs.iter().map(|blog| (blog.id, ids(&blog.posts))).collect::<Vec<_>>(), [(1, vec![1, 2, 3]), (2, vec![4]), (3, vec![5]), (4, vec![])]);
    assert_eq!((blogs[0].posts[2].title.as_str(), blogs[0].posts[2].editor_id), ("Async", Some(1)));
    // The closure of an unfiltered include needs no macro.
    assert_eq!(db.blog.include(|b| b.posts).to_list().unwrap(), blogs);
}

#[test]
fn include_fills_one_entity_or_none() {
    let db = open();
    let blogs = query!(db.blog.include(|b| b.owner)).to_list().unwrap();
    let owners = |blogs: &[Blog]| blogs.iter().map(|blog| blog.owner.as_ref().map(|owner| owner.name.clone())).collect::<Vec<_>>();
    assert_eq!(owners(&blogs), [Some("Ann".into()), Some("Ann".into()), None, Some("Ben".into())]);
    // One to one, from the side with the foreign key and from the other one.
    let headers = query!(db.header.include(|h| h.blog)).to_list().unwrap();
    assert_eq!(headers.iter().map(|header| header.blog.as_ref().unwrap().name.as_str()).collect::<Vec<_>>(), ["Rust", "Go"]);
    let blogs = query!(db.blog.include(|b| b.header)).to_list().unwrap();
    assert_eq!(blogs.iter().map(|blog| blog.header.as_ref().map(|header| header.title.as_str())).collect::<Vec<_>>(), [Some("Welcome"), None, Some("Gophers"), None]);
}

#[test]
fn a_name_tells_two_foreign_keys_apart() {
    let db = open();
    let people = query!(db.person.include(|p| p.written).include(|p| p.edited)).to_list().unwrap();
    assert_eq!(people.iter().map(|person| (ids(&person.written), ids(&person.edited))).collect::<Vec<_>>(), [(vec![1, 2, 5], vec![3]), (vec![3, 4], vec![1, 4]), (vec![], vec![5])]);
    let posts = query!(db.post.include(|p| p.author).include(|p| p.editor)).to_list().unwrap();
    let names = |post: &Post| (post.author.as_ref().unwrap().name.clone(), post.editor.as_ref().map(|editor| editor.name.clone()));
    let found: Vec<_> = posts.iter().map(names).collect();
    assert_eq!(found[..2], [("Mia".to_owned(), Some("Tom".to_owned())), ("Mia".to_owned(), None)]);
}

#[test]
fn a_filtered_include_is_about_the_rows_of_each_entity() {
    let db = open();
    let load = |include: Include<Blog, Post, _, Shared>| include.to_list().unwrap().iter().map(|blog| ids(&blog.posts)).collect::<Vec<_>>();
    assert_eq!(load(query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 2)))), [vec![1, 2, 3], vec![], vec![], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.order_by(|p| p.stars)))), [vec![2, 3, 1], vec![4], vec![5], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.order_by_descending(|p| p.stars).take(2)))), [vec![1, 3], vec![4], vec![5], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.order_by(|p| p.stars).skip(1)))), [vec![3, 1], vec![], vec![], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.order_by(|p| p.author_id).then_by_descending(|p| p.id).skip(1).take(1)))), [vec![1], vec![], vec![], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.order_by(|p| p.author_id).then_by(|p| p.id).take(1)))), [vec![1], vec![4], vec![5], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.skip(1)))).iter().map(Vec::len).collect::<Vec<_>>(), [2, 0, 0, 0]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.take(0)))).iter().map(Vec::len).collect::<Vec<_>>(), [0, 0, 0, 0]);
    // Several conditions, a value of Rust and another table.
    let (least, words) = (2, ["Macros", "Joins"]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.where_(|p| p.stars >= least).where_(|p| words.contains(&p.title))))), [vec![2], vec![4], vec![], vec![]]);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.where_(|p| db.comment.where_(|c| c.post_id == p.id && c.writer_id > 1).any())))), [vec![1], vec![], vec![], vec![]]);
}

// Several includes

#[test]
fn then_include_goes_on_from_the_entity_before_it() {
    let db = open();
    let owners = query!(db.owner.include(|o| o.blogs).then_include(|b| b.posts.order_by_descending(|p| p.id)).then_include(|p| p.author)).to_list().unwrap();
    let written = |blog: &Blog| (blog.id, blog.posts.iter().map(|post| (post.id, post.author.as_ref().unwrap().name.clone())).collect::<Vec<_>>());
    let found: Vec<Vec<_>> = owners.iter().map(|owner| owner.blogs.iter().map(written).collect()).collect();
    let by = |id: i64, name: &str| (id, name.to_owned());
    assert_eq!(found, [vec![(1, vec![by(3, "Tom"), by(2, "Mia"), by(1, "Mia")]), (2, vec![by(4, "Tom")])], vec![(4, vec![])]]);
    // Entities that share a related entity each get it, with what it includes.
    let posts = query!(db.post.include(|p| p.blog).then_include(|b| b.owner).include(|p| p.blog).then_include(|b| b.posts)).to_list().unwrap();
    let found: Vec<(Option<&str>, Vec<i64>)> = posts.iter().map(|post| post.blog.as_ref().unwrap()).map(|blog| (blog.owner.as_ref().map(|owner| owner.name.as_str()), ids(&blog.posts))).collect();
    let rust = (Some("Ann"), vec![1, 2, 3]);
    assert_eq!(found, [rust.clone(), rust.clone(), rust, (Some("Ann"), vec![4]), (None, vec![5])]);
}

#[test]
fn a_navigation_that_is_included_again_is_loaded_once() {
    let db = open();
    let twice = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).include(|b| b.posts).then_include(|p| p.editor));
    assert_eq!(queries(&twice, Sqlite, vec![vec![blog_row(1)], vec![post_row(1, 1, 7, Some(8))], vec![], vec![]]).len(), 4, "blogs, posts, authors and editors");
    let post = &twice.first().execute().unwrap().posts[0];
    assert_eq!((post.author.as_ref().unwrap().id, post.editor.as_ref().unwrap().id), (1, 2));

    // A condition holds wherever it is.
    let load = |include: Include<Blog, Person, _, Shared>| include.to_list().unwrap().iter().map(|blog| ids(&blog.posts)).collect::<Vec<_>>();
    let good = [vec![1, 3], vec![], vec![], vec![]];
    assert_eq!(load(query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 3)).then_include(|p| p.author).include(|b| b.posts).then_include(|p| p.editor))), good);
    assert_eq!(load(query!(db.blog.include(|b| b.posts).then_include(|p| p.author).include(|b| b.posts.where_(|p| p.stars > 3)).then_include(|p| p.editor))), good);
    assert_eq!(load(query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 3)).include(|b| b.posts.where_(|p| p.stars > 3)).then_include(|p| p.editor))), good);
    let message = panic_of(|| query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 3)).include(|b| b.posts.where_(|p| p.stars > 4))));
    assert!(message.starts_with("a navigation is included twice with different conditions, orders or pages"), "{message}");
}

#[derive(Entity, Debug)]
#[entity(table = "categories")]
struct Category {
    id: i64,
    #[entity(foreign_key = Category, on_delete = Restrict)]
    parent_id: Option<i64>,
    parent: Option<Box<Category>>,
    children: Vec<Category>,
}

#[test]
fn an_entity_refers_to_its_own_table() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch("CREATE TABLE categories (id INTEGER PRIMARY KEY, parent_id INTEGER); INSERT INTO categories VALUES (1, NULL), (2, 1), (3, 1), (4, 3);").unwrap();
    let categories = query!(Category::query().include(|c| c.parent).then_include(|p| p.parent).include(|c| c.children).then_include(|c| c.children)).to_list_on(&connection).unwrap();
    let parent = |category: &Category| category.parent.as_ref().map(|parent| (parent.id, parent.parent.as_ref().map(|parent| parent.id)));
    assert_eq!(categories.iter().map(parent).collect::<Vec<_>>(), [None, Some((1, None)), Some((1, None)), Some((3, Some(1)))]);
    let children = |category: &Category| category.children.iter().map(|child| (child.id, child.children.len())).collect::<Vec<_>>();
    assert_eq!(categories.iter().map(children).collect::<Vec<_>>(), [vec![(2, 0), (3, 1)], vec![], vec![(4, 0)], vec![]]);
}

#[derive(Entity, Debug)]
#[entity(table = "seats")]
struct Seat {
    #[entity(key)]
    hall: String,
    #[entity(key)]
    number: i64,
    bookings: Vec<Booking>,
}

#[derive(Entity, Debug)]
#[entity(table = "bookings", foreign_key(hall, number, references = Seat))]
struct Booking {
    id: i64,
    hall: String,
    number: Option<i64>,
    seat: Option<Seat>,
}

/// Read with its seat, by the same key.
#[derive(Entity, Debug)]
#[entity(table = "bookings", foreign_key(hall, number, references = Seat))]
struct Reserved {
    id: i64,
    hall: String,
    number: i64,
    #[entity(auto_include)]
    seat: Seat,
}

#[test]
fn a_key_of_several_columns_relates_entities() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE seats (hall TEXT, number INTEGER, PRIMARY KEY (hall, number)); CREATE TABLE bookings (id INTEGER PRIMARY KEY, hall TEXT NOT NULL, number INTEGER);
             INSERT INTO seats VALUES ('A', 1), ('A', 2), ('B', 1); INSERT INTO bookings VALUES (1, 'A', 1), (2, 'B', 1), (3, 'A', 1), (4, 'A', NULL), (5, 'A', 9);",
        )
        .unwrap();
    let bookings = |include: Include<Seat, Booking>| {
        let seats = include.to_list_on(&connection).unwrap();
        seats.iter().map(|seat| seat.bookings.iter().map(|booking| booking.id).collect::<Vec<_>>()).collect::<Vec<_>>()
    };
    assert_eq!(bookings(query!(Seat::query().include(|s| s.bookings))), [vec![1, 3], vec![], vec![2]]);
    assert_eq!(bookings(query!(Seat::query().include(|s| s.bookings.order_by_descending(|b| b.id).take(1)))), [vec![3], vec![], vec![2]]);
    let seats = Booking::query().include(|b| b.seat).to_list_on(&connection).unwrap();
    assert_eq!(seats.iter().map(|booking| booking.seat.as_ref().map(|seat| (seat.hall.as_str(), seat.number))).collect::<Vec<_>>(), [Some(("A", 1)), Some(("B", 1)), Some(("A", 1)), None, None]);
    let found = queries(&Seat::query().include(|s| s.bookings), Postgres, vec![vec![vec![Value::Text("A".into()), Value::Int(1)], vec![Value::Text("B".into()), Value::Int(2)]], vec![]]);
    assert_eq!(found[1].sql, r#"SELECT "id", "hall", "number" FROM "bookings" WHERE "hall" = $1 AND "number" = $2 OR "hall" = $3 AND "number" = $4"#);
    assert_eq!(found[1].params, [Value::Text("A".into()), Value::Int(1), Value::Text("B".into()), Value::Int(2)]);

    let reserved = Reserved::query().to_list_on(&connection).unwrap();
    assert_eq!(reserved.iter().map(|booking| (booking.id, booking.seat.hall.as_str(), booking.seat.number)).collect::<Vec<_>>(), [(1, "A", 1), (2, "B", 1), (3, "A", 1)]);
    assert!(reserved.iter().all(|booking| booking.hall == booking.seat.hall && booking.number == booking.seat.number));

    // The same for entities that are there already.
    let mut seats = Seat::query().to_list_on(&connection).unwrap();
    Seat::query().entries(&mut seats).collection(|s| s.bookings).load_on(&connection).unwrap();
    assert_eq!(seats.iter().map(|seat| seat.bookings.iter().map(|booking| booking.id).collect::<Vec<_>>()).collect::<Vec<_>>(), [vec![1, 3], vec![], vec![2]]);
    let related = Seat::query().entries(&mut seats[..2]).collection(|s| s.bookings).query();
    assert_eq!(related.to_sql(&Postgres).sql, r#"SELECT "id", "hall", "number" FROM "bookings" WHERE "hall" = $1 AND "number" = $2 OR "hall" = $3 AND "number" = $4"#);
    assert_eq!(related.to_list_on(&connection).unwrap().len(), 2);
    let mut bookings = Booking::query().to_list_on(&connection).unwrap();
    Booking::query().entries(&mut bookings).reference(|b| b.seat).load_on(&connection).unwrap();
    assert_eq!(bookings.iter().map(|booking| booking.seat.as_ref().map(|seat| (seat.hall.as_str(), seat.number))).collect::<Vec<_>>(), [Some(("A", 1)), Some(("B", 1)), Some(("A", 1)), None, None]);
    // Only a part of the key is there.
    assert_eq!(Booking::query().entry(&mut bookings[3]).reference(|b| b.seat).query().to_sql(&Postgres).sql, r#"SELECT "hall", "number" FROM "seats" WHERE 1 = 0"#);
    (bookings[0].hall, bookings[1].number) = ("B".into(), None);
    Booking::query().entries(&mut bookings[..2]).reference(|b| b.seat).load_on(&connection).unwrap();
    assert_eq!(bookings[..2].iter().map(|booking| booking.seat.as_ref().map(|seat| (seat.hall.as_str(), seat.number))).collect::<Vec<_>>(), [Some(("B", 1)), None]);
}

// The queries

/// A database that answers from a list, and keeps the queries it runs.
struct Recorder<D> {
    dialect: D,
    answers: RefCell<Vec<Vec<Vec<Value>>>>,
    queries: RefCell<Vec<SqlQuery>>,
}

impl<D: Dialect> Executor for Recorder<D> {
    type Dialect = D;

    fn dialect(&self) -> &D {
        &self.dialect
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.queries.borrow_mut().push(query.clone());
        Ok(self.answers.borrow_mut().remove(0))
    }

    fn execute_non_query(&self, _query: &SqlQuery) -> Result<u64, QueryError> {
        unreachable!("an include only reads")
    }
}

/// The queries `include` runs on a database that returns `answers`.
fn queries<E: Entity + linqrs::query::FromRow, N, O, S: Clone, D: Dialect>(include: &Include<E, N, O, S>, dialect: D, answers: Vec<Vec<Vec<Value>>>) -> Vec<SqlQuery> {
    let database = Recorder {
        dialect,
        answers: RefCell::new(answers),
        queries: RefCell::default(),
    };
    include.to_list_on(&database).unwrap();
    database.queries.into_inner()
}

fn blog_row(id: i64) -> Vec<Value> {
    vec![Value::Int(id), Value::Null, Value::Text("Rust".into())]
}

fn post_row(id: i64, blog_id: i64, author_id: i64, editor_id: Option<i64>) -> Vec<Value> {
    vec![Value::Int(id), Value::Int(blog_id), Value::Int(author_id), editor_id.map_or(Value::Null, Value::Int), Value::Text("Traits".into()), Value::Int(5)]
}

#[test]
fn every_include_runs_one_query_with_the_keys_once() {
    let include = query!(Blog::query().where_(|b| b.id < 9).include(|b| b.posts.where_(|p| p.stars > 1).order_by(|p| p.title)).then_include(|p| p.editor));
    assert_eq!(include.to_sql(&Sqlite).sql, r#"SELECT "id", "owner_id", "name" FROM "blogs" WHERE "id" < ?"#);
    let posts = vec![post_row(1, 1, 7, Some(8)), post_row(2, 1, 7, None), post_row(3, 2, 7, Some(8))];
    let found = queries(&include, Sqlite, vec![vec![blog_row(1), blog_row(2)], posts, vec![]]);
    assert_eq!(found.len(), 3);
    assert_eq!(
        found[1].sql,
        r#"SELECT "id", "blog_id", "written_by", "editor_id", "title", "stars" FROM "posts" WHERE "stars" > ? AND "blog_id" IN (?, ?) ORDER BY "title""#
    );
    assert_eq!(found[1].params, [Value::Int(1), Value::Int(1), Value::Int(2)]);
    assert_eq!((found[2].sql.as_str(), found[2].params.as_slice()), (r#"SELECT "id", "name" FROM "people" WHERE "id" IN (?)"#, [Value::Int(8)].as_slice()));

    // Without rows, or without keys, there is nothing to look up, on any level.
    assert_eq!(queries(&include, Sqlite, vec![vec![]]).len(), 1);
    assert_eq!(queries(&include, Sqlite, vec![vec![blog_row(1)], vec![]]).len(), 2);
    assert_eq!(queries(&include, Sqlite, vec![vec![blog_row(1)], vec![post_row(1, 1, 7, None)]]).len(), 2);
}

#[test]
fn a_paged_include_numbers_the_rows_of_each_key() {
    let include = query!(Blog::query().include(|b| b.posts.order_by_descending(|p| p.stars).skip(1).take(2)));
    let answers = || vec![vec![blog_row(1)], vec![]];
    assert_eq!(
        queries(&include, Sqlite, answers())[1].sql,
        r#"SELECT "c0", "c1", "c2", "c3", "c4", "c5" FROM (SELECT "id" AS "c0", "blog_id" AS "c1", "written_by" AS "c2", "editor_id" AS "c3", "title" AS "c4", "stars" AS "c5", ROW_NUMBER() OVER (PARTITION BY "blog_id" ORDER BY "stars" DESC) AS "row" FROM "posts" WHERE "blog_id" IN (?)) AS "t0" WHERE "row" > 1 AND "row" <= 3 ORDER BY "row""#
    );
    assert!(queries(&include, Postgres, answers())[1].sql.contains(r#"WHERE "blog_id" IN ($1)) AS "t0" WHERE "row" > 1"#));
    assert!(queries(&include, MySql, answers())[1].sql.contains("ROW_NUMBER() OVER (PARTITION BY `blog_id` ORDER BY `stars` DESC) AS `row`"));
}

#[test]
fn many_entities_are_looked_up_in_several_queries() {
    let db = open();
    db.source()
        .lock()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 1299) INSERT INTO blogs SELECT i, 1, 'blog ' || i FROM n;
             INSERT INTO posts (blog_id, written_by, title, stars) SELECT id, 1, 'a', 1 FROM blogs WHERE id >= 100;
             INSERT INTO posts (blog_id, written_by, title, stars) SELECT id, 2, 'b', 2 FROM blogs WHERE id >= 100;",
        )
        .unwrap();
    let blogs = query!(db.blog.where_(|b| b.id >= 100).include(|b| b.posts).then_include(|p| p.author)).to_list().unwrap();
    assert_eq!(blogs.len(), 1200);
    let is_right = |blog: &Blog, post: &Post| post.blog_id == blog.id && post.author.as_ref().unwrap().id == post.author_id;
    assert!(blogs.iter().all(|blog| blog.posts.len() == 2 && blog.posts.iter().all(|post| is_right(blog, post))));
}

// The entities

#[test]
fn operators_after_include_are_about_the_entities() {
    let db = open();
    let include = query!(db.blog.include(|b| b.posts));
    let found = |blogs: Vec<Blog>| blogs.iter().map(|blog| (blog.id, blog.posts.len())).collect::<Vec<_>>();
    assert_eq!(found(query!(include.where_(|b| b.id > 1).order_by_descending(|b| b.id)).to_list().unwrap()), [(4, 0), (3, 1), (2, 1)]);
    assert_eq!(found(query!(include.order_by(|b| b.owner_id).then_by_descending(|b| b.id).skip(1).take(2)).to_list().unwrap()), [(2, 1), (1, 3)]);
    assert_eq!(found(query!(include.order_by(|b| b.owner_id).then_by(|b| b.name)).to_list().unwrap()), [(3, 1), (1, 3), (2, 1), (4, 0)]);
    assert_eq!(query!(include.where_(|b| b.id > 1)).count().execute().unwrap(), 3);
    assert_eq!((include.any().execute().unwrap(), query!(include.where_(|b| b.id > 9)).any().execute().unwrap()), (true, false));
    // A `select` returns no entities, so there is nothing to include.
    let names = query!(include.where_(|b| b.id < 3).select(|b| b.name));
    assert_eq!((names.to_sql(&Sqlite).sql.as_str(), names.to_list().unwrap()), (r#"SELECT "name" FROM "blogs" WHERE "id" < ?"#, vec!["Rust".to_owned(), "SQL".to_owned()]));
    // Before `include` they do the same.
    assert_eq!(found(query!(db.blog.where_(|b| b.id < 4).order_by_descending(|b| b.id).take(2).include(|b| b.posts)).to_list().unwrap()), [(3, 1), (2, 1)]);
    assert_eq!(found(query!(db.blog.from_sql(sql!("SELECT * FROM blogs WHERE id = 1")).include(|b| b.posts)).to_list().unwrap()), [(1, 3)]);
}

#[test]
fn first_and_single_return_one_entity_with_its_navigations() {
    let db = open();
    let by_name = |name: &'static str| query!(db.blog.include(|b| b.posts).where_(|b| b.name == name));
    let rust: Blog = by_name("Rust").first().execute().unwrap();
    assert_eq!((rust.name.as_str(), rust.posts.len()), ("Rust", 3));
    assert_eq!(by_name("SQL").single().execute().unwrap().posts.len(), 1);
    assert!(by_name("Zig").first_or_default().execute().unwrap().is_none());
    assert!(by_name("Zig").single_or_default().execute().unwrap().is_none());
    assert!(matches!(by_name("Zig").first().execute(), Err(QueryError::NoElements)));
    assert!(matches!(by_name("Zig").single().execute(), Err(QueryError::NoElements)));

    let all = query!(db.blog.include(|b| b.posts).order_by(|b| b.id));
    assert_eq!((all.first().execute().unwrap().id, all.last().execute().unwrap().id, all.last_or_default().execute().unwrap().map(|blog| blog.id)), (1, 4, Some(4)));
    assert!(matches!(all.single().execute(), Err(QueryError::MoreThanOneElement)));
    assert!(matches!(all.single_or_default().execute(), Err(QueryError::MoreThanOneElement)));
    // The paging of the entities stays.
    assert_eq!(all.skip(1).take(1).single().execute().unwrap().name, "SQL");
    assert!(all.take(0).first_or_default().execute().unwrap().is_none());
    let unbound = query!(Blog::query().where_(|b| b.id == 1).include(|b| b.posts));
    assert_eq!(unbound.first().execute_on(&*db.source().lock()).unwrap().posts.len(), 3);
}

#[tokio::test]
async fn includes_run_asynchronously() {
    let db = open_async().await;
    let include = query!(db.blog.include(|b| b.posts.order_by_descending(|p| p.id).take(1)).then_include(|p| p.author).include(|b| b.owner).order_by(|b| b.id));
    let blogs = include.to_list_async().await.unwrap();
    let found = |blog: &Blog| (blog.owner.as_ref().map(|owner| owner.name.clone()), blog.posts.iter().map(|post| (post.id, post.author.as_ref().unwrap().name.clone())).collect::<Vec<_>>());
    let expected = [(Some("Ann"), vec![(3, "Tom")]), (Some("Ann"), vec![(4, "Tom")]), (None, vec![(5, "Mia")]), (Some("Ben"), vec![])];
    let expected = expected.map(|(owner, posts)| (owner.map(str::to_owned), posts.into_iter().map(|(id, name)| (id, name.to_owned())).collect::<Vec<_>>()));
    assert_eq!(blogs.iter().map(found).collect::<Vec<_>>(), expected);

    assert_eq!((include.count_async().await.unwrap(), include.any_async().await.unwrap()), (4, true));
    assert_eq!((include.first_async().await.unwrap().id, include.last_async().await.unwrap().id), (1, 4));
    assert_eq!(include.last_or_default_async().await.unwrap().unwrap().id, 4);
    assert!(matches!(include.single_async().await, Err(QueryError::MoreThanOneElement)));
    let none = query!(include.where_(|b| b.id > 9));
    assert!(none.first_or_default_async().await.unwrap().is_none() && none.single_or_default_async().await.unwrap().is_none());
    assert!(matches!(none.first_async().await, Err(QueryError::NoElements)));
    assert_eq!(query!(include.where_(|b| b.id == 2)).single().execute_async().await.unwrap().posts.len(), 1);
    // The futures borrow nothing, so they can be spawned.
    let (list, first) = {
        let include = query!(db.blog.include(|b| b.posts));
        (tokio::spawn(include.to_list_async()), tokio::spawn(include.first_async()))
    };
    assert_eq!((list.await.unwrap().unwrap().len(), first.await.unwrap().unwrap().posts.len()), (4, 3));
    let unbound = query!(Blog::query().include(|b| b.posts));
    assert_eq!(unbound.to_list_on_async(db.source()).await.unwrap().len(), 4);
    assert_eq!(unbound.first().execute_on_async(db.source()).await.unwrap().posts.len(), 3);

    let comments = db.comment.to_list_async().await.unwrap();
    assert_eq!(comments.iter().map(|comment| comment.writer.name.as_str()).collect::<Vec<_>>(), ["Tom", "Zoe", "Mia"]);
    assert_eq!(db.like.find_async(1).await.unwrap().unwrap().comment.writer.name, "Tom");
}

// Navigations without `Option`

#[test]
fn a_navigation_without_option_is_joined_by_every_query() {
    let db = open();
    let comments = db.comment.to_list().unwrap();
    assert_eq!(comments.iter().map(|comment| (comment.id, comment.writer.name.as_str(), comment.text.as_str())).collect::<Vec<_>>(), [(1, "Tom", "Nice"), (2, "Zoe", "More"), (3, "Mia", "Why")]);
    assert_eq!(
        query!(Comment::query().where_(|c| c.id > 1).order_by(|c| c.text).take(5)).to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."post_id", "j0"."writer_id", "j0"."text", "j1"."id", "j1"."name" FROM "comments" AS "j0" INNER JOIN "people" AS "j1" ON "j0"."writer_id" = "j1"."id" WHERE "j0"."id" > ? ORDER BY "j0"."text" LIMIT 5"#
    );
    // The comment has a writer of its own, after which comes the fan.
    assert_eq!(
        Like::query().to_sql(&Postgres).sql,
        r#"SELECT "j0"."id", "j0"."comment_id", "j0"."fan_id", "j1"."id", "j1"."post_id", "j1"."writer_id", "j1"."text", "j2"."id", "j2"."name", "j3"."id", "j3"."name" FROM "likes" AS "j0" INNER JOIN "comments" AS "j1" ON "j0"."comment_id" = "j1"."id" INNER JOIN "people" AS "j2" ON "j1"."writer_id" = "j2"."id" INNER JOIN "people" AS "j3" ON "j0"."fan_id" = "j3"."id""#
    );
    let likes = query!(db.like.order_by_descending(|l| l.id)).to_list().unwrap();
    let found: Vec<_> = likes.iter().map(|like| (like.id, like.comment.text.as_str(), like.comment.writer.name.as_str(), like.fan.name.as_str())).collect();
    assert_eq!(found, [(3, "Why", "Mia", "Tom"), (2, "Why", "Mia", "Zoe"), (1, "Nice", "Tom", "Mia")]);

    // What returns no entity does not join: nor do changes.
    assert_eq!(query!(Comment::query().select(|c| c.text)).to_sql(&Sqlite).sql, r#"SELECT "text" FROM "comments""#);
    assert_eq!(Comment::query().count().to_sql(&Sqlite).sql, r#"SELECT COUNT(*) FROM "comments""#);
    assert_eq!(query!(Comment::query().where_(|c| c.id == 1)).to_delete_sql(&Sqlite).sql, r#"DELETE FROM "comments" WHERE "id" = ?"#);
}

#[test]
fn every_query_that_returns_the_entity_has_the_navigation() {
    let db = open();
    let by_sea_query = |text: String| db.source().lock().fetch(&SqlQuery { sql: text, params: Vec::new() }).unwrap();
    macro_rules! check {
        ($($query:expr => [$($expected:expr),*]);+ $(;)?) => {$(
            let query = query!($query);
            let found: Vec<Comment> = query.to_list().unwrap();
            assert_eq!(found.iter().map(|comment| comment.id).collect::<Vec<_>>(), [$($expected),*], "{}", query.to_sql(&Sqlite).sql);
            assert!(found.iter().all(|comment| comment.writer.id == comment.writer_id && !comment.writer.name.is_empty()));
            // The same rows from sea-query.
            let rows = by_sea_query(query.translate(&SeaQuery).to_string(SqliteQueryBuilder));
            assert_eq!(rows, db.source().lock().fetch(&query.to_sql(&Sqlite)).unwrap());
        )+};
    }
    check! {
        db.comment.order_by(|c| c.id) => [1, 2, 3];
        db.comment.where_(|c| c.text != "More").order_by_descending(|c| c.id) => [3, 1];
        db.comment.order_by(|c| c.id).skip(1).take(1) => [2];
        // A condition on a page needs a subquery.
        db.comment.order_by(|c| c.id).take(2).where_(|c| c.id != 1) => [2];
        db.comment.order_by(|c| c.id).take(2).order_by_descending(|c| c.id) => [2, 1];
        db.comment.distinct().order_by(|c| c.id) => [1, 2, 3];
        db.comment.where_(|c| c.id == 1).union(db.comment.where_(|c| c.id == 3)).order_by(|c| c.id) => [1, 3];
        db.comment.except(db.comment.where_(|c| c.id == 3)).order_by(|c| c.id) => [1, 2];
        db.comment.from_sql(sql!("SELECT * FROM comments WHERE id > 1")).order_by(|c| c.id) => [2, 3];
        db.comment.where_(|c| db.like.where_(|l| l.comment_id == c.id && l.fan_id != c.writer_id).any()).order_by(|c| c.id) => [1, 3];
        db.comment.order_by(|c| db.like.where_(|l| l.comment_id == c.id).count()).then_by(|c| c.id) => [2, 1, 3];
    }
    assert_eq!(db.comment.find(2).execute().unwrap().unwrap().writer.name, "Zoe");
    assert_eq!(query!(db.comment.order_by(|c| c.id)).last().execute().unwrap().writer.name, "Mia");
    assert_eq!(query!(db.comment.max_by(|c| c.id)).execute().unwrap().unwrap().writer.name, "Mia");
    assert_eq!(db.comment.element_at(1).execute().unwrap().writer.name, "Zoe");
    assert!(db.comment.find(9).execute().unwrap().is_none());
    let mut names = Vec::new();
    query!(db.comment.order_by(|c| c.id)).for_each(|comment| names.push(comment.writer.name)).unwrap();
    assert_eq!(names, ["Tom", "Zoe", "Mia"]);
    let (comments, like) = db.source().batch((&db.comment, db.like.find(2))).unwrap();
    assert_eq!((comments[1].writer.name.as_str(), like.unwrap().fan.name.as_str()), ("Zoe", "Zoe"));
    assert_eq!(db.sql_query::<Comment>(sql!("SELECT text, id, post_id, writer_id FROM comments WHERE id = 2")).single().execute().unwrap().writer.name, "Zoe");
}

#[test]
fn a_join_reads_the_navigations_without_option_of_both_sides() {
    let db = open();
    let pairs = query!(db.comment.join(&db.like, |c| c.id, |l| l.comment_id).order_by(|(_, l)| l.id));
    assert_eq!(
        pairs.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."post_id", "j0"."writer_id", "j0"."text", "j2"."id", "j2"."name", "j1"."id", "j1"."comment_id", "j1"."fan_id", "j3"."id", "j3"."post_id", "j3"."writer_id", "j3"."text", "j4"."id", "j4"."name", "j5"."id", "j5"."name" FROM "comments" AS "j0" INNER JOIN "people" AS "j2" ON "j0"."writer_id" = "j2"."id" INNER JOIN "likes" AS "j1" ON "j0"."id" = "j1"."comment_id" INNER JOIN "comments" AS "j3" ON "j1"."comment_id" = "j3"."id" INNER JOIN "people" AS "j4" ON "j3"."writer_id" = "j4"."id" INNER JOIN "people" AS "j5" ON "j1"."fan_id" = "j5"."id""#
            .to_owned()
            + r#" ORDER BY "j1"."id""#
    );
    let found: Vec<_> = pairs.to_list().unwrap().into_iter().map(|(comment, like)| (comment.writer.name, like.comment.writer.name, like.fan.name)).collect();
    let row = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
    assert_eq!(found, [row("Tom", "Tom", "Mia"), row("Mia", "Mia", "Zoe"), row("Mia", "Mia", "Tom")]);

    // Either side may be missing in an outer join, which keeps the other one.
    let posts = query!(db.post.left_join(&db.comment, |p| p.id, |c| c.post_id).order_by(|(p, _)| p.id).then_by(|(_, c)| c.id)).to_list().unwrap();
    let found: Vec<_> = posts.iter().map(|(post, comment)| (post.id, comment.as_ref().map(|comment| comment.writer.name.as_str()))).collect();
    assert_eq!(found, [(1, Some("Tom")), (1, Some("Zoe")), (2, None), (3, None), (4, Some("Mia")), (5, None)]);
    let posts = query!(db.comment.right_join(&db.post, |c| c.post_id, |p| p.id).order_by(|(_, p)| p.id).then_by(|(c, _)| c.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|(comment, post)| (post.id, comment.as_ref().map(|comment| comment.writer.name.as_str()))).collect::<Vec<_>>(), found);
    // Three tables, and one that returns no entity.
    let three = query!(db.post.join(&db.comment, |p| p.id, |c| c.post_id).left_join(&db.like, |(_, c)| c.id, |l| l.comment_id).order_by(|((_, c), _)| c.id).then_by(|(_, l)| l.id));
    let found: Vec<_> = three.to_list().unwrap().into_iter().map(|((post, comment), like)| (post.id, comment.writer.name, like.map(|like| like.fan.name))).collect();
    let row = |post: i64, writer: &str, fan: Option<&str>| (post, writer.to_owned(), fan.map(str::to_owned));
    assert_eq!(found, [row(1, "Tom", Some("Mia")), row(1, "Zoe", None), row(4, "Mia", Some("Zoe")), row(4, "Mia", Some("Tom"))]);
    // The first side returns only what it selects.
    let some = query!(db.comment.select(|c| (c.id, c.text.to_uppercase())).join(&db.comment, |c| c.id, |c| c.id).order_by(|(_, c)| c.id)).to_list().unwrap();
    assert_eq!(some.iter().map(|((_, text), comment)| (text.as_str(), comment.writer.name.as_str())).collect::<Vec<_>>(), [("NICE", "Tom"), ("MORE", "Zoe"), ("WHY", "Mia")]);
}

#[test]
fn includes_and_navigations_without_option_combine() {
    let db = open();
    // The comments of a post come with their writers, also when they are paged.
    let posts = query!(db.post.include(|p| p.comments.order_by_descending(|c| c.id))).to_list().unwrap();
    let writers = |post: &Post| post.comments.iter().map(|comment| comment.writer.name.clone()).collect::<Vec<_>>();
    assert_eq!(posts.iter().map(writers).collect::<Vec<_>>(), [vec!["Zoe", "Tom"], vec![], vec![], vec!["Mia"], vec![]]);
    let paged = query!(db.post.include(|p| p.comments.where_(|c| c.text != "Why").order_by_descending(|c| c.id).take(1)));
    assert_eq!(paged.to_list().unwrap().iter().map(writers).collect::<Vec<_>>(), [vec!["Zoe"], vec![], vec![], vec![], vec![]]);
    assert_eq!(
        queries(&query!(Post::query().include(|p| p.comments.take(1))), Sqlite, vec![vec![post_row(1, 1, 7, None)], vec![]])[1].sql,
        r#"SELECT "c0", "c1", "c2", "c3", "c4", "c5" FROM (SELECT "j0"."id" AS "c0", "j0"."post_id" AS "c1", "j0"."writer_id" AS "c2", "j0"."text" AS "c3", "j1"."id" AS "c4", "j1"."name" AS "c5", ROW_NUMBER() OVER (PARTITION BY "j0"."post_id") AS "row" FROM "comments" AS "j0" INNER JOIN "people" AS "j1" ON "j0"."writer_id" = "j1"."id" WHERE "j0"."post_id" IN (?)) AS "t0" WHERE "row" > 0 AND "row" <= 1 ORDER BY "row""#
    );

    // `include` on one that is there already leads on from it, without a query of its own.
    let comments = query!(db.comment.include(|c| c.writer).then_include(|w| w.written.order_by(|p| p.id)).then_include(|p| p.blog).include(|c| c.post)).to_list().unwrap();
    let found: Vec<_> = comments.iter().map(|comment| (ids(&comment.writer.written), comment.post.as_ref().unwrap().title.as_str())).collect();
    assert_eq!(found, [(vec![3, 4], "Traits"), (vec![], "Traits"), (vec![1, 2, 5], "Joins")]);
    assert_eq!(comments[2].writer.written[2].blog.as_ref().unwrap().name, "Go");
    // Through two of them, one in a `Box`, and beside another one.
    let likes = query!(db.like.include(|l| l.fan).then_include(|f| f.edited).include(|l| l.comment).then_include(|c| c.writer).then_include(|w| w.edited).include(|l| l.comment).then_include(|c| c.post)).to_list().unwrap();
    let found: Vec<_> = likes.iter().map(|like| (ids(&like.fan.edited), ids(&like.comment.writer.edited), like.comment.post.as_ref().unwrap().id)).collect();
    assert_eq!(found, [(vec![3], vec![1, 4], 1), (vec![5], vec![3], 4), (vec![1, 4], vec![3], 4)]);
    // Inside a list.
    let posts = query!(db.post.include(|p| p.comments).then_include(|c| c.writer).then_include(|w| w.written)).to_list().unwrap();
    assert_eq!(posts[0].comments.iter().map(|comment| ids(&comment.writer.written)).collect::<Vec<_>>(), [vec![3, 4], vec![]]);
}

// Contexts

#[test]
fn a_context_tracks_every_entity_of_an_include() {
    let db = open();
    let conn = db.source();
    let mut blog = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).include(|b| b.owner).where_(|b| b.id == 1)).first().execute().unwrap();
    assert_eq!(conn.tracked_count(), 1 + 3 + 2 + 1, "the blog, its posts, two authors and the owner, once each");
    let mut post = blog.posts.remove(0);
    post.stars = 1;
    db.post.update(&post);
    let mut author = post.author.unwrap();
    author.name = "Ria".into();
    db.person.update(&author);
    let changes: Vec<_> = conn.pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect();
    assert_eq!(changes, [r#"UPDATE "posts" SET "stars" = ? WHERE "id" = ?"#, r#"UPDATE "people" SET "name" = ? WHERE "id" = ?"#]);
    db.save_changes().unwrap();
    assert_eq!(db.comment.find(3).execute().unwrap().unwrap().writer.name, "Ria");
    conn.discard_changes();

    query!(db.blog.include(|b| b.posts)).as_no_tracking().to_list().unwrap();
    query!(db.blog.as_no_tracking().include(|b| b.posts)).first().execute().unwrap();
    db.comment.as_no_tracking().to_list().unwrap();
    assert_eq!(conn.tracked_count(), 0);
    // A box, and what is always there.
    query!(db.header.include(|h| h.blog)).to_list().unwrap();
    assert_eq!(conn.tracked_count(), 2 + 2);
    conn.discard_changes();
    db.like.find(1).execute().unwrap();
    assert_eq!(conn.tracked_count(), 4, "the like, its comment, the writer and the fan");
}

#[test]
fn reload_keeps_the_navigations_of_an_entity() {
    let db = open();
    let run = |text: &str| db.source().lock().execute_batch(text).unwrap();
    let mut post = query!(db.post.include(|p| p.blog).include(|p| p.comments).include(|p| p.editor)).first().execute().unwrap();
    run("UPDATE posts SET title = 'Types', editor_id = 3 WHERE id = 1");
    assert!(db.post.reload(&mut post).unwrap());
    assert_eq!((post.title.as_str(), post.blog.as_ref().unwrap().name.as_str(), post.comments.len()), ("Types", "Rust", 2));
    assert_eq!((post.editor_id, &post.editor), (Some(3), &None), "the old one is not its editor any more");

    // One without `Option` is what the row refers to now.
    let mut comment = query!(db.comment.include(|c| c.writer).then_include(|w| w.written)).first().execute().unwrap();
    run("UPDATE comments SET text = 'Good' WHERE id = 1");
    assert!(db.comment.reload(&mut comment).unwrap());
    assert_eq!((comment.text.as_str(), comment.writer.written.len()), ("Good", 2));
    run("UPDATE comments SET writer_id = 1 WHERE id = 1");
    assert!(db.comment.reload(&mut comment).unwrap());
    assert_eq!((comment.writer.name.as_str(), comment.writer.written.len()), ("Mia", 0));
}

/// More about it is in `graph.rs`.
#[test]
fn an_update_goes_through_the_navigations() {
    let db = open();
    let tom = db.person.find(2).execute().unwrap().unwrap();
    let writer = |id: i64| db.comment.find(id).execute().unwrap().unwrap().writer.name;
    // The person beside the foreign key counts when a comment is added, and the foreign key later.
    let mut comment = Comment { id: 0, post_id: 5, writer_id: 1, writer: tom, text: "First".into(), post: None };
    let added = db.comment.add(&comment);
    db.save_changes().unwrap();
    added.assign_key(&mut comment);
    assert_eq!((comment.writer_id, writer(comment.id)), (2, "Tom".into()));
    comment.writer_id = 1;
    comment.writer.name = "Thomas".into();
    db.comment.update(&comment);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((writer(comment.id), db.person.find(2).execute().unwrap().unwrap().name), ("Mia".into(), "Thomas".into()));

    let mut blog = query!(db.blog.include(|b| b.posts).where_(|b| b.posts.any())).first().execute().unwrap();
    blog.name = "Changed".into();
    blog.posts[0].title = "Changed".into();
    blog.posts.push(Post { id: 0, ..blog.posts[0].clone() });
    db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!((query!(db.post.where_(|p| p.title == "Changed")).count().execute().unwrap(), db.post.count().execute().unwrap()), (2, 6));
}

/// Deleted people are hidden, and so are the posts of other tenants.
#[derive(DbContext)]
struct Filtered<S: DataSource> {
    blog: Table<Blog, S>,
    comment: Table<Comment, S>,
    post: Table<Post, S>,
    like: Table<Like, S>,
    person: Table<Person, S>,
    #[db_context(parameter)]
    least: i64,
}

impl<S: DataSource> OnModelCreating for Filtered<S> {
    fn on_model_creating(&mut self) {
        query!(self.post.has_query_filter("Stars", |p| p.stars >= self.least));
        query!(self.person.has_query_filter("Hidden", |p| p.name != "Tom"));
    }
}

#[test]
fn navigations_have_the_query_filters_of_their_table() {
    let mut db = Filtered::new(open().source().clone(), 3);
    let posts = |db: &Filtered<Shared>| query!(db.blog.include(|b| b.posts)).to_list().unwrap().iter().map(|blog| ids(&blog.posts)).collect::<Vec<_>>();
    assert_eq!(posts(&db), [vec![1, 2, 3], vec![], vec![], vec![]]);
    let good = query!(db.blog.include(|b| b.posts.where_(|p| p.id > 1).order_by_descending(|p| p.id).take(1)));
    assert_eq!(good.to_list().unwrap().iter().map(|blog| ids(&blog.posts)).collect::<Vec<_>>(), [vec![3], vec![], vec![], vec![]]);
    // For the whole query, wherever it is called.
    let all = [vec![1, 2, 3], vec![4], vec![5], vec![]];
    let ignored = [query!(db.blog.include(|b| b.posts)).ignore_query_filters(), query!(db.blog.ignore_query_filters().include(|b| b.posts)), query!(db.blog.include(|b| b.posts)).ignore_query_filters_named(["Stars"])];
    for include in ignored {
        assert_eq!(include.to_list().unwrap().iter().map(|blog| ids(&blog.posts)).collect::<Vec<_>>(), all);
    }
    assert_eq!(query!(db.blog.include(|b| b.posts)).ignore_query_filters_named(["Hidden"]).to_list().unwrap()[1].posts, []);
    // On every level, and for one that may be missing.
    let authors = query!(db.blog.include(|b| b.posts).then_include(|p| p.author)).first().execute().unwrap();
    assert_eq!(authors.posts.iter().map(|post| post.author.is_some()).collect::<Vec<_>>(), [true, true, false]);

    // The filters read the fields of the context when `on_model_creating` runs. A copy of a table
    // keeps what it had.
    let before = db.blog.clone();
    db.least = 5;
    assert_eq!(posts(&db)[0], [1, 2, 3]);
    db.on_model_creating();
    assert_eq!(posts(&db)[0], [1]);
    assert_eq!(ids(&query!(before.include(|b| b.posts)).first().execute().unwrap().posts), [1, 2, 3]);
}

/// `load` is a query of the related table, like any other one.
#[test]
fn a_load_has_the_query_filters_of_the_related_table() {
    let db = Filtered::new(open().source().clone(), 4);
    let mut blog = db.blog.find(1).execute().unwrap().unwrap();
    db.blog.entry(&mut blog).collection(|b| b.posts).load().unwrap();
    assert_eq!(ids(&blog.posts), [1, 3]);
    db.post.entries(&mut blog.posts).reference(|p| p.author).load().unwrap();
    assert_eq!(blog.posts.iter().map(|post| post.author.is_some()).collect::<Vec<_>>(), [true, false]);
    assert_eq!(db.blog.entry(&mut blog).collection(|b| b.posts).query().count().execute().unwrap(), 2);
    let ignored = db.blog.ignore_query_filters();
    assert_eq!(ignored.entry(&mut blog).collection(|b| b.posts).query().count().execute().unwrap(), 3);
    query!(ignored.entry(&mut blog).collection(|b| b.posts.order_by(|p| p.id))).load().unwrap();
    assert_eq!(ids(&blog.posts), [1, 3, 2]);
    // Nothing takes the place of one that must be there.
    let mut comment = db.comment.find(2).execute().unwrap().unwrap();
    comment.writer_id = 2;
    assert!(matches!(db.comment.entry(&mut comment).reference(|c| c.writer).load(), Err(QueryError::NoElements)));
    db.comment.ignore_query_filters().entry(&mut comment).reference(|c| c.writer).load().unwrap();
    assert_eq!(comment.writer.name, "Tom");
}

#[test]
fn an_entity_whose_navigation_without_option_is_filtered_out_is_missing() {
    let db = Filtered::new(open().source().clone(), 0);
    // As an inner join leaves it out, also in Entity Framework.
    let texts = |comments: Vec<Comment>| comments.into_iter().map(|comment| comment.text).collect::<Vec<_>>();
    assert_eq!(texts(db.comment.to_list().unwrap()), ["More", "Why"]);
    assert_eq!(texts(db.comment.ignore_query_filters().to_list().unwrap()), ["Nice", "More", "Why"]);
    assert_eq!(db.comment.count().execute().unwrap(), 3, "a count does not join");
    assert!(db.comment.find(1).execute().unwrap().is_none());
    assert_eq!(query!(db.comment.order_by(|c| c.id)).first().execute().unwrap().text, "More");
    assert_eq!(texts(query!(db.comment.where_(|c| c.id == 1).concat(db.comment.where_(|c| c.id == 2))).to_list().unwrap()), ["More"]);
    // Through another one: the like 1 is of a comment by Tom, and 3 by Tom.
    assert_eq!(db.like.to_list().unwrap().iter().map(|like| like.id).collect::<Vec<_>>(), [2]);
    // An outer join keeps the other side.
    let pairs = query!(db.post.left_join(&db.comment, |p| p.id, |c| c.post_id).order_by(|(p, _)| p.id).then_by(|(_, c)| c.id)).to_list().unwrap();
    let found: Vec<_> = pairs.iter().map(|(post, comment)| (post.id, comment.as_ref().map(|comment| comment.text.as_str()))).collect();
    assert_eq!(found, [(1, None), (1, Some("More")), (2, None), (3, None), (4, Some("Why")), (5, None)]);
    let pairs = query!(db.comment.join(&db.post, |c| c.post_id, |p| p.id).order_by(|(c, _)| c.id)).to_list().unwrap();
    assert_eq!(pairs.iter().map(|(comment, _)| comment.id).collect::<Vec<_>>(), [2, 3]);
    // Each side of a join has the filters of its own query, or none.
    let kept = query!(db.comment.ignore_query_filters().join(&db.like, |c| c.id, |l| l.comment_id).order_by(|(_, l)| l.id)).to_list().unwrap();
    assert_eq!(kept.iter().map(|(comment, like)| (comment.id, like.id)).collect::<Vec<_>>(), [(3, 2)]);
    let kept = query!(db.comment.join(db.like.ignore_query_filters(), |c| c.id, |l| l.comment_id).order_by(|(_, l)| l.id)).to_list().unwrap();
    assert_eq!(kept.iter().map(|(comment, like)| (comment.id, like.id)).collect::<Vec<_>>(), [(3, 2), (3, 3)]);
    // And an include.
    let posts = query!(db.post.include(|p| p.comments)).to_list().unwrap();
    assert_eq!(posts.iter().map(|post| post.comments.len()).collect::<Vec<_>>(), [1, 0, 0, 1, 0]);
    let posts = query!(db.post.include(|p| p.comments.order_by(|c| c.id).take(1))).to_list().unwrap();
    assert_eq!(posts[0].comments[0].id, 2, "the page counts the comments that are left");
}
