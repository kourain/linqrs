//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations, like
//! `Database.Migrate()`.

mod db_common;
mod query_common;

use db_common::{File, TempFile, at_every_wait, cancel_after};
use linqrs::query;
use linqrs::query::sqlx::{Executor as _, SqlitePool};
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

#[test]
fn migrations_in_a_transaction_are_part_of_it() {
    let db = empty();
    let transaction = db.source().begin_transaction().unwrap();
    assert_eq!(db.migrate(MIGRATIONS).unwrap().len(), 2);
    transaction.rollback().unwrap();
    assert!(db.applied_migrations().unwrap().is_empty());
    let transaction = db.source().begin_transaction().unwrap();
    assert!(db.migrate(BROKEN).is_err(), "only the migration that failed is undone");
    transaction.commit().unwrap();
    assert_eq!(db.applied_migrations().unwrap(), ["20240301_create_users"]);
}

#[tokio::test]
async fn async_migrations_in_a_transaction_are_part_of_it() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    let transaction = conn.begin_transaction_async().await.unwrap();
    assert_eq!(conn.migrate_async(MIGRATIONS).await.unwrap().len(), 2);
    transaction.rollback_async().await.unwrap();
    assert!(conn.applied_migrations_async().await.unwrap().is_empty());
    let transaction = conn.begin_transaction_async().await.unwrap();
    assert!(conn.migrate_async(BROKEN).await.is_err(), "only the migration that failed is undone");
    transaction.commit_async().await.unwrap();
    assert_eq!(conn.applied_migrations_async().await.unwrap(), ["20240301_create_users"]);
}

/// The history as databases hold it.
const HISTORY: &str =
    r#"CREATE TABLE "__linqrs_migrations" ("id" TEXT NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "applied_at" TEXT NOT NULL)"#;

#[tokio::test]
async fn the_history_keeps_its_name_and_columns() {
    let db = empty();
    db.migrate(MIGRATIONS).unwrap();
    let created: String = db.source().lock().query_row("SELECT sql FROM sqlite_master WHERE name = '__linqrs_migrations'", [], |row| row.get(0)).unwrap();
    assert_eq!(created, HISTORY);

    // Both drivers go on from the history another version left.
    let file = TempFile::new("history");
    let applied = "INSERT INTO __linqrs_migrations VALUES ('20240301_create_users', '2024-03-01 08:00:00')";
    file.open().execute_batch(&format!("{}; {HISTORY}; {applied}", MIGRATIONS[0].sql())).unwrap();
    assert_eq!(SharedConnection::new(file.open()).migrate(MIGRATIONS).unwrap(), ["20240302_add_email"]);
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    assert_eq!(conn.migrate_async(MORE).await.unwrap(), ["20240303_create_orders"]);
}

#[test]
fn a_migration_cannot_rename_or_drop_the_history() {
    for script in ["ALTER TABLE __linqrs_migrations RENAME TO history", "DROP TABLE __linqrs_migrations"] {
        let db = empty();
        db.migrate(MIGRATIONS).unwrap();
        assert!(db.migrate(&[Migration::new("20240303_history", script)]).is_err(), "{script}");
        assert_eq!(db.applied_migrations().unwrap(), ["20240301_create_users", "20240302_add_email"], "{script}");
    }
}

#[test]
#[should_panic(expected = "reserved for the history")]
fn no_entity_can_take_the_name_of_the_history() {
    // `#[derive(Entity)]` calls it in a constant, where the panic is a compile error.
    linqrs::query::macro_support::check_table_name("__LINQRS_Migrations");
}

/// A migration that fails when it runs twice.
const ONCE: &[Migration] = &[Migration::new("1_create", "CREATE TABLE once (id INTEGER PRIMARY KEY); INSERT INTO once VALUES (1);")];

#[test]
fn several_processes_can_migrate_at_once() {
    for journal in ["WAL", "DELETE"] {
        for round in 0..5 {
            let file = TempFile::new("migrate");
            file.open().execute_batch(&format!("PRAGMA journal_mode = {journal}")).unwrap();
            let start = std::sync::Barrier::new(3);
            let ran: usize = std::thread::scope(|scope| {
                let processes: Vec<_> = (0..3)
                    .map(|_| {
                        scope.spawn(|| {
                            let conn = SharedConnection::new(file.open());
                            start.wait();
                            conn.migrate(ONCE).unwrap().len()
                        })
                    })
                    .collect();
                processes.into_iter().map(|process| process.join().unwrap()).sum()
            });
            assert_eq!(ran, 1, "{journal}, round {round}");
        }
    }
}

