// What a database on a server does like SQLite. A test file for one includes it after it has said what `Conn`, `connect`,
// `block` and `DIALECT` are.

use std::collections::BTreeMap;

use enumflags2::{BitFlags, bitflags};
use linqrs::query;
use linqrs::query::{
    CompiledQuery, DataSource, DbContext, DbEnum, Entity, EntityState, ExecutionStrategy, Interceptor, Migration, OnModelCreating, Owned, Param, QueryError, SharedConnection, SqlQuery, Table, Value, functions,
};
use linqrs::sql;
use rust_decimal::Decimal;
use time::macros::{date, datetime, time};
use time::{Date, Duration, OffsetDateTime, PlainDateTime, Time, UtcDateTime};
use uuid::Uuid;

#[derive(DbEnum, Debug, Clone, Copy, PartialEq, Default)]
enum Status {
    #[default]
    Open,
    Paid,
    Sent = 7,
}

#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
#[db_enum(text)]
enum Color {
    Red,
    Green,
}

#[bitflags]
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Right {
    Read = 1,
    Write = 2,
    Own = 4,
}

#[derive(Owned, Debug, Clone, PartialEq)]
struct Address {
    street: Option<String>,
    city: String,
}

#[derive(Owned, Debug, Clone, PartialEq)]
enum Payment {
    Card { number: String, until: Date },
    Cash,
}

/// A column of every type.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "every")]
struct Every {
    id: i64,
    flag: bool,
    small: i16,
    byte: u8,
    int: i32,
    long: i64,
    single: f32,
    double: f64,
    text: String,
    blob: Vec<u8>,
    day: Date,
    at: PlainDateTime,
    utc: UtcDateTime,
    moment: OffsetDateTime,
    clock: Time,
    span: Duration,
    guid: Uuid,
    price: Decimal,
    status: Status,
    color: Color,
    rights: BitFlags<Right>,
    none_text: Option<String>,
    none_at: Option<PlainDateTime>,
    none_guid: Option<Uuid>,
    none_price: Option<Decimal>,
    #[entity(owned)]
    home: Address,
    #[entity(owned)]
    payment: Option<Payment>,
}

fn every(number: i32) -> Every {
    let at = datetime!(2024-02-28 22:30:45.123456) + Duration::hours(i64::from(number) * 13);
    Every {
        id: 0,
        flag: number % 2 == 0,
        small: number as i16 - 3,
        byte: 200 + number as u8,
        int: number * 1000 - 2500,
        long: i64::from(number) - (1 << 40),
        single: number as f32 / 4.0,
        double: f64::from(number) * 1.1,
        text: ["Ann's", "bob", "Zoë \\ 100%", "a_b", ""][number as usize % 5].into(),
        blob: vec![0, 255, number as u8],
        day: at.date(),
        at,
        utc: at.assume_utc().to_utc(),
        moment: at.assume_utc(),
        clock: at.time(),
        span: Duration::minutes(i64::from(number) * 700 - 1500) + Duration::microseconds(5),
        guid: Uuid::from_u128(0x67e5_5044_10b1_426f_9247_bb68_0e5f_e0c8 + number as u128),
        price: Decimal::new(i64::from(number) * 333 - 500, 2),
        status: [Status::Open, Status::Paid, Status::Sent][number as usize % 3],
        color: if number % 2 == 0 { Color::Red } else { Color::Green },
        rights: if number % 2 == 0 { Right::Read | Right::Own } else { Right::Write.into() },
        none_text: (number % 3 == 0).then(|| "some".into()),
        none_at: (number % 3 == 0).then_some(at),
        none_guid: (number % 3 == 0).then(|| Uuid::from_u128(number as u128)),
        none_price: (number % 3 == 0).then(|| Decimal::new(15, 1)),
        home: Address { street: (number % 2 == 0).then(|| "Main".into()), city: "Huế".into() },
        payment: match number % 3 {
            0 => None,
            1 => Some(Payment::Card { number: "1".into(), until: at.date() }),
            _ => Some(Payment::Cash),
        },
    }
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "authors", check("CK_authors_name", "name <> ''"))]
struct Author {
    id: i64,
    #[entity(unique, sql_type = "varchar(100)")]
    name: String,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    name: String,
    #[entity(foreign_key = Author)]
    owner_id: i64,
    #[entity(auto_include)]
    owner: Author,
    #[entity(default = 3)]
    stars: i32,
    #[entity(row_version)]
    version: i64,
    #[entity(computed = "stars * 2", stored)]
    twice: i32,
    posts: Vec<Post>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    likes: i32,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    #[entity(foreign_key = Author)]
    author_id: Option<i64>,
    author: Option<Author>,
    is_deleted: bool,
    #[entity(many_to_many)]
    tags: Vec<Tag>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tags")]
struct Tag {
    id: i64,
    label: String,
}

/// Two tables that refer to each other, and one to itself.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "nodes")]
struct Node {
    id: i64,
    #[entity(foreign_key = Node)]
    parent_id: Option<i64>,
    #[entity(foreign_key = Leaf)]
    leaf_id: Option<i64>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "leaves")]
struct Leaf {
    id: i64,
    #[entity(foreign_key = Node)]
    node_id: i64,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    every: Table<Every, S>,
    author: Table<Author, S>,
    blog: Table<Blog, S>,
    post: Table<Post, S>,
    tag: Table<Tag, S>,
    node: Table<Node, S>,
    #[db_context(parameter)]
    hides_deleted: bool,
}

impl<S: DataSource> OnModelCreating for Db<S> {
    fn on_model_creating(&mut self) {
        if self.hides_deleted {
            query!(self.post.has_query_filter("SoftDeletion", |p| !p.is_deleted));
        }
    }
}

type Shared = SharedConnection<Conn>;

async fn open(name: &str) -> Option<Db<Shared>> {
    let db = Db::new(connect(name).await?, false);
    db.ensure_deleted_async().await.unwrap();
    assert!(db.ensure_created_async().await.unwrap());
    Some(db)
}

/// A database for this test, or the end of the test when there is no server.
macro_rules! open {
    ($name:literal) => {
        match open($name).await {
            Some(db) => db,
            None => return,
        }
    };
}

fn author(name: &str) -> Author {
    Author { id: 0, name: name.into() }
}

fn blog(name: &str, owner: &str) -> Blog {
    Blog { id: 0, name: name.into(), owner_id: 0, owner: author(owner), stars: 0, version: 1, twice: 0, posts: Vec::new() }
}

fn post(title: &str, likes: i32) -> Post {
    Post { id: 0, title: title.into(), likes, blog_id: 0, author_id: None, author: None, is_deleted: false, tags: Vec::new() }
}

fn tag(label: &str) -> Tag {
    Tag { id: 0, label: label.into() }
}

/// Two blogs of two authors with four posts.
async fn seed(db: &Db<Shared>) {
    let mut first = blog("Rust", "Ann");
    first.posts = vec![Post { tags: vec![tag("x"), tag("y")], ..post("a", 5) }, Post { author: Some(author("Cid")), ..post("b", 1) }, post("c", 9)];
    let mut second = blog("Go", "Bob");
    second.posts = vec![post("d", 2)];
    db.blog.add_range([&first, &second]);
    assert_eq!(db.save_changes_async().await.unwrap(), 13);
    db.source().discard_changes();
}

#[tokio::test]
async fn tables_are_created_once() {
    let db = open!("created");
    assert!(!db.ensure_created_async().await.unwrap());
    assert!(db.ensure_deleted_async().await.unwrap());
    assert!(!db.ensure_deleted_async().await.unwrap());
    assert!(db.ensure_created_async().await.unwrap());
    // Those that are missing.
    db.execute_sql_async(sql!("DROP TABLE every")).await.unwrap();
    assert!(db.ensure_created_async().await.unwrap());
    assert_eq!(db.every.count_async().await.unwrap(), 0);
}

