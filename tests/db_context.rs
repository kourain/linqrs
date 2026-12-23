//! `find` and `#[derive(DbContext)]`, like `DbSet.Find` and a `DbContext` with its `DbSet`
//! properties.

mod db_common;
mod query_common;

use db_common::{SCHEMA, Setting};
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{DbContext, Entity, SharedConnection, Sqlite, Table, Value};
use query_common::{Order, User};

/// A context on a pool: it queries and finds, but has no pending changes to save.
#[derive(DbContext)]
struct PoolDb {
    user: Table<User, SqlitePool>,
    order: Table<Order, SqlitePool>,
}

/// A context on one shared connection, as a `DbContext` scoped to a request. `conn` receives
/// the source, and `label` starts from its default.
#[derive(DbContext)]
struct AppDb {
    conn: SharedConnection<SqliteConnection>,
    user: Table<User, SharedConnection<SqliteConnection>>,
    setting: Table<Setting, SharedConnection<SqliteConnection>>,
    label: String,
}

/// A blocking context on a borrowed connection.
#[derive(DbContext)]
struct BorrowedDb<'c> {
    user: Table<User, &'c rusqlite::Connection>,
}

/// A blocking context on a shared `rusqlite` connection.
#[derive(DbContext)]
struct BlockingDb {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    pair: Table<Pair, SharedConnection<rusqlite::Connection>>,
}

/// A context whose `new` takes more than its source. One parameter has the name `source`, and
/// another the type of the source, though the tables do not run on it.
#[derive(DbContext)]
struct RequestDb<'c, T: Default> {
    #[db_context(parameter)]
    source: &'static str,
    user: Table<User, &'c rusqlite::Connection>,
    #[db_context(parameter)]
    log: &'c rusqlite::Connection,
    trace: T,
    #[db_context(parameter)]
    user_id: i64,
}

/// An entity with a key of two fields.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "pairs")]
struct Pair {
    #[entity(key)]
    left: i64,
    #[entity(key)]
    right: String,
    weight: i32,
}

const PAIRS: &str = "
    CREATE TABLE pairs (left INTEGER NOT NULL, right TEXT NOT NULL, weight INTEGER NOT NULL, PRIMARY KEY (left, right));
    INSERT INTO pairs VALUES (1, 'a', 10), (1, 'b', 20), (2, 'a', 30);
";

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    pool
}

async fn shared() -> SharedConnection<SqliteConnection> {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    conn
}

fn blocking() -> BlockingDb {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    conn.lock().execute_batch(PAIRS).unwrap();
    BlockingDb::new(conn)
}

#[test]
fn new_takes_the_fields_that_are_parameters() {
    let (connection, log) = (rusqlite::Connection::open_in_memory().unwrap(), rusqlite::Connection::open_in_memory().unwrap());
    connection.execute_batch(SCHEMA).unwrap();
    let db: RequestDb<u8> = RequestDb::new(&connection, "web", &log, 3);
    assert_eq!((db.source, db.trace, db.user_id), ("web", 0, 3));
    assert!(std::ptr::eq(*db.source(), &connection) && std::ptr::eq(db.log, &log));
    assert_eq!(query!(db.user.where_(|u| u.id == db.user_id).select(|u| u.name)).to_list().unwrap(), ["Alice"]);
}

#[test]
fn find_renders_a_lookup_by_key() {
    let sql = User::query().find(7).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "id" = ? LIMIT 1"#);
    assert_eq!(sql.params, [Value::Int(7)]);
    let sql = Pair::query().find((1, "a")).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"SELECT "left", "right", "weight" FROM "pairs" WHERE "left" = ? AND "right" = ? LIMIT 1"#);
    assert_eq!(sql.params, [Value::Int(1), Value::Text("a".into())]);
}

#[tokio::test]
async fn find_async_on_a_pool_context() {
    let db = PoolDb::new(pool().await);
    let anna = db.user.find_async(1).await.unwrap().unwrap();
    assert_eq!(anna.name, "Anna");
    assert!(db.user.find_async(99).await.unwrap().is_none());
    assert_eq!(db.order.find_async(3).await.unwrap().map(|order| order.total), Some(20.0));
    // The source the context was made from runs any query.
    let first = query!(User::query().order_by(|u| u.id).select(|u| u.name)).first().execute_on_async(db.source()).await.unwrap();
    assert_eq!(first, "Anna");
}

#[tokio::test]
async fn a_shared_context_saves_and_runs_transactions() {
    let db = AppDb::new(shared().await);
    assert!(db.label.is_empty());
    let added = db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
    // `conn` is the same connection as the tables', with the same pending changes.
    assert!(db.conn.has_changes());
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    let finn = db.user.find_async(added.key().unwrap()).await.unwrap().unwrap();
    assert_eq!(finn.name, "Finn");

    let transaction = db.begin_transaction_async().await.unwrap();
    db.user.remove(&finn);
    db.save_changes_async().await.unwrap();
    assert!(db.user.find_async(finn.id).await.unwrap().is_none());
    transaction.rollback_async().await.unwrap();
    assert!(db.user.find_async(finn.id).await.unwrap().is_some());

    // A key of text.
    assert_eq!(db.setting.find_async("theme").await.unwrap().map(|setting| setting.value).as_deref(), Some("dark"));
}

#[tokio::test]
async fn context_futures_can_be_spawned() {
    let db = AppDb::new(shared().await);
    db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
    let saved = tokio::spawn(async move { db.save_changes_async().await });
    assert_eq!(saved.await.unwrap().unwrap(), 1);
}

#[test]
fn blocking_contexts_find_save_and_run_transactions() {
    let db = blocking();
    assert_eq!(db.user.find(2).execute().unwrap().map(|user| user.name).as_deref(), Some("Bob"));
    assert_eq!(db.pair.find((1, "b")).execute().unwrap().map(|pair| pair.weight), Some(20));
    assert!(db.pair.find((2, "b")).execute().unwrap().is_none());

    let transaction = db.begin_transaction().unwrap();
    db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
    assert_eq!(db.save_changes().unwrap(), 1);
    transaction.commit().unwrap();
    assert_eq!(db.user.count().execute().unwrap(), 6);

    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    let borrowed = BorrowedDb::new(&connection);
    assert_eq!(borrowed.user.find(5).execute().unwrap().map(|user| user.name).as_deref(), Some("Eve"));
}