#[tokio::test]
async fn several_processes_can_migrate_at_once_async() {
    for round in 0..5 {
        let file = TempFile::new("migrate_async");
        file.open().execute_batch("PRAGMA journal_mode = WAL").unwrap();
        let (first, second) = (SharedConnection::connect(&file.url()).await.unwrap(), SharedConnection::connect(&file.url()).await.unwrap());
        let (first, second) = tokio::join!(first.migrate_async(ONCE), second.migrate_async(ONCE));
        assert_eq!(first.unwrap().len() + second.unwrap().len(), 1, "round {round}");
    }
}

#[tokio::test]
async fn listing_the_migrations_writes_nothing() {
    let file = TempFile::new("list");
    file.open().execute_batch("CREATE TABLE t (id)").unwrap();
    let read_only = rusqlite::Connection::open_with_flags(&file.0, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(SharedConnection::new(read_only).applied_migrations().unwrap().is_empty());
    let conn = SharedConnection::connect(&format!("{}?mode=ro", file.url())).await.unwrap();
    assert!(conn.applied_migrations_async().await.unwrap().is_empty());
    assert_eq!(table_names(&file.open()), ["t"]);
}

// Rebuilding a table, which SQLite needs to change one beyond `ALTER TABLE`

const TEAMS: Migration = Migration::new(
    "1_teams",
    "CREATE TABLE team (id INTEGER PRIMARY KEY, name TEXT);
     CREATE TABLE member (id INTEGER PRIMARY KEY, team_id INTEGER NOT NULL REFERENCES team (id) ON DELETE CASCADE);
     INSERT INTO team VALUES (1, 'Red'), (2, 'Blue');
     INSERT INTO member VALUES (1, 1), (2, 1), (3, 2);",
);

/// The steps Entity Framework generates for a changed column.
const REBUILD: &str = "CREATE TABLE new_team (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '');
     INSERT INTO new_team SELECT id, name FROM team;
     DROP TABLE team;
     ALTER TABLE new_team RENAME TO team;";

const REBUILT: &[Migration] = &[
    TEAMS,
    Migration::new(
        "2_rebuild",
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE new_team (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '');
         INSERT INTO new_team SELECT id, name FROM team;
         DROP TABLE team;
         ALTER TABLE new_team RENAME TO team;
         PRAGMA foreign_keys = ON;",
    ),
];

/// The new table misses a team that a member refers to.
const LOST_TEAM: &[Migration] = &[
    TEAMS,
    Migration::new(
        "2_rebuild",
        "PRAGMA foreign_keys = OFF;
         CREATE TABLE new_team (id INTEGER PRIMARY KEY, name TEXT);
         INSERT INTO new_team SELECT id, name FROM team WHERE id = 1;
         DROP TABLE team;
         ALTER TABLE new_team RENAME TO team;",
    ),
];

fn number(connection: &rusqlite::Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn rebuilding_a_table_keeps_the_rows_that_refer_to_it() {
    let db = empty();
    assert_eq!(db.migrate(REBUILT).unwrap(), ["1_teams", "2_rebuild"]);
    let connection = db.source().lock();
    assert_eq!(number(&connection, "SELECT COUNT(*) FROM member"), 3);
    assert_eq!(number(&connection, "PRAGMA foreign_keys"), 1);
    assert!(connection.execute("INSERT INTO member (team_id) VALUES (99)", []).is_err(), "enforced again");
}

#[test]
fn foreign_keys_are_off_only_for_a_script_that_says_so() {
    let members = |start: &str| {
        let db = empty();
        let script = format!("{start}\n{REBUILD}");
        db.migrate(&[TEAMS, Migration::new("2_rebuild", script.leak())]).unwrap();
        number(&db.source().lock(), "SELECT COUNT(*) FROM member")
    };
    for off in [
        "PRAGMA foreign_keys = OFF;",
        "pragma foreign_keys=0;",
        "PRAGMA main.foreign_keys(false);",
        r#"/* one; two */ PRAGMA "foreign_keys" = 'no';"#,
        "CREATE TABLE note (text TEXT); -- first\n PRAGMA foreign_keys = off;",
    ] {
        assert_eq!(members(off), 3, "{off}");
    }
    for on in [
        "",
        "PRAGMA foreign_keys;",
        "PRAGMA foreign_keys = ON;",
        "-- PRAGMA foreign_keys = OFF;",
        "/* PRAGMA foreign_keys = OFF; */",
        "CREATE TABLE note (text TEXT); INSERT INTO note VALUES ('it''s; PRAGMA foreign_keys = OFF;');",
    ] {
        assert_eq!(members(on), 0, "dropping the old table deletes the members: {on}");
    }
}

#[test]
fn a_rebuild_that_loses_a_referenced_row_is_rolled_back() {
    let db = empty();
    let error = db.migrate(LOST_TEAM).unwrap_err();
    assert_eq!(
        error.to_string(),
        "migration `2_rebuild` failed: database error: foreign key check failed: 1 row(s) refer to a missing row, the first in `member` to `team`"
    );
    let connection = db.source().lock();
    assert_eq!(number(&connection, "SELECT COUNT(*) FROM team"), 2);
    assert_eq!(number(&connection, "SELECT COUNT(*) FROM member"), 3);
    assert_eq!(number(&connection, "PRAGMA foreign_keys"), 1);
}

#[test]
fn a_rebuild_ignores_references_that_were_broken_before() {
    let db = empty();
    db.migrate(&[TEAMS]).unwrap();
    db.source()
        .lock()
        .execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO member VALUES (4, 99); PRAGMA foreign_keys = ON;")
        .unwrap();
    assert_eq!(db.migrate(REBUILT).unwrap(), ["2_rebuild"]);
    assert_eq!(number(&db.source().lock(), "SELECT COUNT(*) FROM member"), 4);
}

#[test]
fn a_rebuild_in_a_transaction_is_refused() {
    let db = empty();
    db.migrate(&[TEAMS]).unwrap();
    let transaction = db.source().begin_transaction().unwrap();
    let error = db.migrate(REBUILT).unwrap_err();
    assert!(error.to_string().contains("outside"), "{error}");
    transaction.commit().unwrap();
    assert_eq!(number(&db.source().lock(), "SELECT COUNT(*) FROM member"), 3);
    // Without enforcement there is nothing to turn off.
    db.source().lock().execute_batch("PRAGMA foreign_keys = OFF").unwrap();
    let transaction = db.source().begin_transaction().unwrap();
    assert_eq!(db.migrate(REBUILT).unwrap(), ["2_rebuild"]);
    transaction.commit().unwrap();
    assert_eq!(number(&db.source().lock(), "PRAGMA foreign_keys"), 0, "as it was");
}

#[tokio::test]
async fn an_async_rebuild_keeps_the_rows_that_refer_to_the_table() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    assert!(conn.migrate_async(LOST_TEAM).await.unwrap_err().to_string().contains("foreign key check failed"));
    assert_eq!(conn.migrate_async(REBUILT).await.unwrap(), ["2_rebuild"]);
    let members: i64 = linqrs::query::sqlx::query_scalar("SELECT COUNT(*) FROM member").fetch_one(&mut *conn.lock().await.unwrap()).await.unwrap();
    assert_eq!(members, 3);
    assert!(conn.lock().await.unwrap().execute("INSERT INTO member (team_id) VALUES (99)").await.is_err(), "enforced again");
}

#[tokio::test]
async fn a_cancelled_migration_leaves_nothing_behind() {
    at_every_wait(async |polls| {
        let file = TempFile::new("cancelled_migration");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let ended = cancel_after(polls, conn.migrate_async(REBUILT)).await;
        assert!(conn.lock().await.unwrap().execute("INSERT INTO member (team_id) VALUES (99)").await.is_err(), "no table, or enforced: {polls} polls");
        let applied = conn.applied_migrations_async().await.unwrap().len();
        // What was cancelled runs again, and what was applied does not.
        assert_eq!(conn.migrate_async(REBUILT).await.unwrap().len(), 2 - applied, "after {polls} polls");
        assert_eq!(number(&file.open(), "SELECT COUNT(*) FROM member"), 3, "after {polls} polls");
        ended
    })
    .await;
}

// Names that exist already

/// A table that a migration created under a name in another case.
#[derive(Entity, Debug)]
#[entity(table = "Things")]
struct Thing {
    id: i64,
}

#[derive(DbContext)]
struct Things {
    thing: Table<Thing, SharedConnection<rusqlite::Connection>>,
}

#[test]
fn table_names_have_no_case() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch("CREATE TABLE things (id INTEGER PRIMARY KEY)").unwrap();
    let db = Things::new(SharedConnection::new(connection));
    assert!(!db.ensure_created().unwrap(), "the table exists already");
    db.thing.add(&Thing { id: 7 });
    db.save_changes().unwrap();
    assert_eq!(db.thing.first().execute().unwrap().id, 7);
    assert!(db.ensure_deleted().unwrap());
    assert!(table_names(&db.source().lock()).is_empty());
}

#[test]
fn a_view_stands_for_the_table_of_its_name() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch("CREATE TABLE raw (id INTEGER PRIMARY KEY); INSERT INTO raw VALUES (1); CREATE VIEW Things AS SELECT id FROM raw;").unwrap();
    let db = Things::new(SharedConnection::new(connection));
    assert!(!db.ensure_created().unwrap());
    assert_eq!(db.thing.count().execute().unwrap(), 1);
    assert!(!db.ensure_deleted().unwrap(), "the context did not create the view");
    assert_eq!(db.thing.count().execute().unwrap(), 1);
}