#[tokio::test]
async fn every_type_comes_back() {
    let db = open!("types");
    let mut rows: Vec<Every> = (0..12).map(every).collect();
    for row in &mut rows {
        let added = db.every.add(row);
        db.save_changes_async().await.unwrap();
        assert!(added.assign_key(row));
    }
    let read = query!(db.every.as_no_tracking().order_by(|e| e.id)).to_list_async().await.unwrap();
    for (read, row) in read.iter().zip(&rows) {
        assert_eq!(read, row);
    }

    // A value finds its row, in every type.
    let one = rows[6].clone();
    macro_rules! finds {
        ($($field:ident)+) => { $({
            let value = one.$field.clone();
            let found = query!(db.every.where_(|e| e.$field == value).select(|e| e.id)).to_list_async().await.unwrap();
            let expected: Vec<i64> = rows.iter().filter(|row| row.$field == one.$field).map(|row| row.id).collect();
            assert_eq!(found.len(), expected.len(), "{}", stringify!($field));
            assert!(expected.iter().all(|id| found.contains(id)), "{}", stringify!($field));
        })+ };
    }
    finds!(flag small byte int long double text blob day at utc moment clock span guid price status color rights none_text none_at none_guid none_price);
    macro_rules! compares {
        ($($field:ident)+) => { $({
            let value = one.$field.clone();
            let found = query!(db.every.where_(|e| e.$field < value).order_by_descending(|e| e.$field).then_by(|e| e.id).select(|e| e.id)).to_list_async().await.unwrap();
            let mut expected: Vec<&Every> = rows.iter().filter(|row| row.$field < one.$field).collect();
            expected.sort_by(|a, b| b.$field.partial_cmp(&a.$field).unwrap().then(a.id.cmp(&b.id)));
            assert_eq!(found, expected.iter().map(|row| row.id).collect::<Vec<_>>(), "{}", stringify!($field));
        })+ };
    }
    compares!(small byte int long single double day at utc moment clock span price);
    // A list of them.
    let (guids, days, prices) = ([rows[1].guid, rows[2].guid], [rows[3].day], [rows[4].price, rows[5].price]);
    assert_eq!(query!(db.every.where_(|e| guids.contains(&e.guid) || days.contains(&e.day) || prices.contains(&e.price)).count()).execute_async().await.unwrap(), rows.iter().filter(|e| guids.contains(&e.guid) || days.contains(&e.day) || prices.contains(&e.price)).count());

    // Every column changes, also to `NULL` and back.
    let id = rows[0].id;
    for number in [7, 0, 5] {
        let mut row = db.every.find_async(id).await.unwrap().unwrap();
        row = Every { id: row.id, ..every(number) };
        db.every.update(&row);
        db.save_changes_async().await.unwrap();
        assert_eq!(db.every.as_no_tracking().find_async(id).await.unwrap(), Some(row));
    }
    // A moment in another zone is the same one.
    let there = rows[6].moment.to_offset(time::macros::offset!(+7));
    assert_eq!(query!(db.every.where_(|e| e.moment == there).count()).execute_async().await.unwrap(), 1);
    assert_eq!(query!(db.every.where_(|e| e.home.city == "Huế" && matches!(e.payment, Some(Payment::Card { .. }))).count()).execute_async().await.unwrap(), rows[1..].iter().filter(|row| matches!(row.payment, Some(Payment::Card { .. }))).count());
    assert!(query!(db.every.where_(|e| e.rights.contains(Right::Own)).any()).execute_async().await.unwrap());
}

#[tokio::test]
async fn entities_are_saved_with_others() {
    let db = open!("graph");
    let mut own = blog("Rust", "Ann");
    own.posts = vec![Post { tags: vec![tag("x")], ..post("a", 5) }, Post { author: Some(author("Cid")), ..post("b", 1) }];
    let added = db.blog.add(&own);
    assert_eq!(db.save_changes_async().await.unwrap(), 7);
    added.assign_key(&mut own);
    assert_eq!((own.stars, own.twice, own.owner_id), (3, 6, own.owner.id));
    let read = async || query!(db.blog.include(|b| b.posts.order_by(|p| p.title)).then_include(|p| p.tags).include(|b| b.posts.order_by(|p| p.title)).then_include(|p| p.author)).as_no_tracking().first_async().await.unwrap();
    assert_eq!(read().await, own);
    db.blog.update(&own);
    assert_eq!(db.save_changes_async().await.unwrap(), 0);

    own.stars = 0;
    own.posts[0].tags.clear();
    own.posts[0].likes = 6;
    own.posts.remove(1);
    own.posts.push(Post { tags: vec![tag("z")], ..post("c", 0) });
    let updated = db.blog.update(&own);
    db.save_changes_async().await.unwrap();
    updated.assign_key(&mut own);
    updated.assign_row_version(&mut own);
    assert_eq!((own.version, own.twice), (2, 0));
    assert_eq!(read().await, own);

    // Another writer.
    db.execute_sql_async(sql!("UPDATE blogs SET version = version + 1")).await.unwrap();
    own.name = "R".into();
    db.blog.update(&own);
    assert!(matches!(db.save_changes_async().await, Err(QueryError::RowNotFound { .. })));
    assert!(db.blog.reload_async(&mut own).await.unwrap());
    assert_eq!((own.name.as_str(), own.version), ("Rust", 3));
    db.blog.remove(&own);
    db.save_changes_async().await.unwrap();
    assert_eq!((db.post.count_async().await.unwrap(), db.tag.count_async().await.unwrap(), db.author.count_async().await.unwrap()), (0, 2, 2));

    // Those that refer to each other.
    let node = db.node.add(&Node { id: 0, parent_id: None, leaf_id: None });
    db.source().queue(linqrs::query::Change::insert(&Leaf { id: 0, node_id: node.temporary_key() }));
    db.node.add(&Node { id: 0, parent_id: Some(node.temporary_key()), leaf_id: None });
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
}

#[tokio::test]
async fn a_failed_save_writes_nothing_and_can_be_corrected() {
    let db = open!("failed_save");
    let mut second = author("Ann");
    db.author.add(&author("Ann"));
    second.id = db.author.add(&second).temporary_key();
    assert!(matches!(db.save_changes_async().await, Err(QueryError::Database(_))));
    assert_eq!(db.author.count_async().await.unwrap(), 0);
    second.name = "Bob".into();
    db.author.update(&second);
    assert_eq!(db.save_changes_async().await.unwrap(), 2);
    db.author.add(&author(""));
    assert!(db.save_changes_async().await.unwrap_err().to_string().contains("CK_authors_name"));
    db.source().discard_changes();

    // In a transaction, the other statements stay.
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("Cid"));
    db.save_changes_async().await.unwrap();
    db.author.add(&author("Ann"));
    assert!(db.save_changes_async().await.is_err());
    db.source().discard_changes();
    db.author.add(&author("Dan"));
    db.save_changes_async().await.unwrap();
    transaction.commit_async().await.unwrap();
    assert_eq!(db.author.count_async().await.unwrap(), 4);
}

