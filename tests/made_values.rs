//! Columns that the database makes: `#[entity(default = ...)]`, `default_sql` and `computed`, like
//! `HasDefaultValue`, `HasDefaultValueSql` and `HasComputedColumnSql`, and `CHECK` constraints.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use linqrs::query;
use linqrs::query::{Change, DbContext, DbEnum, Entity, QueryError, SharedConnection, Sqlite, Table, TableSchema};

type Shared = SharedConnection<rusqlite::Connection>;

#[derive(DbEnum, Debug, Clone, Copy, PartialEq, Default)]
enum Kind {
    #[default]
    New,
    Old,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "items", check("CK_quantity", "quantity < 1000"))]
struct Item {
    id: i64,
    name: String,
    #[entity(check = "price >= 0")]
    price: f64,
    quantity: i32,
    #[entity(default = 3)]
    stars: i32,
    #[entity(default = true)]
    active: bool,
    #[entity(default = Kind::Old)]
    kind: Kind,
    #[entity(default = "it's")]
    note: Option<String>,
    #[entity(default = -1, sentinel = -5)]
    rank: i64,
    #[entity(default_sql = "'2024-01-' || '31'")]
    created: String,
    #[entity(computed = "price * quantity", stored)]
    total: f64,
    #[entity(computed = "name || '!'")]
    label: Option<String>,
}

/// An entity whose key the program sets.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "words")]
struct Word {
    #[entity(key)]
    text: String,
    meaning: String,
    #[entity(default = 3)]
    stars: i32,
    #[entity(computed = "length(text)")]
    length: i64,
}

#[derive(Entity, Debug, Clone)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(default = 7)]
    level: i32,
    posts: Vec<Post>,
}

#[derive(Entity, Debug, Clone)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    #[entity(default = 3)]
    stars: i32,
    #[entity(computed = "title || stars")]
    label: String,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
}

#[derive(DbContext)]
struct Db {
    item: Table<Item, Shared>,
    word: Table<Word, Shared>,
    blog: Table<Blog, Shared>,
    post: Table<Post, Shared>,
}

fn db() -> Db {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db
}

fn item(name: &str) -> Item {
    Item { name: name.into(), price: 2.5, quantity: 4, active: true, rank: -5, ..Item::default() }
}

fn word(text: &str) -> Word {
    Word { text: text.into(), meaning: "?".into(), stars: 0, length: 0 }
}

