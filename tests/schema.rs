//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations, like
//! `Database.Migrate()`.

mod db_common;
mod query_common;

use db_common::File;
use linqrs::query;
use linqrs::query::sqlx::SqlitePool;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::{DbContext, Entity, Migration, QueryError, SharedConnection, Table, TableSchema};
use query_common::{Order, OrderLine, User};

/// A key of two fields, a column typed by hand, and a row version.
#[derive(Entity, Debug)]
#[entity(table = "pairs")]
struct Pair {
    #[entity(key)]
    left: i64,
    #[entity(key)]
    right: String,
    #[entity(sql_type = "NUMERIC")]
    weight: f64,
    #[entity(row_version)]
    version: i64,
}

#[derive(DbContext)]
struct Db {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    order: Table<Order, SharedConnection<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct PoolDb {
    user: Table<User, SqlitePool>,
    file: Table<File, SqlitePool>,
}

fn empty() -> Db {
    Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()))
}

fn table_names(connection: &rusqlite::Connection) -> Vec<String> {
    let mut statement = connection.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite%' ORDER BY name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

// The SQL of a table

#[test]
fn tables_are_created_as_entity_framework_creates_them() {
    assert_eq!(
        TableSchema::of::<User>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "users" ("id" INTEGER NOT NULL CONSTRAINT "PK_users" PRIMARY KEY AUTOINCREMENT, "name" TEXT NOT NULL, "age" INTEGER NOT NULL, "email" TEXT)"#
    );
    assert_eq!(
        TableSchema::of::<File>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "files" ("id" INTEGER NOT NULL CONSTRAINT "PK_files" PRIMARY KEY AUTOINCREMENT, "data" BLOB NOT NULL, "public" INTEGER NOT NULL, "size" REAL)"#
    );
    assert_eq!(
        TableSchema::of::<Pair>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "pairs" ("left" INTEGER NOT NULL, "right" TEXT NOT NULL, "weight" NUMERIC NOT NULL, "version" INTEGER NOT NULL, CONSTRAINT "PK_pairs" PRIMARY KEY ("left", "right"))"#
    );
    // An entity without a key gets no primary key.
    assert_eq!(TableSchema::of::<OrderLine>().create_sql(), r#"CREATE TABLE IF NOT EXISTS "order_line" ("order_id" INTEGER NOT NULL, "quantity" INTEGER NOT NULL)"#);
    assert_eq!(Db::tables().iter().map(TableSchema::name).collect::<Vec<_>>(), ["users", "orders"]);
}

// Creating and deleting

#[test]
fn ensure_created_makes_the_tables_once_and_ensure_deleted_drops_them() {
    let db = empty();
    assert!(db.ensure_created().unwrap());
    assert!(!db.ensure_created().unwrap(), "the tables exist already");
    assert_eq!(table_names(&db.source().lock()), ["orders", "users"]);

    // The generated keys count up, and are not reused after a delete, as with AUTOINCREMENT.
    let first = db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
    db.save_changes().unwrap();
    db.user.remove(&User { id: first.key().unwrap(), name: String::new(), age: 0, email: None });
    db.save_changes().unwrap();
    let second = db.user.add(&User { id: 0, name: "Gwen".into(), age: 40, email: None });
    db.save_changes().unwrap();
    assert_eq!((first.key(), second.key()), (Some(1), Some(2)));

    assert!(db.ensure_deleted().unwrap());
    assert!(!db.ensure_deleted().unwrap());
    assert!(table_names(&db.source().lock()).is_empty());
}

#[tokio::test]
async fn ensure_created_async_on_a_pool() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    let db = PoolDb::new(pool);
    assert!(db.ensure_created_async().await.unwrap());
    assert!(!db.ensure_created_async().await.unwrap());
    assert_eq!(db.user.count_async().await.unwrap(), 0);
    assert_eq!(db.file.count_async().await.unwrap(), 0);
    assert!(db.ensure_deleted_async().await.unwrap());
}

// Migrations

const MIGRATIONS: &[Migration] = &[
    Migration::new("20240301_create_users", "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER NOT NULL)"),
    Migration::new("20240302_add_email", "ALTER TABLE users ADD COLUMN email TEXT; CREATE INDEX ix_users_name ON users (name);"),
];

const MORE: &[Migration] = &[
    MIGRATIONS[0],
    MIGRATIONS[1],
    Migration::new("20240303_create_orders", "CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, total REAL NOT NULL)"),
];

const BROKEN: &[Migration] = &[
    MIGRATIONS[0],
    Migration::new("20240302_half_done", "CREATE TABLE half (id INTEGER); CREATE TABLE users (id INTEGER)"),
    Migration::new("20240303_never_run", "CREATE TABLE never (id INTEGER)"),
];

#[test]
fn migrations_run_once_each_in_order() {
    let db = empty();
    assert_eq!(db.migrate(MIGRATIONS).unwrap(), ["20240301_create_users", "20240302_add_email"]);
    assert!(db.migrate(MIGRATIONS).unwrap().is_empty(), "already applied");
    assert_eq!(db.migrate(MORE).unwrap(), ["20240303_create_orders"]);
    assert_eq!(db.applied_migrations().unwrap(), ["20240301_create_users", "20240302_add_email", "20240303_create_orders"]);
    // The migrated tables fit the entities.
    db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: Some("finn@example.com".into()) });
    db.save_changes().unwrap();
    assert_eq!(query!(db.user.select(|u| u.email)).first().execute().unwrap().as_deref(), Some("finn@example.com"));
    db.order.add(&Order { id: 0, user_id: 1, total: 9.5 });
    assert_eq!(db.save_changes().unwrap(), 1);
}

#[test]
fn a_failed_migration_is_rolled_back_and_stops_the_rest() {
    let db = empty();
    let error = db.migrate(BROKEN).unwrap_err();
    match &error {
        QueryError::Migration { id, source } => {
            assert_eq!(id, "20240302_half_done");
            assert!(source.to_string().contains("already exists"), "{source}");
        }
        other => panic!("unexpected error: {other}"),
    }
    assert!(error.to_string().starts_with("migration `20240302_half_done` failed"));
    // The first migration stays; the failed one left no table and no record.
    assert_eq!(db.applied_migrations().unwrap(), ["20240301_create_users"]);
    assert_eq!(table_names(&db.source().lock()), ["__linqrs_migrations", "users"]);
}

#[tokio::test]
async fn migrations_run_asynchronously() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    assert_eq!(conn.migrate_async(MIGRATIONS).await.unwrap().len(), 2);
    assert_eq!(conn.migrate_async(MORE).await.unwrap(), ["20240303_create_orders"]);
    assert_eq!(conn.applied_migrations_async().await.unwrap().len(), 3);
    assert!(matches!(conn.migrate_async(BROKEN).await, Err(QueryError::Migration { .. })));
}