#[tokio::test]
async fn transactions_and_savepoints() {
    let db = open!("transactions");
    let names = async || query!(db.author.order_by(|a| a.id).select(|a| a.name)).to_list_async().await.unwrap();
    let add = async |name: &str| {
        db.author.add(&author(name));
        db.save_changes_async().await.unwrap();
    };
    {
        let _dropped = db.begin_transaction_async().await.unwrap();
        add("lost").await;
        assert!(db.begin_transaction_async().await.is_err());
    }
    assert!(names().await.is_empty());
    let transaction = db.begin_transaction_async().await.unwrap();
    add("a").await;
    transaction.create_savepoint_async("one").await.unwrap();
    add("b").await;
    transaction.create_savepoint_async("two").await.unwrap();
    add("c").await;
    transaction.rollback_to_savepoint_async("two").await.unwrap();
    assert_eq!(names().await, ["a", "b"]);
    transaction.release_savepoint_async("two").await.unwrap();
    transaction.rollback_to_savepoint_async("one").await.unwrap();
    assert!(transaction.rollback_to_savepoint_async("two").await.is_err());
    add("d").await;
    transaction.commit_async().await.unwrap();
    assert_eq!(names().await, ["a", "d"]);
    let transaction = db.source().begin_deferred_transaction_async().await.unwrap();
    assert_eq!(names().await.len(), 2);
    transaction.rollback_async().await.unwrap();
    // Another connection sees only what is committed.
    let other = Db::new(connect("transactions").await.unwrap(), false);
    let transaction = db.begin_transaction_async().await.unwrap();
    add("e").await;
    assert_eq!(other.author.count_async().await.unwrap(), 2);
    transaction.commit_async().await.unwrap();
    assert_eq!(other.author.count_async().await.unwrap(), 3);
}

#[tokio::test]
async fn queries_find_what_linq_finds() {
    let db = open!("queries");
    seed(&db).await;
    let titles = async |query: linqrs::query::Queryable<Post, String, linqrs::query::Ordered, Shared>| query.to_list_async().await.unwrap();
    assert_eq!(titles(query!(db.post.where_(|p| p.likes > 1 && p.title != "c").order_by(|p| p.title).select(|p| p.title))).await, ["a", "d"]);
    assert_eq!(titles(query!(db.post.where_(|p| p.blog_id > 0 && p.author == None).order_by_descending(|p| p.likes).select(|p| p.title))).await, ["c", "a", "d"]);
    assert_eq!(titles(query!(db.post.where_(|p| p.author.name == "Cid" || p.tags.where_(|t| t.label == "y").any()).order_by(|p| p.id).select(|p| p.title + "!"))).await, ["a!", "b!"]);
    assert_eq!(query!(db.blog.order_by(|b| b.id).select(|b| (b.owner.name, b.posts.count(), b.posts.max(|p| p.likes)))).to_list_async().await.unwrap(), [("Ann".into(), 3, Some(9)), ("Bob".into(), 1, Some(2))]);
    assert_eq!(query!(db.post.order_by(|p| p.id).skip(1).take(2).select(|p| p.title)).to_list_async().await.unwrap(), ["b", "c"]);
    assert_eq!(query!(db.post.group_by(|p| p.blog_id).order_by(|g| g.key()).select(|g| (g.count(), g.sum(|p| p.likes), g.average(|p| p.likes)))).to_list_async().await.unwrap(), [(3, 15, 5.0), (1, 2, 2.0)]);
    let more = 1;
    assert_eq!(query!(db.post.group_by(|p| p.likes % 2 + more).where_(|g| g.count() > 1).select(|g| (g.key(), g.count()))).to_list_async().await.unwrap(), [(2, 3)]);
    let wanted = ["b".to_owned()];
    assert_eq!(query!(db.post.group_by(|p| wanted.contains(&p.title)).order_by(|g| g.count()).select(|g| (g.key(), g.count()))).to_list_async().await.unwrap(), [(true, 1), (false, 3)]);
    assert_eq!(query!(db.post.join(&db.blog, |p| p.blog_id, |b| b.id).order_by(|(p, _)| p.id).select(|(p, b)| (p.title, b.name))).to_list_async().await.unwrap()[3], ("d".into(), "Go".into()));
    assert_eq!(query!(db.post.left_join(&db.author, |p| p.author_id, |a| Some(a.id)).order_by(|(p, _)| p.id).select(|(p, a)| (p.id, Some(a.name)))).to_list_async().await.unwrap().iter().filter(|(_, name)| name.is_some()).count(), 1);
    assert_eq!(query!(db.post.where_(|p| p.likes > 4).select(|p| p.title)).union(query!(db.post.where_(|p| p.likes < 3).select(|p| p.title))).count_async().await.unwrap(), 4);
    assert_eq!(query!(db.post.select(|p| p.likes > 4)).distinct().count_async().await.unwrap(), 2);
    assert_eq!((db.post.any_async().await.unwrap(), query!(db.post.all(|p| p.likes > 0)).execute_async().await.unwrap()), (true, true));
    assert!(db.post.first_or_default_async().await.unwrap().is_some());
    assert!(matches!(db.post.single_async().await, Err(QueryError::MoreThanOneElement)));
    assert_eq!(query!(db.post.order_by(|p| if p.title == "c" { 0 } else { p.likes }).select(|p| if p.likes > 4 { "much" } else { "little" })).to_list_async().await.unwrap(), ["much", "little", "little", "much"]);
    let wanted: Vec<i64> = query!(db.post.where_(|p| p.likes > 1).select(|p| p.id)).to_list_async().await.unwrap();
    assert_eq!(query!(db.post.where_(|p| wanted.contains(&p.id)).count()).execute_async().await.unwrap(), 3);
    assert_eq!(query!(db.post.where_(|p| wanted[..0].contains(&p.id)).count()).execute_async().await.unwrap(), 0);
    let blogs = query!(db.blog.include(|b| b.posts.order_by_descending(|p| p.likes).take(2)).order_by(|b| b.id)).to_list_async().await.unwrap();
    assert_eq!(blogs[0].posts.iter().map(|post| post.title.as_str()).collect::<Vec<_>>(), ["c", "a"]);
    let mut first = db.post.find_async(blogs[0].posts[1].id).await.unwrap().unwrap();
    query!(db.post.entry(&mut first).collection(|p| p.tags.order_by(|t| t.label))).load_async().await.unwrap();
    assert_eq!(first.tags.len(), 2);

    let filtered = Db::new(db.source().clone(), true);
    query!(db.post.where_(|p| p.title == "a").execute_update_async(|p| (p.is_deleted.set(true), p.likes.set(p.likes + 1)))).await.unwrap();
    assert_eq!((filtered.post.count_async().await.unwrap(), filtered.post.ignore_query_filters().count_async().await.unwrap()), (3, 4));
}