fn text(db: &Db, sql: &str) -> String {
    db.source().lock().query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn the_table_has_the_defaults_and_checks() {
    assert_eq!(
        TableSchema::of::<Item>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "items" ("id" INTEGER NOT NULL CONSTRAINT "PK_items" PRIMARY KEY AUTOINCREMENT, "name" TEXT NOT NULL, "price" REAL NOT NULL, "quantity" INTEGER NOT NULL, "stars" INTEGER NOT NULL DEFAULT 3, "active" INTEGER NOT NULL DEFAULT 1, "kind" INTEGER NOT NULL DEFAULT 1, "note" TEXT DEFAULT 'it''s', "rank" INTEGER NOT NULL DEFAULT -1, "created" TEXT NOT NULL DEFAULT ('2024-01-' || '31'), "total" REAL NOT NULL AS (price * quantity) STORED, "label" TEXT AS (name || '!'), CONSTRAINT "CK_quantity" CHECK (quantity < 1000), CONSTRAINT "CK_items_price" CHECK (price >= 0))"#
    );
}

/// The same as Entity Framework writes.
#[test]
fn add_leaves_out_what_is_not_set() {
    let sql = Change::insert(&item("a")).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"INSERT INTO "items" ("name", "price", "quantity") VALUES (?, ?, ?) RETURNING "id", "stars", "active", "kind", "note", "rank", "created", "total", "label""#);
    let set = Item { stars: 5, active: false, kind: Kind::Old, note: Some(String::new()), rank: 0, created: "now".into(), ..item("b") };
    let sql = Change::insert(&set).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"INSERT INTO "items" ("name", "price", "quantity", "stars", "active", "kind", "note", "rank", "created") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING "id", "total", "label""#);
    let sql = Change::update(&set).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"UPDATE "items" SET "name" = ?, "price" = ?, "quantity" = ?, "stars" = ?, "active" = ?, "kind" = ?, "note" = ?, "rank" = ?, "created" = ? WHERE "id" = ? RETURNING "total", "label""#);

    let db = db();
    let (mut a, mut b) = (item("a"), set);
    let added = (db.item.add(&a), db.item.add(&b));
    assert_eq!(db.save_changes().unwrap(), 2);
    assert!(added.0.assign_key(&mut a) && added.1.assign_key(&mut b));
    let expected = Item { id: 1, stars: 3, kind: Kind::Old, note: Some("it's".into()), rank: -1, created: "2024-01-31".into(), total: 10.0, label: Some("a!".into()), ..item("a") };
    assert_eq!(a, expected);
    assert_eq!((b.id, b.stars, b.active, b.note.as_deref(), b.rank, b.created.as_str(), b.total, b.label.as_deref()), (2, 5, false, Some(""), 0, "now", 10.0, Some("b!")));
    assert_eq!(query!(db.item.as_no_tracking().order_by(|i| i.id)).to_list().unwrap(), [a, b], "the entities are as the database has them");
}

#[test]
fn an_entity_with_its_values_changes_like_any_other() {
    let db = db();
    let mut a = item("a");
    let added = db.item.add(&a);
    db.save_changes().unwrap();
    added.assign_key(&mut a);
    db.item.update(&a);
    assert_eq!(db.save_changes().unwrap(), 0, "nothing has changed");
    // Now 0 is a value like any other.
    (a.stars, a.active, a.quantity) = (0, false, 10);
    let updated = db.item.update(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    updated.assign_key(&mut a);
    assert_eq!((a.total, text(&db, "SELECT stars || ' ' || active || ' ' || total FROM items")), (25.0, "0 0 25.0".into()));
    // What the program does with a computed column does not count.
    a.total = 99.0;
    db.item.update(&a);
    assert_eq!(db.save_changes().unwrap(), 0);
    a.name = "b".into();
    let updated = db.item.update(&a);
    db.save_changes().unwrap();
    updated.assign_key(&mut a);
    assert_eq!((a.total, a.label.as_deref()), (25.0, Some("b!")));

    // A context that does not know the row writes every column but the computed ones.
    db.source().discard_changes();
    a.stars = 0;
    db.item.update(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(text(&db, "SELECT stars || ' ' || total FROM items"), "0 25.0");
}

/// Before `assign_key`, the entity still says "not set", which is no change.
#[test]
fn an_entity_without_its_values_does_not_overwrite_them() {
    let db = db();
    let mut a = word("a");
    let added = db.word.add(&a);
    // While it waits, it is what the program says.
    a.meaning = "first".into();
    db.word.update(&a);
    db.save_changes().unwrap();
    a.meaning = "second".into();
    db.word.update(&a);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT meaning || ' ' || stars FROM words"), "second 3");
    a.stars = 8;
    db.word.update(&a);
    db.save_changes().unwrap();
    // The column was set, so 0 is a change now.
    a.stars = 0;
    db.word.update(&a);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT meaning || ' ' || stars FROM words"), "second 0");
    added.assign_key(&mut a);
    assert_eq!(a.length, 1);

    // Once a query has returned the row, the context cannot tell which of the two it is given.
    let mut b = word("b");
    let added = db.word.add(&b);
    db.save_changes().unwrap();
    let mut loaded = db.word.find("b".to_owned()).execute().unwrap().unwrap();
    assert_eq!(loaded.stars, 3);
    b.meaning = "changed".into();
    db.word.update(&b);
    assert!(matches!(db.save_changes(), Err(QueryError::DefaultsNotAssigned { table: "words" })));
    assert!(db.save_changes().unwrap_err().to_string().contains("assign_key"));
    added.assign_key(&mut b);
    assert_eq!(b.stars, 3);
    db.word.update(&b);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT meaning || ' ' || stars FROM words WHERE text = 'b'"), "changed 3");
    loaded.meaning = "changed".into();
    loaded.stars = 0;
    db.word.update(&loaded);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT meaning || ' ' || stars FROM words WHERE text = 'b'"), "changed 0");

    // Without the entity that was added, there is only the one of the query.
    db.word.add(&word("c"));
    db.save_changes().unwrap();
    db.word.detach(&word("c"));
    let mut loaded = db.word.find("c".to_owned()).execute().unwrap().unwrap();
    loaded.stars = 0;
    db.word.update(&loaded);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT stars || '' FROM words WHERE text = 'c'"), "0");
}

/// An entity whose key the database generates has it from `assign_key`, with the defaults, or from a query.
#[test]
fn a_loaded_entity_can_get_the_value_for_not_set() {
    let db = db();
    let added = db.item.add(&item("a"));
    db.save_changes().unwrap();
    // The key alone is enough, too, until a query returns the row.
    let mut by_hand = Item { id: added.key().unwrap(), name: "b".into(), ..item("a") };
    db.item.update(&by_hand);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT name || stars FROM items"), "b3");
    let mut loaded = db.item.find(1).execute().unwrap().unwrap();
    loaded.stars = 0;
    db.item.update(&loaded);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT name || stars FROM items"), "b0");
    by_hand.stars = 4;
    db.item.update(&by_hand);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT name || stars FROM items"), "b4");
}

#[test]
fn entities_in_navigations_get_their_values_too() {
    let db = db();
    let post = |title: &str, stars| Post { id: 0, title: title.into(), stars, label: String::new(), blog_id: 0 };
    let mut blog = Blog { id: 0, level: 0, posts: vec![post("a", 0), post("b", 1), post("c", 0)] };
    let added = db.blog.add(&blog);
    db.save_changes().unwrap();
    let state = |db: &Db| text(db, "SELECT level || ': ' || (SELECT group_concat(label, ' ') FROM (SELECT label FROM posts ORDER BY id)) FROM blogs");
    assert_eq!(state(&db), "7: a3 b1 c3");
    added.assign_key(&mut blog);
    assert_eq!((blog.level, blog.posts.iter().map(|post| post.label.as_str()).collect::<Vec<_>>()), (7, vec!["a3", "b1", "c3"]));
    db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), 0);

    blog.level = 0;
    blog.posts[0].stars = 0;
    blog.posts[1].title = "B".into();
    blog.posts.push(post("d", 0));
    let updated = db.blog.update(&blog);
    db.save_changes().unwrap();
    assert_eq!(state(&db), "0: a0 B1 c3 d3");
    updated.assign_key(&mut blog);
    assert_eq!(blog.posts.iter().map(|post| post.label.as_str()).collect::<Vec<_>>(), ["a0", "B1", "c3", "d3"]);
    blog.posts[3].stars = 0;
    db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(state(&db), "0: a0 B1 c3 d0");

    // A copy that has got its keys by hand only.
    let mut other = Blog { id: 0, level: 0, posts: Vec::new() };
    other.id = { let added = db.blog.add(&other); db.save_changes().unwrap(); added.key().unwrap() };
    other.posts.push(post("e", 0));
    db.blog.update(&other);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT group_concat(level) FROM blogs"), "0,7");
}

#[test]
fn a_rollback_takes_the_values_back() {
    let db = db();
    let transaction = db.begin_transaction().unwrap();
    let mut a = word("a");
    let added = db.word.add(&a);
    db.save_changes().unwrap();
    added.assign_key(&mut a);
    transaction.rollback().unwrap();
    assert_eq!(a.stars, 3);
    // It is written again, with what the entity has now.
    db.word.add(&a);
    db.save_changes().unwrap();
    assert_eq!(text(&db, "SELECT text || stars || length FROM words"), "a31");
}

/// Random programs with one entity, which gets its values or not: the row always has what the program has set.
#[test]
fn a_row_has_what_the_program_has_set() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |end: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % end
    };
    for round in 0..400 {
        let db = db();
        let mut own = Word { stars: [0, 0, 5][below(3) as usize], ..word("a") };
        let added = db.word.add(&own);
        // What the row has, once saved, and whether the entity still says "not set".
        let mut stars = if own.stars == 0 { 3 } else { own.stars };
        let mut is_unset = own.stars == 0;
        let (mut is_saved, mut log) = (false, format!("add {}", own.stars));
        for step in 0..12 {
            match below(6) {
                0 => {
                    db.save_changes().unwrap();
                    log += ", save";
                }
                1 if is_saved => {
                    if is_unset {
                        own.stars = if own.stars == 0 { stars } else { own.stars };
                        let mut copy = Word { stars: 0, ..own.clone() };
                        added.assign_key(&mut copy);
                        is_unset = false;
                    } else {
                        added.assign_key(&mut Word { stars: 1, ..own.clone() });
                    }
                    log += ", assign";
                }
                _ => {
                    own.stars = below(4) as i32;
                    own.meaning = step.to_string();
                    db.word.update(&own);
                    if own.stars != 0 || !is_unset {
                        stars = if !is_saved && own.stars == 0 { 3 } else { own.stars };
                        is_unset = is_unset && own.stars == 0;
                    }
                    log += &format!(", update {}", own.stars);
                    // Before the first save, 0 leaves the column to the default again.
                    if !is_saved {
                        db.save_changes().unwrap();
                        stars = text(&db, "SELECT stars || '' FROM words").parse().unwrap();
                        log += &format!(", save with {stars}");
                    }
                }
            }
            db.save_changes().unwrap();
            is_saved = true;
            assert_eq!(text(&db, "SELECT stars || '' FROM words"), stars.to_string(), "{round}: {log}");
        }
    }
}

