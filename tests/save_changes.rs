mod db_common;
mod query_common;

use db_common::{SCHEMA, Setting};
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{Change, EntityValues, Postgres, QueryError, SharedConnection, Sqlite, Table, Value};
use query_common::{Order, OrderLine, User};

fn user(id: i64, name: &str, age: i32) -> User {
    User {
        id,
        name: name.to_owned(),
        age,
        email: None,
    }
}

// The SQL of each change

#[test]
fn changes_render_as_sql() {
    // A generated key that is 0 is left out of the insert, so the database chooses it.
    let insert = Change::insert(&user(0, "Finn", 30)).to_sql(&Sqlite);
    assert_eq!(insert.sql, r#"INSERT INTO "users" ("name", "age", "email") VALUES (?, ?, ?)"#);
    assert_eq!(insert.params, [Value::Text("Finn".into()), Value::Int(30), Value::Null]);
    let explicit = Change::insert(&user(10, "Finn", 30)).to_sql(&Sqlite);
    assert_eq!(explicit.sql, r#"INSERT INTO "users" ("id", "name", "age", "email") VALUES (?, ?, ?, ?)"#);

    let update = Change::update(&user(2, "Bob", 26)).to_sql(&Postgres);
    assert_eq!(update.sql, r#"UPDATE "users" SET "name" = $1, "age" = $2, "email" = $3 WHERE "id" = $4"#);
    assert_eq!(update.params, [Value::Text("Bob".into()), Value::Int(26), Value::Null, Value::Int(2)]);
    assert_eq!(Change::delete(&user(2, "Bob", 26)).to_sql(&Sqlite).sql, r#"DELETE FROM "users" WHERE "id" = ?"#);

    // `#[entity(key)]` marks a key that is not named `id`; a text key is not generated.
    let setting = Setting { name: "theme".into(), value: "light".into() };
    assert_eq!((Setting::KEY, Setting::GENERATED), (&[0usize][..], &[][..]));
    assert_eq!(Change::update(&setting).to_sql(&Sqlite).sql, r#"UPDATE "settings" SET "value" = ? WHERE "name" = ?"#);
    assert_eq!(Change::insert(&setting).to_sql(&Sqlite).sql, r#"INSERT INTO "settings" ("name", "value") VALUES (?, ?)"#);

    // An entity without a key can be inserted. `Change::update(&line)` would not compile.
    let line = OrderLine { order: 1, quantity: 2 };
    assert!(OrderLine::KEY.is_empty());
    assert_eq!(Change::insert(&line).to_sql(&Sqlite).sql, r#"INSERT INTO "order_line" ("order_id", "quantity") VALUES (?, ?)"#);
}

// Blocking

struct Db {
    conn: SharedConnection<rusqlite::Connection>,
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    order: Table<Order, SharedConnection<rusqlite::Connection>>,
    setting: Table<Setting, SharedConnection<rusqlite::Connection>>,
}

impl Db {
    fn open() -> Self {
        let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
        conn.lock().execute_batch(SCHEMA).unwrap();
        Db {
            user: Table::from_source(conn.clone()),
            order: Table::from_source(conn.clone()),
            setting: Table::from_source(conn.clone()),
            conn,
        }
    }

    fn names(&self) -> Vec<String> {
        query!(self.user.order_by(|u| u.id).select(|u| u.name)).to_list().unwrap()
    }
}

#[test]
fn save_changes_writes_queued_changes_in_order() {
    let db = Db::open();
    db.user.add(&user(0, "Finn", 30));
    let mut bob = query!(db.user.where_(|u| u.id == 2)).first().execute().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    db.order.remove_range(&query!(db.order.where_(|o| o.user_id == 1)).to_list().unwrap());
    db.setting.update(&Setting { name: "theme".into(), value: "light".into() });

    // Nothing is written before `save_changes`.
    assert!(db.conn.has_changes());
    assert_eq!(db.conn.pending_changes().len(), 5);
    assert_eq!(db.user.count().execute().unwrap(), 5);

    assert_eq!(db.conn.save_changes().unwrap(), 5);
    assert!(!db.conn.has_changes());
    assert_eq!(db.names(), ["Anna", "Bob", "Alice", "Chris", "Eve", "Finn"]);
    // The database chose the generated key.
    assert_eq!(query!(db.user.where_(|u| u.name == "Finn").select(|u| u.id)).first().execute().unwrap(), 6);
    assert_eq!(query!(db.user.where_(|u| u.id == 2).select(|u| u.age)).first().execute().unwrap(), 26);
    assert_eq!(query!(db.order.where_(|o| o.user_id == 1)).count().execute().unwrap(), 0);
    assert_eq!(query!(db.setting.select(|s| s.value)).first().execute().unwrap(), "light");
    assert_eq!(db.conn.save_changes().unwrap(), 0);
}

#[test]
fn a_failed_save_writes_nothing_and_keeps_the_changes() {
    let db = Db::open();
    db.user.add(&user(0, "Finn", 30));
    db.user.update(&user(99, "Nobody", 1));
    let error = db.conn.save_changes().unwrap_err();
    assert!(matches!(&error, QueryError::RowNotFound { sql } if sql.starts_with("UPDATE")), "{error}");
    assert_eq!(db.user.count().execute().unwrap(), 5);
    assert_eq!(db.conn.pending_changes().len(), 2);

    db.conn.discard_changes();
    assert!(!db.conn.has_changes());
    db.user.remove(&user(99, "Nobody", 1));
    assert!(matches!(db.conn.save_changes(), Err(QueryError::RowNotFound { .. })));

    // A database error, such as a duplicate key, also writes nothing.
    db.conn.discard_changes();
    db.user.add(&user(0, "Finn", 30));
    db.user.add(&user(1, "Duplicate", 1));
    assert!(matches!(db.conn.save_changes(), Err(QueryError::Database(_))));
    assert_eq!(db.user.count().execute().unwrap(), 5);
}

#[test]
fn transactions_cover_every_table() {
    let db = Db::open();
    let transaction = db.conn.begin_transaction().unwrap();
    db.user.add(&user(0, "Finn", 30));
    db.order.remove(&query!(db.order.where_(|o| o.id == 1)).first().execute().unwrap());
    db.conn.save_changes().unwrap();
    // Queries on the connection see the uncommitted changes.
    assert_eq!(db.user.count().execute().unwrap(), 6);
    transaction.rollback().unwrap();
    assert_eq!(db.user.count().execute().unwrap(), 5);
    assert_eq!(db.order.count().execute().unwrap(), 4);

    let transaction = db.conn.begin_transaction().unwrap();
    db.user.add(&user(0, "Finn", 30));
    db.conn.save_changes().unwrap();
    transaction.commit().unwrap();
    assert_eq!(db.user.count().execute().unwrap(), 6);

    // Dropping a transaction without `commit` rolls it back.
    {
        let _transaction = db.conn.begin_transaction().unwrap();
        db.user.add(&user(0, "Gwen", 30));
        db.conn.save_changes().unwrap();
    }
    assert_eq!(db.user.count().execute().unwrap(), 6);
}

// Async

struct AsyncDb {
    conn: SharedConnection<SqliteConnection>,
    user: Table<User, SharedConnection<SqliteConnection>>,
    order: Table<Order, SharedConnection<SqliteConnection>>,
}

impl AsyncDb {
    fn new(conn: SharedConnection<SqliteConnection>) -> Self {
        AsyncDb {
            user: Table::from_source(conn.clone()),
            order: Table::from_source(conn.clone()),
            conn,
        }
    }

    async fn open() -> Self {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
        Self::new(conn)
    }
}

#[tokio::test]
async fn save_changes_async_writes_queued_changes() {
    let db = AsyncDb::open().await;
    db.user.add(&user(0, "Finn", 30));
    let mut eve = query!(db.user.where_(|u| u.name == "Eve")).first_async().await.unwrap();
    eve.email = Some("eve@new.example".into());
    db.user.update(&eve);
    db.order.remove(&query!(db.order.where_(|o| o.id == 4)).first_async().await.unwrap());
    assert_eq!(db.user.count_async().await.unwrap(), 5);

    assert_eq!(db.conn.save_changes_async().await.unwrap(), 3);
    assert!(!db.conn.has_changes());
    assert_eq!(db.user.count_async().await.unwrap(), 6);
    assert_eq!(query!(db.user.where_(|u| u.id == 5).select(|u| u.email)).first_async().await.unwrap().as_deref(), Some("eve@new.example"));
    assert_eq!(db.order.count_async().await.unwrap(), 3);
}

#[tokio::test]
async fn a_failed_async_save_writes_nothing() {
    let db = AsyncDb::open().await;
    db.user.add(&user(0, "Finn", 30));
    db.user.remove(&user(99, "Nobody", 1));
    assert!(matches!(db.conn.save_changes_async().await, Err(QueryError::RowNotFound { .. })));
    assert_eq!(db.user.count_async().await.unwrap(), 5);
    assert_eq!(db.conn.pending_changes().len(), 2);
}

#[tokio::test]
async fn async_transactions() {
    let db = AsyncDb::open().await;
    let transaction = db.conn.begin_transaction_async().await.unwrap();
    db.user.add(&user(0, "Finn", 30));
    db.conn.save_changes_async().await.unwrap();
    assert_eq!(db.user.count_async().await.unwrap(), 6);
    transaction.rollback_async().await.unwrap();
    assert_eq!(db.user.count_async().await.unwrap(), 5);

    let transaction = db.conn.begin_transaction_async().await.unwrap();
    db.user.add(&user(0, "Finn", 30));
    db.conn.save_changes_async().await.unwrap();
    transaction.commit_async().await.unwrap();
    assert_eq!(db.user.count_async().await.unwrap(), 6);

    // A dropped transaction is rolled back on the next use of the connection.
    let transaction = db.conn.begin_transaction_async().await.unwrap();
    db.user.add(&user(0, "Gwen", 30));
    db.conn.save_changes_async().await.unwrap();
    drop(transaction);
    assert_eq!(db.user.count_async().await.unwrap(), 6);
    // A new transaction can start after it.
    let transaction = db.conn.begin_transaction_async().await.unwrap();
    transaction.commit_async().await.unwrap();
}

#[tokio::test]
async fn a_pooled_connection_goes_back_to_the_pool() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    {
        let db = AsyncDb::new(SharedConnection::acquire(&pool).await.unwrap());
        db.user.add(&user(0, "Finn", 30));
        db.conn.save_changes_async().await.unwrap();
    }
    // The only connection of the pool is free again, and it kept the change.
    let count: i64 = linqrs::query::sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&pool).await.unwrap();
    assert_eq!(count, 6);
}

#[tokio::test]
async fn concurrent_queries_share_the_connection() {
    let db = AsyncDb::open().await;
    let tasks: Vec<_> = (0..8).map(|_| tokio::spawn(query!(db.user.where_(|u| u.age >= 18)).count_async())).collect();
    for task in tasks {
        assert_eq!(task.await.unwrap().unwrap(), 4);
    }
}