/// The functions of strings and numbers, compared with those of Rust.
#[tokio::test]
async fn functions_are_those_of_rust() {
    let db = open!("functions");
    for number in 0..10 {
        db.every.add(&every(number));
    }
    db.save_changes_async().await.unwrap();
    let rows = query!(db.every.order_by(|e| e.id)).to_list_async().await.unwrap();
    macro_rules! same {
        ($(|$e:ident| $sql:expr => $rust:expr;)+) => { $({
            let read = query!(db.every.order_by(|e| e.id).select(|$e| $sql)).to_list_async().await.unwrap();
            let expected: Vec<_> = rows.iter().map(|$e| $rust).collect();
            assert_eq!(read, expected, "{}", stringify!($sql));
        })+ };
    }
    let (part, low) = ("b".to_owned(), "\\".to_owned());
    same! {
        |e| e.text.to_uppercase() => e.text.to_uppercase();
        |e| e.text.contains("b") => e.text.contains('b');
        |e| e.text.starts_with("a_") => e.text.starts_with("a_");
        |e| e.text.ends_with("%") => e.text.ends_with('%');
        |e| e.text.contains(&part) => e.text.contains(&part);
        |e| e.text.contains(&low) => e.text.contains(&low);
        |e| e.text.len() => e.text.chars().count();
        |e| e.text.replace("b", "é") => e.text.replace('b', "é");
        |e| e.text + "-" + e.home.city => format!("{}-{}", e.text, e.home.city);
        |e| e.text.is_empty() => e.text.is_empty();
        |e| functions::substring(e.home.city, 1, 1) => e.home.city.chars().skip(1).take(1).collect::<String>();
        |e| e.int + 1 => e.int + 1;
        |e| e.int % 7 => e.int % 7;
        |e| e.int / 7 => e.int / 7;
        |e| -e.int => -e.int;
        |e| e.int.abs() => e.int.abs();
        |e| e.long * 2 => e.long * 2;
        |e| e.price * Decimal::from(e.int) => (e.price * Decimal::from(e.int)).normalize();
        |e| e.int as f64 / 8.0 => f64::from(e.int) / 8.0;
        |e| e.single as i32 => e.single as i32;
        |e| (e.int as f64 / 1000.0).floor() => (f64::from(e.int) / 1000.0).floor();
        |e| e.none_text.unwrap_or("none") => e.none_text.clone().unwrap_or("none".into());
        |e| e.at.year() => e.at.year();
        |e| e.at.month() => e.at.month();
        |e| e.at.day() => e.at.day();
        |e| e.at.ordinal() => e.at.ordinal();
        |e| e.at.weekday() => e.at.weekday();
        |e| e.at.hour() => e.at.hour();
        |e| e.at.minute() => e.at.minute();
        |e| e.at.second() => e.at.second();
        |e| e.at.millisecond() => e.at.millisecond();
        |e| e.at.microsecond() => e.at.microsecond();
        |e| e.at.date() => e.at.date();
        |e| e.at.time() => e.at.time();
        |e| e.day.month() => e.day.month();
        |e| e.clock.hour() => e.clock.hour();
        |e| e.utc.hour() => e.utc.hour();
        |e| e.moment.date() => e.moment.date();
    }
    assert_eq!(query!(db.every.sum(|e| e.price)).execute_async().await.unwrap(), rows.iter().map(|e| e.price).sum());
    assert_eq!(query!(db.every.sum(|e| e.long)).execute_async().await.unwrap(), rows.iter().map(|e| e.long).sum::<i64>());
    assert_eq!(query!(db.every.max(|e| e.at)).execute_async().await.unwrap(), rows.iter().map(|e| e.at).max());
    assert_eq!(query!(db.every.min(|e| e.span)).execute_async().await.unwrap(), rows.iter().map(|e| e.span).min());
    assert_eq!(query!(db.every.average(|e| e.price)).execute_async().await.unwrap().map(|average| (average * 1000.0).round()), Some((rows.iter().map(|e| e.price).sum::<Decimal>() * Decimal::from(1000) / Decimal::from(rows.len())).round().try_into().unwrap()));
    assert_eq!(query!(db.every.average(|e| e.int)).execute_async().await.unwrap(), Some(rows.iter().map(|e| f64::from(e.int)).sum::<f64>() / rows.len() as f64));
    assert_eq!(query!(db.every.where_(|e| e.int < -100_000).sum(|e| e.long)).execute_async().await.unwrap(), 0);
}

/// Calculations with dates, as in Rust.
#[tokio::test]
async fn dates_are_calculated_as_in_rust() {
    let db = open!("dates");
    for number in 0..10 {
        db.every.add(&every(number));
    }
    db.save_changes_async().await.unwrap();
    let rows = query!(db.every.order_by(|e| e.id)).to_list_async().await.unwrap();
    macro_rules! same {
        ($(|$e:ident| $sql:expr => $rust:expr;)+) => { $({
            let read = query!(db.every.order_by(|e| e.id).select(|$e| $sql)).to_list_async().await.unwrap();
            let expected: Vec<_> = rows.iter().map(|$e| $rust).collect();
            assert_eq!(read, expected, "{}", stringify!($sql));
        })+ };
    }
    let (week, bit) = (Duration::days(7), Duration::hours(30) + Duration::milliseconds(5));
    let (at, day, clock, moment) = (datetime!(2024-03-01 12:00:00.5), date!(2024-03-01), time!(12:00), datetime!(2024-03-01 12:00 UTC));
    same! {
        |e| e.at + week => e.at + week;
        |e| e.at - bit => e.at - bit;
        |e| e.moment + bit => e.moment + bit;
        |e| e.utc - bit => e.utc - bit;
        |e| e.day + bit => e.day + bit;
        |e| e.day - week => e.day - week;
        |e| e.clock + bit => e.clock + bit;
        |e| e.at + e.span => e.at + e.span;
        |e| e.at + Duration::days(e.small) => e.at + Duration::days(i64::from(e.small));
        |e| e.at - at => e.at - at;
        |e| at - e.at => at - e.at;
        |e| e.day - day => e.day - day;
        |e| e.clock - clock => e.clock - clock;
        |e| e.moment - moment => e.moment - moment;
        |e| e.span + bit => e.span + bit;
        |e| e.span - e.span => e.span - e.span;
        |e| (e.at - at).whole_days() => (e.at - at).whole_days();
        |e| (e.at - at).whole_hours() => (e.at - at).whole_hours();
        |e| e.span.whole_minutes() => e.span.whole_minutes();
        |e| functions::add_months(e.at, 1) => functions_add_months(e.at.date(), 1).with_time(e.at.time());
        |e| functions::add_months(e.day, -13) => functions_add_months(e.day, -13);
        |e| functions::add_years(e.day, 1) => functions_add_months(e.day, 12);
    }
    let seconds = query!(db.every.order_by(|e| e.id).select(|e| e.span.as_seconds_f64())).to_list_async().await.unwrap();
    assert!(seconds.iter().zip(&rows).all(|(read, row)| (read - row.span.as_seconds_f64()).abs() < 1e-6));
    let found = query!(db.every.where_(|e| e.at + week > at && e.at - at < Duration::days(5)).count()).execute_async().await.unwrap();
    assert_eq!(found, rows.iter().filter(|e| e.at + week > at && e.at - at < Duration::days(5)).count());
}

/// `AddMonths` of .NET.
fn functions_add_months(day: Date, months: i32) -> Date {
    let month = day.year() * 12 + i32::from(u8::from(day.month())) - 1 + months;
    let (year, month) = (month.div_euclid(12), time::Month::try_from(month.rem_euclid(12) as u8 + 1).unwrap());
    (1..=day.day()).rev().find_map(|day| Date::from_calendar_date(year, month, day).ok()).unwrap()
}