#[test]
fn a_check_refuses_the_change() {
    let db = db();
    let mut a = Item { price: -1.0, ..item("a") };
    let added = db.item.add(&a);
    assert!(db.save_changes().unwrap_err().to_string().contains("CHECK constraint failed: CK_items_price"));
    a.price = 1.0;
    a.id = added.temporary_key();
    let added = db.item.add(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    added.assign_key(&mut a);
    assert_eq!((a.id, a.stars, a.total), (1, 3, 4.0));
}

/// Nothing is written when the entity could not hold what the database made.
#[test]
fn a_default_of_another_type_is_an_error() {
    #[derive(Entity)]
    #[entity(table = "wrong")]
    struct Wrong {
        id: i64,
        #[entity(default_sql = "'many'")]
        count: i64,
    }
    #[derive(DbContext)]
    struct Db {
        wrong: Table<Wrong, Shared>,
    }
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.wrong.add(&Wrong { id: 0, count: 0 });
    assert!(matches!(db.save_changes(), Err(QueryError::Conversion { expected: "i64", .. })));
    assert_eq!(db.wrong.count().execute().unwrap(), 0);
}

/// A computed column has the type of its field, so it compares like that.
#[cfg(feature = "rust_decimal")]
#[test]
fn a_computed_decimal_compares_as_a_number() {
    use rust_decimal::Decimal;

    #[derive(Entity, Debug)]
    #[entity(table = "lines")]
    struct Line {
        id: i64,
        price: Decimal,
        quantity: i64,
        #[entity(computed = "price * quantity")]
        total: Decimal,
        #[entity(default = Decimal::new(25, 1))]
        tax: Decimal,
    }
    #[derive(DbContext)]
    struct Db {
        line: Table<Line, Shared>,
    }
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.line.add_range([2, 10, 1].map(|quantity| Line { id: 0, price: Decimal::new(95, 1), quantity, total: Decimal::ZERO, tax: Decimal::ZERO }).iter());
    db.save_changes().unwrap();
    let limit = Decimal::new(1900, 2);
    assert_eq!(query!(db.line.where_(|l| l.total >= limit).order_by_descending(|l| l.total).select(|l| (l.quantity, l.total, l.tax))).to_list().unwrap(), [(10, Decimal::from(95), Decimal::new(25, 1)), (2, Decimal::from(19), Decimal::new(25, 1))]);
}

#[cfg(feature = "db-sqlite-async")]
#[tokio::test]
async fn values_come_back_asynchronously() {
    use linqrs::query::sqlx::SqliteConnection;

    #[derive(DbContext)]
    struct Db {
        word: Table<Word, SharedConnection<SqliteConnection>>,
    }
    let db = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    let mut a = word("abc");
    let added = db.word.add(&a);
    db.save_changes_async().await.unwrap();
    added.assign_key(&mut a);
    assert_eq!((a.stars, a.length), (3, 3));
    a.stars = 0;
    db.word.update(&a);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    assert_eq!(db.word.find_async("abc".to_owned()).await.unwrap().unwrap(), a);
}