#[tokio::test]
async fn bulk_changes_streams_batches_and_compiled_queries() {
    use futures_util::TryStreamExt as _;

    let db = open!("bulk");
    seed(&db).await;
    assert_eq!(query!(db.post.where_(|p| p.author.name == "Cid").execute_update_async(|p| (p.likes.set(p.likes * 10), p.title.set(p.title + "?")))).await.unwrap(), 1);
    assert_eq!(query!(db.post.where_(|p| p.likes == 10).select(|p| p.title)).to_list_async().await.unwrap(), ["b?"]);
    // The old values count on the right side, wherever they are.
    query!(db.post.where_(|p| p.title == "d").execute_update_async(|p| (p.likes.set(p.likes + 1), p.author_id.set(None), p.title.set(if p.likes == 2 { "old" } else { "new" })))).await.unwrap();
    assert_eq!(query!(db.post.where_(|p| p.likes == 3).select(|p| p.title)).to_list_async().await.unwrap(), ["old"]);
    let streamed: Vec<String> = query!(db.post.order_by(|p| p.id).select(|p| p.title)).as_stream().try_collect().await.unwrap();
    assert_eq!(streamed, ["a", "b?", "c", "old"]);
    let (count, likes, first) = db.source().batch_async((db.post.count(), query!(db.post.sum(|p| p.likes)), query!(db.post.order_by(|p| p.id)).first())).await.unwrap();
    assert_eq!((count, likes, first.title.as_str()), (4, 27, "a"));
    let popular = CompiledQuery::<(i32, String), Post>::on(DIALECT, |(likes, title): (Param<i32>, Param<String>)| query!(Post::query().where_(|p| p.likes > likes && p.title != title).order_by(|p| p.id)));
    assert_eq!(popular.to_list_async(&db, (4, "c".into())).await.unwrap().len(), 2);
    let found = CompiledQuery::<(String, String, i32, i32), Post>::on(DIALECT, |(part, start, three, two): (Param<String>, Param<String>, Param<i32>, Param<i32>)| {
        query!(Post::query().where_(|p| (p.title.contains(part) || p.title.starts_with(start)) && p.likes / two == three).order_by(|p| p.id))
    });
    let titles: Vec<String> = found.to_list_async(&db, ("?".into(), "o".into(), 5, 2)).await.unwrap().into_iter().map(|post| post.title).collect();
    assert_eq!(titles, ["b?"]);
    assert_eq!(found.to_list_async(&db, ("%".into(), "ol".into(), 1, 2)).await.unwrap().len(), 1);
    assert_eq!(query!(db.post.where_(|p| p.tags.any()).execute_delete_async()).await.unwrap(), 1);
    assert_eq!(query!(db.post.where_(|p| p.likes > 5 || p.likes == 3 && p.title.len() == 3).execute_delete_async()).await.unwrap(), 3);
    let name = "Ann";
    assert_eq!(db.sql_query::<(i64, String)>(sql!("SELECT id, name FROM authors WHERE name = {name}")).to_list_async().await.unwrap().len(), 1);
    assert_eq!(db.author.from_sql(sql!("SELECT * FROM authors WHERE name <> {name}")).count_async().await.unwrap(), 2);
}

#[tokio::test]
async fn migrations_run_once() {
    let db = open!("migrations");
    db.ensure_deleted_async().await.unwrap();
    const FIRST: Migration = Migration::new("1_first", "CREATE TABLE things (id integer PRIMARY KEY); INSERT INTO things VALUES (1); INSERT INTO things VALUES (2)");
    const SECOND: Migration = Migration::new("2_second", "ALTER TABLE things ADD name varchar(20)");
    const WRONG: Migration = Migration::new("3_wrong", "INSERT INTO things (id) VALUES (3); INSERT INTO nothing VALUES (1)");
    assert!(db.applied_migrations_async().await.unwrap().is_empty());
    assert_eq!(db.migrate_async(&[FIRST]).await.unwrap(), ["1_first"]);
    assert_eq!(db.migrate_async(&[FIRST, SECOND]).await.unwrap(), ["2_second"]);
    assert!(matches!(db.migrate_async(&[FIRST, SECOND, WRONG]).await, Err(QueryError::Migration { id, .. }) if id == "3_wrong"));
    assert_eq!(db.applied_migrations_async().await.unwrap(), ["1_first", "2_second"]);

    // A statement that was prepared before a column changed.
    let names = async || db.sql_query::<(i64, Option<String>)>(sql!("SELECT id, name FROM things WHERE id < {}", 2)).to_list_async().await.unwrap();
    assert_eq!(names().await, [(1, None)]);
    db.migrate_async(&[FIRST, SECOND, Migration::new("3_third", RETYPE)]).await.unwrap();
    assert_eq!(names().await, [(1, None)]);

    // Several at once.
    db.ensure_deleted_async().await.unwrap();
    let mut running = Vec::new();
    for _ in 0..4 {
        let conn = connect("migrations").await.unwrap();
        running.push(tokio::spawn(async move { conn.migrate_async(&[FIRST, SECOND]).await }));
    }
    let mut ran = 0;
    for task in running {
        ran += task.await.unwrap().unwrap().len();
    }
    assert_eq!(ran, 2);
}

#[tokio::test]
async fn interceptors_and_retries() {
    struct Audit;

    impl Interceptor for Audit {
        fn executing(&self, command: &mut SqlQuery) -> Result<(), QueryError> {
            command.sql.push_str(" /* app */");
            Ok(())
        }

        fn saving_changes(&self, changes: &mut [linqrs::query::Change]) -> Result<(), QueryError> {
            for change in changes.iter_mut().filter(|change| change.table() == "posts") {
                match change.state() {
                    EntityState::Deleted => change.update_instead("is_deleted", true),
                    _ => drop(change.set("title", "set")),
                }
            }
            Ok(())
        }
    }

    let db = open!("interceptors");
    seed(&db).await;
    db.source().add_interceptor(Audit);
    let mut one = db.post.first_async().await.unwrap();
    one.likes = 100;
    db.post.update(&one);
    db.save_changes_async().await.unwrap();
    let mut one = db.post.as_no_tracking().find_async(one.id).await.unwrap().unwrap();
    assert_eq!((one.title.as_str(), one.is_deleted), ("set", false));
    db.post.remove(&one);
    db.save_changes_async().await.unwrap();
    one = db.post.as_no_tracking().find_async(one.id).await.unwrap().unwrap();
    assert!(one.is_deleted);
    let error = ExecutionStrategy::retry_on_failure().execute_async(async || db.execute_sql_async(sql!("SELECT * FROM missing")).await).await.unwrap_err();
    assert!(!error.is_transient());
}

/// The operations stop at every place where they wait for the server, and the connection goes on.
#[tokio::test]
async fn cancelled_operations_leave_the_connection_usable() {
    async fn cancel_after<F: Future>(polls: usize, future: F) -> bool {
        let mut future = std::pin::pin!(future);
        let mut left: usize = polls;
        std::future::poll_fn(|context| {
            left -= 1;
            match future.as_mut().poll(context) {
                std::task::Poll::Ready(_) => std::task::Poll::Ready(true),
                std::task::Poll::Pending if left == 0 => std::task::Poll::Ready(false),
                std::task::Poll::Pending => std::task::Poll::Pending,
            }
        })
        .await
    }

    let db = open!("cancelled");
    for polls in 1..60 {
        db.source().discard_changes();
        query!(db.author.execute_delete_async()).await.unwrap();
        db.author.add(&author("Ann"));
        db.author.add(&author("Bob"));
        let ended = cancel_after(polls, db.save_changes_async()).await;
        let stored = db.author.as_no_tracking().count_async().await.unwrap();
        assert!(stored == 0 || stored == 2, "{polls}: {stored}");
        assert_eq!(db.source().has_changes(), stored == 0, "{polls}, ended {ended}");
        db.save_changes_async().await.unwrap();
        assert_eq!(db.author.as_no_tracking().count_async().await.unwrap(), 2, "{polls}, ended {ended}");

        let transaction = db.begin_transaction_async().await.unwrap();
        transaction.create_savepoint_async("s").await.unwrap();
        db.author.add(&author("Cid"));
        db.save_changes_async().await.unwrap();
        let back = cancel_after(polls, transaction.rollback_to_savepoint_async("s")).await;
        assert_eq!(db.author.count_async().await.unwrap(), 2, "{polls}, {back}");
        db.author.add(&author("Dan"));
        db.save_changes_async().await.unwrap();
        let committed = cancel_after(polls, transaction.commit_async()).await;
        let stored = db.author.as_no_tracking().count_async().await.unwrap();
        assert!(stored == 3 || (stored == 2 && !committed), "{polls}: {stored}");
        if ended && back && committed {
            return;
        }
    }
    panic!("the operations never ended");
}

#[tokio::test]
async fn a_pool_reads_and_a_request_writes() {
    let db = open!("pool");
    seed(&db).await;
    let pool = pool("pool").await;
    let reads = Db::new(pool.clone(), false);
    assert_eq!(query!(reads.post.where_(|p| p.likes > 1)).count_async().await.unwrap(), 3);
    assert!(!reads.ensure_created_async().await.unwrap());
    let request = Db::new(acquire(&pool).await, false);
    let transaction = request.begin_transaction_async().await.unwrap();
    request.author.add(&author("Eve"));
    request.save_changes_async().await.unwrap();
    // A connection in a transaction does not go back.
    std::mem::forget(transaction);
    drop(request);
    assert_eq!(reads.author.count_async().await.unwrap(), 3);
}

/// Random programs with three rows: what is saved is what they say.
#[tokio::test]
async fn random_saves_agree_with_the_program() {
    let db = open!("random");
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % end as u64) as usize
    };
    let mut rows: BTreeMap<i64, Every> = BTreeMap::new();
    for step in 0..120 {
        let ids: Vec<i64> = rows.keys().copied().collect();
        match below(4) {
            0 | 1 if ids.len() < 6 => {
                let mut row = every(below(40) as i32);
                let added = db.every.add(&row);
                db.save_changes_async().await.unwrap();
                added.assign_key(&mut row);
                rows.insert(row.id, row);
            }
            2 if !ids.is_empty() => {
                let id = ids[below(ids.len())];
                db.every.remove(&rows.remove(&id).unwrap());
                db.save_changes_async().await.unwrap();
            }
            _ if !ids.is_empty() => {
                let id = ids[below(ids.len())];
                let row = Every { id, ..every(below(40) as i32) };
                db.every.update(&row);
                db.save_changes_async().await.unwrap();
                rows.insert(id, row);
            }
            _ => {}
        }
        let stored = query!(db.every.as_no_tracking().order_by(|e| e.id)).to_list_async().await.unwrap();
        assert_eq!(stored, rows.values().cloned().collect::<Vec<_>>(), "{step}");
    }
}

#[test]
fn a_blocking_program_does_the_same() {
    let Some(conn) = block("blocking") else {
        return;
    };
    let db = Db::new(conn, false);
    db.ensure_deleted().unwrap();
    assert!(db.ensure_created().unwrap() && !db.ensure_created().unwrap());
    let mut own = blog("Rust", "Ann");
    own.posts = vec![post("a", 1), post("b", 2)];
    let added = db.blog.add(&own);
    assert_eq!(db.save_changes().unwrap(), 4);
    added.assign_key(&mut own);
    assert_eq!(query!(db.blog.include(|b| b.posts.order_by(|p| p.id))).as_no_tracking().first().execute().unwrap(), own);
    let transaction = db.begin_transaction().unwrap();
    transaction.create_savepoint("s").unwrap();
    own.name = "Go".into();
    let updated = db.blog.update(&own);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut own);
    transaction.rollback_to_savepoint("s").unwrap();
    transaction.commit().unwrap();
    assert_eq!(query!(db.blog.select(|b| b.name)).to_list().unwrap(), ["Rust"]);
    {
        let _dropped = db.begin_transaction().unwrap();
        query!(db.post.execute_delete()).unwrap();
    }
    assert_eq!(db.post.count().execute().unwrap(), 2);
    let mut titles = Vec::new();
    db.source().execute_sql(sql!("UPDATE posts SET likes = likes + {}", 1)).unwrap();
    for post in query!(db.post.where_(|p| p.likes > 2)).to_list().unwrap() {
        titles.push(post.title);
    }
    assert_eq!(titles, ["b"]);
    db.source().discard_changes();
    let mut loaded = db.blog.first().execute().unwrap();
    assert!(db.blog.reload(&mut loaded).unwrap());
    assert_eq!(db.source().batch((db.post.count(), db.author.count())).unwrap(), (2, 1));
    db.source().set_command_timeout(std::time::Duration::from_secs(9)).unwrap();
    assert_eq!(db.migrate(&[Migration::new("1", "CREATE TABLE extra (id integer)")]).unwrap(), ["1"]);
    assert_eq!(db.applied_migrations().unwrap(), ["1"]);
}

/// A parameter keeps its type wherever it is, and is only sent once.
#[tokio::test]
async fn a_value_may_be_anywhere() {
    let db = open!("anywhere");
    seed(&db).await;
    let (one, text, none) = (1, "x".to_owned(), None::<i32>);
    let read = query!(db.post.order_by(|p| p.id).select(|p| (if p.likes > one { one } else { 0 }, text.clone(), p.likes.abs() + one, p.author_id.unwrap_or(0) > 0))).to_list_async().await.unwrap();
    assert_eq!(read[0], (1, "x".into(), 6, false));
    let _ = none;
    let value: Vec<Vec<Value>> = linqrs::query::AsyncExecutor::fetch(db.source(), sql!("SELECT {one} + 1").to_sql(DIALECT)).await.unwrap();
    assert_eq!(value, [[Value::Int(2)]]);
}

/// Durations in columns, in parameters and calculated ones, together.
#[tokio::test]
async fn durations_are_the_same_wherever_they_come_from() {
    let db = open!("durations");
    for number in 0..8 {
        db.every.add(&every(number));
    }
    db.save_changes_async().await.unwrap();
    let rows = query!(db.every.order_by(|e| e.id)).to_list_async().await.unwrap();
    let (at, hour, long) = (datetime!(2024-03-01 0:00), Duration::HOUR, Duration::days(500) + Duration::microseconds(3));
    macro_rules! same {
        ($(|$e:ident| $sql:expr => $rust:expr;)+) => { $({
            let read = query!(db.every.order_by(|e| e.id).select(|$e| $sql)).to_list_async().await.unwrap();
            assert_eq!(read, rows.iter().map(|$e| $rust).collect::<Vec<_>>(), "{}", stringify!($sql));
        })+ };
    }
    same! {
        |e| e.span < hour => e.span < hour;
        |e| e.span + hour < hour => e.span + hour < hour;
        |e| e.at - at < e.span => e.at - at < e.span;
        |e| e.at - at > -hour => e.at - at > -hour;
        |e| e.at + long => e.at + long;
        |e| e.span + long => e.span + long;
        |e| if e.id > 3 { e.span } else { hour } => if e.id > 3 { e.span } else { hour };
        |e| if e.id > 3 { e.at - at } else { e.span } => if e.id > 3 { e.at - at } else { e.span };
        |e| (if e.id > 3 { e.at - at } else { hour }) < e.span => (if e.id > 3 { e.at - at } else { hour }) < e.span;
        |e| Duration::hours(e.small) + e.span => Duration::hours(i64::from(e.small)) + e.span;
        |e| (e.span + long).whole_days() => (e.span + long).whole_days();
        |e| e.none_at.unwrap_or(at) - at => e.none_at.unwrap_or(at) - at;
        |e| if e.flag { e.day } else { at.date() } => if e.flag { e.day } else { at.date() };
        |e| if e.flag { e.clock } else { at.time() } => if e.flag { e.clock } else { at.time() };
        |e| e.none_price.unwrap_or(Decimal::ONE) + e.price => e.none_price.unwrap_or(Decimal::ONE) + e.price;
    }
    assert_eq!(query!(db.every.sum(|e| e.span)).execute_async().await.unwrap(), rows.iter().map(|e| e.span).sum::<Duration>());
    assert_eq!(query!(db.every.max(|e| e.at - at)).execute_async().await.unwrap(), rows.iter().map(|e| e.at - at).max());
    let groups = query!(db.every.group_by(|e| (e.at - at > hour, e.span + hour)).order_by(|g| g.key().1).select(|g| (g.key().1, g.count()))).to_list_async().await.unwrap();
    assert_eq!(groups, rows.iter().map(|e| (e.span + hour, 1)).collect::<Vec<_>>());
    let spans = [rows[0].span, rows[3].span];
    assert_eq!(query!(db.every.where_(|e| spans.contains(&e.span)).count()).execute_async().await.unwrap(), 2);
    assert_eq!(query!(db.every.where_(|e| spans.contains(&(e.span + Duration::ZERO))).count()).execute_async().await.unwrap(), 2);
    // The same in queries that are translated before the values are there.
    type Times = (Duration, OffsetDateTime, Decimal, Duration);
    let compiled = CompiledQuery::<Times, i64>::on(DIALECT, |(span, moment, price, length): (Param<Duration>, Param<OffsetDateTime>, Param<Decimal>, Param<Duration>)| {
        query!(Every::query().where_(|e| e.span > span && e.moment < moment && e.price != price && e.at - at < length && e.at + length > at).order_by(|e| e.id).select(|e| e.id))
    });
    for row in &rows {
        let (span, moment, price, length) = (row.span - Duration::DAY, (row.moment + hour).to_offset(time::macros::offset!(+7)), row.price, Duration::days(3));
        let expected: Vec<i64> = rows.iter().filter(|e| e.span > span && e.moment < moment && e.price != price && e.at - at < length && e.at + length > at).map(|e| e.id).collect();
        assert_eq!(compiled.to_list_async(&db, (span, moment, price, length)).await.unwrap(), expected);
    }
    let sorted = query!(db.every.order_by_descending(|e| e.span - hour).select(|e| e.span)).to_list_async().await.unwrap();
    assert!(sorted.is_sorted_by(|one, next| one >= next));
    query!(db.every.where_(|e| e.flag).execute_update_async(|e| (e.span.set(e.span + hour), e.at.set(e.at + hour), e.clock.set(e.clock - hour)))).await.unwrap();
    query!(db.every.where_(|e| !e.flag).execute_update_async(|e| (e.span.set(-hour), e.price.set(e.price * Decimal::TWO)))).await.unwrap();
    for (now, row) in query!(db.every.as_no_tracking().order_by(|e| e.id)).to_list_async().await.unwrap().iter().zip(&rows) {
        let expected = if row.flag { (row.span + hour, row.at + hour, row.clock - hour, row.price) } else { (-hour, row.at, row.clock, row.price * Decimal::TWO) };
        assert_eq!((now.span, now.at, now.clock, now.price), expected);
    }
}

/// Decimals are exact, where a floating-point number would not be.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "exact")]
struct Exact {
    id: i64,
    #[entity(sql_type = "decimal(38,10)")]
    price: Decimal,
}

#[derive(DbContext)]
struct Exacts<S: DataSource> {
    every: Table<Exact, S>,
}

#[tokio::test]
async fn decimals_are_exact() {
    let db = Exacts::new(open!("decimals").source().clone());
    db.ensure_created_async().await.unwrap();
    let prices: Vec<Decimal> = ["0.1", "0.2", "0.3", "1234567890123456.789", "1234567890123456.788", "-0.0000001"].map(|text| text.parse().unwrap()).into();
    for price in &prices {
        db.every.add(&Exact { id: 0, price: *price });
    }
    db.save_changes_async().await.unwrap();
    for price in &prices {
        let price = *price;
        assert_eq!(query!(db.every.where_(|e| e.price == price).count()).execute_async().await.unwrap(), 1, "{price}");
        assert_eq!(query!(db.every.where_(|e| e.price < price).count()).execute_async().await.unwrap(), prices.iter().filter(|other| **other < price).count(), "{price}");
        assert_eq!(query!(db.every.where_(|e| e.price - price == Decimal::ZERO).count()).execute_async().await.unwrap(), 1, "{price}");
    }
    assert_eq!(query!(db.every.sum(|e| e.price)).execute_async().await.unwrap(), prices.iter().sum());
    let (some, other) = (Decimal::new(1, 1), Decimal::new(5, 0));
    assert_eq!(query!(db.every.where_(|e| (if e.price == some { other } else { e.price }) == other).count()).execute_async().await.unwrap(), 1);
    assert_eq!(query!(db.every.group_by(|e| e.price > some).order_by(|g| g.key()).select(|g| (g.key(), g.count()))).to_list_async().await.unwrap(), [(false, 2), (true, 4)]);
}

/// The comments of `tag_with` come before every kind of statement, and change nothing else.
#[tokio::test]
async fn tags_come_before_the_statement() {
    let db = open!("tags");
    seed(&db).await;
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let lines = log.clone();
    db.source().log_to(move |line| lines.lock().unwrap().push(line.to_owned()));
    let tag = "a report; DROP TABLE posts\r\n-- '\" ? $1 @P1 */\n\nGO";
    let posts = db.post.tag_with(tag);
    assert_eq!(query!(posts.where_(|p| p.likes > 1)).count_async().await.unwrap(), 3);
    assert!(posts.any_async().await.unwrap());
    let blogs = query!(db.blog.tag_with(tag).include(|b| b.posts).order_by(|b| b.id)).to_list_async().await.unwrap();
    assert!(blogs.iter().any(|blog| !blog.posts.is_empty()));
    let changed = query!(posts.where_(|p| p.likes > 1).execute_update_async(|p| p.likes.set(p.likes + 1))).await.unwrap();
    assert_eq!(changed, 3);
    assert_eq!(query!(posts.where_(|p| p.likes < 0)).execute_delete_async().await.unwrap(), 0);
    let read: Vec<Post> = futures_util::TryStreamExt::try_collect(posts.as_stream()).await.unwrap();
    assert_eq!(read.len(), db.post.count_async().await.unwrap());
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|line| line.contains("-- a report; DROP TABLE posts\n")).count(), 7, "{log:#?}");
}

/// Many rows are added with few statements, and each gets its own key.
#[tokio::test]
async fn rows_are_added_together() {
    use std::sync::{Arc, Mutex};

    let db = open!("together");
    let lines = Arc::new(Mutex::new(Vec::new()));
    let to = Arc::clone(&lines);
    db.source().log_to(move |line| to.lock().unwrap().push(line.to_owned()));
    let mut authors: Vec<Author> = (0..600).map(|number| author(&format!("author {number}"))).collect();
    let added: Vec<_> = authors.iter().map(|author| db.author.add(author)).collect();
    assert_eq!(db.save_changes_async().await.unwrap(), 600);
    // 512, 64, 8, 8 and 8 rows.
    assert_eq!(lines.lock().unwrap().iter().filter(|line| line.contains("INSERT")).count(), 5);
    added.iter().zip(&mut authors).for_each(|(added, author)| assert!(added.assign_key(author)));
    db.source().discard_changes();
    assert_eq!(query!(db.author.as_no_tracking().order_by(|a| a.id)).to_list_async().await.unwrap(), authors);

    // Every type, and rows that refer to others which are new too.
    let mut rows: Vec<Every> = (0..30).map(every).collect();
    let added: Vec<_> = rows.iter().map(|row| db.every.add(row)).collect();
    let mut nodes = Vec::new();
    for number in 0..20 {
        let parent = nodes.last().filter(|_| number % 10 != 0).copied();
        nodes.push(db.node.add(&Node { id: 0, parent_id: parent, leaf_id: None }).temporary_key());
    }
    let mut own = blog("Rust", "Ann");
    own.posts = (0..20).map(|number| Post { tags: vec![tag(&format!("{number}"))], ..post(&format!("{number}"), number) }).collect();
    let graph = db.blog.add(&own);
    db.save_changes_async().await.unwrap();
    added.iter().zip(&mut rows).for_each(|(added, row)| assert!(added.assign_key(row)));
    assert_eq!(query!(db.every.as_no_tracking().order_by(|e| e.id)).to_list_async().await.unwrap(), rows);
    graph.assign_key(&mut own);
    let read = query!(db.blog.include(|b| b.posts.order_by(|p| p.id)).then_include(|p| p.tags)).as_no_tracking().first_async().await.unwrap();
    assert_eq!(read, own);
    let parents = query!(db.node.as_no_tracking().order_by(|n| n.id).select(|n| (n.id, n.parent_id))).to_list_async().await.unwrap();
    assert_eq!(parents.iter().filter(|(_, parent)| parent.is_none()).count(), 2);
    assert!(parents.iter().all(|(id, parent)| parent.is_none_or(|parent| parent == id - 1)));

    // One row that is refused keeps all of them out.
    for number in 0..20 {
        db.author.add(&author(if number == 15 { "Ann" } else { ["x", "y"][number % 2] }));
    }
    assert!(db.save_changes_async().await.is_err());
    assert_eq!(db.author.as_no_tracking().count_async().await.unwrap(), 601);
}

/// Statements that read the table which they change.
#[tokio::test]
async fn a_change_reads_its_own_table() {
    let db = open!("own_table");
    seed(&db).await;
    let likes = async || query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.likes))).to_list_async().await.unwrap();
    let sum = 17;
    assert_eq!(query!(db.post.where_(|p| Some(p.likes) < db.post.max(|o| o.likes)).execute_update_async(|p| p.likes.set(db.post.sum(|o| o.likes)))).await.unwrap(), 3);
    assert_eq!(likes().await, [("a".into(), sum), ("b".into(), sum), ("c".into(), 9), ("d".into(), sum)]);
    // Each value is one from before the update.
    query!(db.post.execute_update_async(|p| (p.likes.set(p.likes + 1), p.title.set(if p.likes == 17 { "x" } else { "y" }), p.author_id.set(None)))).await.unwrap();
    assert_eq!(likes().await, [("x".into(), 18), ("x".into(), 18), ("y".into(), 10), ("x".into(), 18)]);
    assert_eq!(query!(db.post.order_by(|p| p.id).skip(1).take(1).execute_update_async(|p| p.likes.set(0))).await.unwrap(), 1);
    let first_two = query!(db.post.order_by(|p| p.id).take(2).select(|p| p.id));
    assert_eq!(query!(db.post.where_(|p| first_two.contains(&p.id)).count()).execute_async().await.unwrap(), 2);
    assert_eq!(query!(db.post.where_(|p| first_two.contains(&p.id)).execute_delete_async()).await.unwrap(), 2);
    assert_eq!(query!(db.post.where_(|p| db.post.where_(|o| o.id < p.id).any()).execute_delete_async()).await.unwrap(), 1);
    assert_eq!(likes().await, [("y".into(), 10)]);
    assert_eq!(query!(db.post.where_(|p| db.blog.where_(|b| b.id == p.blog_id && b.owner.name == "Ann").any()).execute_delete_async()).await.unwrap(), 1);
}

/// Texts and several columns as keys, and values that the database makes.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "rates")]
struct Rate {
    #[entity(key)]
    code: String,
    #[entity(key)]
    year: i32,
    #[entity(default = "none")]
    note: String,
    #[entity(default = true)]
    is_open: bool,
    #[entity(default = 2.5)]
    factor: f64,
    #[entity(computed = "year + 1")]
    next: i64,
    #[entity(concurrency_token)]
    stamp: Uuid,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "defaults")]
struct Defaults {
    id: i64,
    #[entity(default = "it's \\ \"so\"")]
    text: String,
    #[entity(default = -7)]
    number: i32,
}

#[derive(DbContext)]
struct Keys<S: DataSource> {
    rate: Table<Rate, S>,
    defaults: Table<Defaults, S>,
}

#[tokio::test]
async fn keys_of_texts_and_made_values() {
    let Some(conn) = connect("keys").await else {
        return;
    };
    let db = Keys::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    let rate = |code: &str, year| Rate { code: code.into(), year, note: String::new(), is_open: false, factor: 0.0, next: 0, stamp: Uuid::from_u128(1) };
    let (mut one, mut two) = (rate("EUR", 2024), Rate { factor: 1.25, note: "own".into(), is_open: true, ..rate("USD", 2024) });
    let added = (db.rate.add(&one), db.rate.add(&two), db.rate.add(&rate("EUR", 2025)));
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    added.0.assign_key(&mut one);
    added.1.assign_key(&mut two);
    assert_eq!((one.note.as_str(), one.is_open, one.factor, one.next), ("none", false, 2.5, 2025));
    assert_eq!((two.note.as_str(), two.is_open, two.factor, two.next), ("own", true, 1.25, 2025));
    assert_eq!(db.rate.find_async(("EUR".to_owned(), 2024)).await.unwrap(), Some(one.clone()));
    one.stamp = Uuid::from_u128(2);
    db.rate.update(&one);
    db.save_changes_async().await.unwrap();
    // One who has read the row before.
    let old = Rate { stamp: Uuid::from_u128(1), ..one.clone() };
    db.source().queue(linqrs::query::Change::delete(&old));
    assert!(matches!(db.save_changes_async().await, Err(QueryError::RowNotFound { .. })));
    db.source().discard_changes();
    let page = query!(db.rate.where_(|r| r.year == 2024).order_by(|r| r.code).skip(1)).execute_delete_async().await.unwrap();
    assert_eq!((page, db.rate.count_async().await.unwrap()), (1, 2));
    // A row that is all defaults.
    let mut made = Defaults { id: 0, text: String::new(), number: 0 };
    let added = db.defaults.add(&made);
    db.save_changes_async().await.unwrap();
    added.assign_key(&mut made);
    assert_eq!(made, Defaults { id: 1, text: "it's \\ \"so\"".into(), number: -7 });
}

/// Operators whose SQL a server takes less freely than SQLite.
#[tokio::test]
async fn queries_that_repeat_an_expression() {
    let db = open!("repeated");
    seed(&db).await;
    let (two, text, half, wanted) = (2, "it's \\ 'so'".to_owned(), 0.5, ["b".to_owned(), "a".to_owned()]);
    assert_eq!(query!(db.post.select(|p| p.likes % two).distinct().order_by_descending(|p| p.likes % two)).to_list_async().await.unwrap(), [1, 0]);
    let groups = query!(db.post.group_by(|p| (p.title + &text, p.likes / two, p.likes as f64 * half > 1.0)).order_by(|g| g.key().0).select(|g| (g.key().0, g.key().1, g.key().2, g.max(|p| p.likes)))).to_list_async().await.unwrap();
    assert_eq!(groups.iter().map(|(title, half, is_more, likes)| (title.as_str(), *half, *is_more, *likes)).collect::<Vec<_>>(), [("ait's \\ 'so'", 2, true, 5), ("bit's \\ 'so'", 0, false, 1), ("cit's \\ 'so'", 4, true, 9), ("dit's \\ 'so'", 1, false, 2)]);
    let kinds = query!(db.post.group_by(|p| (p.title.contains("a"), p.title.starts_with("b"), wanted.contains(&p.title))).order_by_descending(|g| g.count()).select(|g| (g.key().0, g.key().1, g.key().2, g.count()))).to_list_async().await.unwrap();
    assert_eq!(kinds.iter().map(|kind| kind.3).collect::<Vec<_>>(), [2, 1, 1]);
    let tags = query!(db.post.where_(|p| p.likes > 1).select(|p| p.id)).intersect(query!(db.post.where_(|p| p.likes < 9).select(|p| p.id))).except(query!(db.post.where_(|p| p.title == "d").select(|p| p.id)));
    assert_eq!(tags.count_async().await.unwrap(), 1);
    let best = query!(db.blog.order_by(|b| b.id).select(|b| b.posts.order_by_descending(|p| p.likes).take(2).sum(|p| p.likes))).to_list_async().await.unwrap();
    assert_eq!(best, [14, 2]);
    let last = query!(db.blog.order_by(|b| b.id).select(|b| b.posts.order_by_descending(|p| p.likes).select(|p| p.title).first_or_default())).to_list_async().await.unwrap();
    assert_eq!(last, [Some("c".into()), Some("d".into())]);
}
