//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations, like
//! `Database.Migrate()`.

mod db_common;
mod query_common;

use std::rc::Rc;
use std::time::Duration;

use db_common::{File, TempFile, at_every_wait, cancel_after};
use linqrs::query;
use linqrs::query::sqlx::{Executor as _, Row as _, SqliteConnection, SqlitePool};
use linqrs::query::sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use linqrs::query::{DbContext, Entity, FromValue, Migration, QueryError, SharedConnection, SqlValue, Table, TableSchema, Value};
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

/// A macro may write an entity and its context with types that it was given.
#[test]
fn a_type_from_a_macro_is_like_one_that_was_written() {
    macro_rules! context {
        ($number:ty, $table:ty) => {
            #[derive(Entity, Debug)]
            #[entity(table = "items")]
            struct Item {
                id: $number,
                #[entity(row_version)]
                version: $number,
            }

            #[derive(DbContext)]
            struct Items {
                item: $table,
            }
        };
    }
    context!(i64, Table<Item, SharedConnection<rusqlite::Connection>>);

    let db = Items::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    let mut item = Item { id: 0, version: 1 };
    let added = db.item.add(&item);
    db.save_changes().unwrap();
    assert!(added.assign_key(&mut item));
    assert_eq!((item.id, item.version), (1, 1));
}

/// The type of a column comes from the type of its field, whatever name the field gives it.
#[test]
fn columns_take_their_type_from_the_rust_type() {
    /// A type of one's own that says how SQLite stores it, and one that leaves it open.
    struct Code(String);
    struct Anything(Value);

    impl SqlValue<Code> for Code {
        fn to_value(&self) -> Value {
            self.0.to_value()
        }
    }

    impl FromValue for Code {
        const SQL_TYPE: &'static str = "TEXT COLLATE NOCASE";

        fn from_value(value: Value) -> Result<Self, Value> {
            String::from_value(value).map(Code)
        }
    }

    impl SqlValue<Anything> for Anything {
        fn to_value(&self) -> Value {
            self.0.clone()
        }
    }

    impl FromValue for Anything {
        fn from_value(value: Value) -> Result<Self, Value> {
            Ok(Anything(value))
        }
    }

    type Weight = f32;
    type Note = Option<Vec<u8>>;

    #[derive(Entity)]
    #[entity(table = "parts")]
    struct Part {
        id: i64,
        code: Code,
        former: Option<Code>,
        weight: Weight,
        note: Note,
        extra: Anything,
        #[entity(sql_type = "ANY")]
        more: Option<Anything>,
    }

    assert_eq!(
        TableSchema::of::<Part>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "parts" ("id" INTEGER NOT NULL CONSTRAINT "PK_parts" PRIMARY KEY AUTOINCREMENT, "code" TEXT COLLATE NOCASE NOT NULL, "former" TEXT COLLATE NOCASE, "weight" REAL NOT NULL, "note" BLOB, "extra" NOT NULL, "more" ANY)"#
    );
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

    // The keys count from one again, as in a new database.
    assert!(db.ensure_created().unwrap());
    let third = db.user.add(&User { id: 0, name: "Hugo".into(), age: 50, email: None });
    db.save_changes().unwrap();
    assert_eq!(third.key(), Some(1));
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

// Deleting everything

/// Rows that refer to each other in the ways that stop a `DROP TABLE`, and what a database holds
/// beside the tables of a context.
const TANGLED: &str = r#"
    CREATE TABLE lines (id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL REFERENCES orders (id) ON DELETE CASCADE);
    CREATE TABLE users (id INTEGER PRIMARY KEY, boss INTEGER REFERENCES users (id), last_order INTEGER REFERENCES orders (id));
    CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE RESTRICT);
    INSERT INTO users VALUES (1, NULL, NULL), (2, 1, NULL);
    INSERT INTO orders VALUES (1, 1);
    UPDATE users SET boss = 2, last_order = 1 WHERE id = 1;
    INSERT INTO lines VALUES (1, 1);
    CREATE INDEX ix_lines ON lines (order_id);
    CREATE VIEW totals AS SELECT count(*) AS total FROM orders;
    CREATE VIRTUAL TABLE notes USING fts5(text);
    INSERT INTO notes VALUES ('hello');
    CREATE VIRTUAL TABLE boxes USING rtree(id, x0, x1);
    INSERT INTO boxes VALUES (1, 0, 1);
    CREATE TABLE "odd ""name""" (id INTEGER PRIMARY KEY AUTOINCREMENT);
    INSERT INTO "odd ""name""" VALUES (NULL);
"#;

/// Rows that cannot be deleted before those that refer to them, and a view without its table.
const STUBBORN: &str = "
    CREATE TABLE child (parent_id INTEGER NOT NULL REFERENCES parent (id) ON DELETE SET NULL);
    CREATE TABLE log (parent_id INTEGER REFERENCES parent (id) ON DELETE CASCADE);
    CREATE TRIGGER keep_log BEFORE DELETE ON log BEGIN SELECT RAISE(ABORT, 'the log stays'); END;
    CREATE TABLE parent (id INTEGER PRIMARY KEY);
    INSERT INTO parent VALUES (1);
    INSERT INTO child VALUES (1);
    INSERT INTO log VALUES (1);
    CREATE VIEW broken AS SELECT * FROM missing;
";

fn tangled() -> TempFile {
    let file = TempFile::new("tangled");
    file.open().execute_batch(&format!("BEGIN; {TANGLED} COMMIT;")).unwrap();
    file
}

/// Everything in the database but what SQLite adds itself.
fn objects(connection: &rusqlite::Connection) -> Vec<String> {
    let mut statement = connection.prepare("SELECT name FROM sqlite_master WHERE name NOT LIKE 'sqlite%' ORDER BY name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn enforces_foreign_keys(connection: &rusqlite::Connection) -> bool {
    connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap()
}

#[derive(DbContext)]
struct RcDb {
    user: Table<User, Rc<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct AsyncDb {
    user: Table<User, SharedConnection<SqliteConnection>>,
}

/// A context in a transaction of `rusqlite`.
struct InTransaction<'a>(&'a rusqlite::Transaction<'a>);

impl<'a> DbContext for InTransaction<'a> {
    type Source = &'a rusqlite::Transaction<'a>;

    fn source(&self) -> &Self::Source {
        &self.0
    }
}

#[tokio::test]
async fn ensure_deleted_empties_the_database_of_every_source() {
    let files: [TempFile; 4] = std::array::from_fn(|_| tangled());
    for file in &files {
        file.open().execute_batch(&format!("BEGIN; {STUBBORN} COMMIT;")).unwrap();
    }

    let db = Db::new(SharedConnection::new(files[0].open()));
    assert!(db.ensure_deleted().unwrap());
    assert!(!db.ensure_deleted().unwrap(), "nothing is left");
    assert!(enforces_foreign_keys(&db.source().lock()));

    let db = RcDb::new(Rc::new(files[1].open()));
    assert!(db.ensure_deleted().unwrap());
    assert!(!db.ensure_deleted().unwrap());
    assert!(enforces_foreign_keys(db.source()));

    let db = AsyncDb::new(SharedConnection::connect(&files[2].url()).await.unwrap());
    assert!(db.ensure_deleted_async().await.unwrap());
    assert!(!db.ensure_deleted_async().await.unwrap());
    assert!(db.source().lock().await.unwrap().fetch_one("PRAGMA foreign_keys").await.unwrap().get::<bool, _>(0));

    let pool = SqlitePoolOptions::new().max_connections(1).connect(&files[3].url()).await.unwrap();
    let db = PoolDb::new(pool.clone());
    assert!(db.ensure_deleted_async().await.unwrap());
    assert!(!db.ensure_deleted_async().await.unwrap());
    assert!(pool.fetch_one("PRAGMA foreign_keys").await.unwrap().get::<bool, _>(0));

    for file in &files {
        assert!(objects(&file.open()).is_empty());
    }
    pool.close().await;
}

#[tokio::test]
async fn ensure_deleted_in_a_transaction_is_part_of_it() {
    let file = tangled();
    let before = objects(&file.open());
    let rows = |file: &TempFile| -> i64 { file.open().query_row("SELECT (SELECT count(*) FROM users) + (SELECT count(*) FROM lines)", [], |row| row.get(0)).unwrap() };
    assert_eq!(rows(&file), 3);

    let mut connection = file.open();
    let transaction = connection.transaction().unwrap();
    assert!(InTransaction(&transaction).ensure_deleted().unwrap());
    assert!(objects(&transaction).is_empty());
    transaction.rollback().unwrap();
    assert_eq!((objects(&file.open()), rows(&file)), (before.clone(), 3));

    let db = AsyncDb::new(SharedConnection::connect(&file.url()).await.unwrap());
    let transaction = db.begin_transaction_async().await.unwrap();
    assert!(db.ensure_deleted_async().await.unwrap());
    assert!(!db.ensure_deleted_async().await.unwrap());
    transaction.rollback_async().await.unwrap();
    assert_eq!((objects(&file.open()), rows(&file)), (before, 3));

    // What the transaction creates next is checked at once, not when it commits.
    let db = Db::new(SharedConnection::new(file.open()));
    let transaction = db.begin_transaction().unwrap();
    assert!(db.ensure_deleted().unwrap());
    db.source().lock().execute_batch("CREATE TABLE a (id INTEGER PRIMARY KEY); CREATE TABLE b (a_id INTEGER REFERENCES a (id))").unwrap();
    assert!(db.source().lock().execute_batch("INSERT INTO b VALUES (1)").is_err());
    transaction.commit().unwrap();
    assert_eq!(objects(&file.open()), ["a", "b"]);
}

#[tokio::test]
async fn migrate_starts_over_after_ensure_deleted() {
    let db = empty();
    db.migrate(MORE).unwrap();
    db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
    db.save_changes().unwrap();
    assert!(db.ensure_deleted().unwrap());
    assert!(db.applied_migrations().unwrap().is_empty());
    assert_eq!(db.migrate(MORE).unwrap(), ["20240301_create_users", "20240302_add_email", "20240303_create_orders"]);
    assert_eq!(db.user.count().execute().unwrap(), 0);

    let db = AsyncDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.migrate_async(MIGRATIONS).await.unwrap();
    assert!(db.ensure_deleted_async().await.unwrap());
    assert!(db.applied_migrations_async().await.unwrap().is_empty());
    assert_eq!(db.migrate_async(MIGRATIONS).await.unwrap().len(), 2);
    assert_eq!(db.user.count_async().await.unwrap(), 0);
}

#[tokio::test]
async fn a_cancelled_ensure_deleted_drops_everything_or_nothing() {
    at_every_wait(async |polls| {
        let file = tangled();
        let before = objects(&file.open());
        let db = AsyncDb::new(SharedConnection::connect(&file.url()).await.unwrap());
        let ended = cancel_after(polls, db.ensure_deleted_async()).await;
        // The next use of the connection ends what was cancelled.
        assert!(db.source().lock().await.unwrap().fetch_one("PRAGMA foreign_keys").await.unwrap().get::<bool, _>(0), "after {polls} polls");
        let left = objects(&file.open());
        assert!(left.is_empty() || (left == before && !ended), "after {polls} polls: {left:?}");
        assert_eq!(db.ensure_deleted_async().await.unwrap(), !left.is_empty(), "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test]
async fn a_pooled_connection_left_in_ensure_deleted_is_not_reused() {
    at_every_wait(async |polls| {
        let file = tangled();
        let before = objects(&file.open());
        let pool = SqlitePoolOptions::new().max_connections(1).connect(&file.url()).await.unwrap();
        let ended = cancel_after(polls, PoolDb::new(pool.clone()).ensure_deleted_async()).await;
        pool.execute("CREATE TABLE next (id INTEGER)").await.unwrap();
        assert!(pool.fetch_one("PRAGMA foreign_keys").await.unwrap().get::<bool, _>(0), "after {polls} polls");
        let mut left = objects(&file.open());
        left.retain(|name| name != "next");
        assert!(left.is_empty() || (left == before && !ended), "after {polls} polls: {left:?}");
        pool.close().await;
        ended
    })
    .await;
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
    r#"CREATE TABLE "__linqrs_migrations" ("id" TEXT NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "applied_at" TEXT NOT NULL, "checksum" TEXT)"#;

#[tokio::test]
async fn the_history_keeps_its_name_and_columns() {
    let db = empty();
    db.migrate(MIGRATIONS).unwrap();
    let created: String = db.source().lock().query_row("SELECT sql FROM sqlite_master WHERE name = '__linqrs_migrations'", [], |row| row.get(0)).unwrap();
    assert_eq!(created, HISTORY);

    // Both drivers go on from the history another version left, which had no checksums.
    const OLD_HISTORY: &str = r#"CREATE TABLE "__linqrs_migrations" ("id" TEXT NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "applied_at" TEXT NOT NULL)"#;
    let file = TempFile::new("history");
    let applied = "INSERT INTO __linqrs_migrations VALUES ('20240301_create_users', '2024-03-01 08:00:00')";
    file.open().execute_batch(&format!("{}; {OLD_HISTORY}; {applied}", MIGRATIONS[0].sql())).unwrap();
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
    for before in ["", "CREATE TABLE other (id INTEGER)", "PRAGMA journal_mode = WAL"] {
        for round in 0..5 {
            let file = TempFile::new("migrate");
            file.open().execute_batch(before).unwrap();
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
            assert_eq!(ran, 1, "{before}, round {round}");
        }
    }
}

#[tokio::test]
async fn several_processes_can_migrate_at_once_async() {
    for before in ["", "CREATE TABLE other (id INTEGER)", "PRAGMA journal_mode = WAL"] {
        for round in 0..5 {
            let file = TempFile::new("migrate_async");
            file.open().execute_batch(before).unwrap();
            let (first, second) = (SharedConnection::connect(&file.url()).await.unwrap(), SharedConnection::connect(&file.url()).await.unwrap());
            let (first, second) = tokio::join!(first.migrate_async(ONCE), second.migrate_async(ONCE));
            assert_eq!(first.unwrap().len() + second.unwrap().len(), 1, "{before}, round {round}");
        }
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

// Write-ahead logging, which Entity Framework turns on in a database it creates

/// The journal of the database, as a new connection finds it.
fn journal(file: &TempFile) -> String {
    file.open().query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap()
}

async fn create_pool(file: &TempFile) -> SqlitePool {
    SqlitePool::connect(&format!("{}?mode=rwc", file.url())).await.unwrap()
}

#[tokio::test]
async fn a_new_database_gets_write_ahead_logging() {
    let files: [TempFile; 6] = std::array::from_fn(|_| TempFile::new("new"));
    assert!(Db::new(SharedConnection::new(files[0].open())).ensure_created().unwrap());
    assert!(RcDb::new(Rc::new(files[1].open())).ensure_created().unwrap());
    assert!(AsyncDb::new(SharedConnection::connect(&files[2].url()).await.unwrap()).ensure_created_async().await.unwrap());
    let pool = create_pool(&files[3]).await;
    assert!(PoolDb::new(pool.clone()).ensure_created_async().await.unwrap());
    pool.close().await;
    SharedConnection::new(files[4].open()).migrate(ONCE).unwrap();
    SharedConnection::connect(&files[5].url()).await.unwrap().migrate_async(ONCE).await.unwrap();
    assert_eq!(files.each_ref().map(journal), ["wal"; 6]);
}

#[tokio::test]
async fn an_emptied_database_gets_write_ahead_logging_when_it_is_created_again() {
    // Entity Framework deletes the file and creates another one.
    let files = [tangled(), tangled()];
    let db = Db::new(SharedConnection::new(files[0].open()));
    assert!(db.ensure_deleted().unwrap());
    assert_eq!(journal(&files[0]), "delete");
    assert!(db.ensure_created().unwrap());
    let db = AsyncDb::new(SharedConnection::connect(&files[1].url()).await.unwrap());
    assert!(db.ensure_deleted_async().await.unwrap());
    assert_eq!(db.migrate_async(ONCE).await.unwrap(), ["1_create"]);
    assert_eq!(files.each_ref().map(journal), ["wal"; 2]);
}

#[tokio::test]
async fn a_database_with_tables_keeps_its_journal() {
    let files: [TempFile; 2] = std::array::from_fn(|_| TempFile::new("keeps"));
    for file in &files {
        file.open().execute_batch("CREATE TABLE users (id INTEGER PRIMARY KEY)").unwrap();
    }
    let db = Db::new(SharedConnection::new(files[0].open()));
    assert!(db.ensure_created().unwrap(), "the orders were missing");
    assert_eq!(db.migrate(ONCE).unwrap(), ["1_create"]);
    let pool = SqlitePool::connect(&files[1].url()).await.unwrap();
    assert!(PoolDb::new(pool.clone()).ensure_created_async().await.unwrap(), "the files were missing");
    assert_eq!(SharedConnection::acquire(&pool).await.unwrap().migrate_async(ONCE).await.unwrap(), ["1_create"]);
    pool.close().await;
    assert_eq!(files.each_ref().map(journal), ["delete"; 2]);
}

#[test]
fn only_the_database_of_the_connection_gets_write_ahead_logging() {
    let (file, attached) = (TempFile::new("main"), TempFile::new("attached"));
    let db = Db::new(SharedConnection::new(file.open()));
    db.source().lock().execute("ATTACH ? AS other", [attached.0.to_str().unwrap()]).unwrap();
    db.source().lock().execute_batch("CREATE TABLE other.notes (id INTEGER PRIMARY KEY)").unwrap();
    assert!(db.ensure_created().unwrap());
    assert_eq!((journal(&file), journal(&attached)), ("wal".to_owned(), "delete".to_owned()));

    // A temporary database cannot have it.
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open("").unwrap()));
    assert!(db.ensure_created().unwrap());
    assert_eq!(db.migrate(ONCE).unwrap(), ["1_create"]);
}

#[tokio::test]
async fn a_journal_that_was_chosen_stays() {
    // For the connection, before the database is created. The file holds write-ahead logging only.
    let files: [TempFile; 3] = std::array::from_fn(|_| TempFile::new("chosen"));
    let connection = files[0].open();
    connection.execute_batch("PRAGMA journal_mode = TRUNCATE").unwrap();
    let db = Db::new(SharedConnection::new(connection));
    assert!(db.ensure_created().unwrap());
    assert_eq!(db.source().lock().query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)).unwrap(), "truncate");

    let options = SqliteConnectOptions::new().filename(&files[1].0).create_if_missing(true).journal_mode(SqliteJournalMode::Truncate);
    let pool = SqlitePoolOptions::new().max_connections(2).connect_with(options).await.unwrap();
    assert!(PoolDb::new(pool.clone()).ensure_created_async().await.unwrap());
    // Each connection chooses it again, which fails while another one uses write-ahead logging.
    let both = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
    drop(both);
    pool.close().await;

    // In the file, after the database was created.
    let db = Db::new(SharedConnection::new(files[2].open()));
    assert!(db.ensure_created().unwrap());
    db.source().lock().execute_batch("PRAGMA journal_mode = DELETE").unwrap();
    assert_eq!(db.migrate(ONCE).unwrap(), ["1_create"]);
    assert_eq!(files.each_ref().map(journal), ["delete"; 3]);
}

#[tokio::test]
async fn a_database_created_in_a_transaction_keeps_its_journal() {
    // SQLite changes the journal only outside a transaction. In one that has not written yet, it
    // refuses to.
    let files: [TempFile; 4] = std::array::from_fn(|_| TempFile::new("transaction"));
    let db = Db::new(SharedConnection::new(files[0].open()));
    let transaction = db.begin_transaction().unwrap();
    assert!(db.ensure_created().unwrap());
    transaction.commit().unwrap();
    let conn = SharedConnection::new(files[1].open());
    let transaction = conn.begin_deferred_transaction().unwrap();
    conn.migrate(ONCE).unwrap();
    transaction.commit().unwrap();

    let db = AsyncDb::new(SharedConnection::connect(&files[2].url()).await.unwrap());
    let transaction = db.begin_transaction_async().await.unwrap();
    assert!(db.ensure_created_async().await.unwrap());
    transaction.commit_async().await.unwrap();
    let conn = SharedConnection::connect(&files[3].url()).await.unwrap();
    let transaction = conn.begin_deferred_transaction_async().await.unwrap();
    conn.migrate_async(ONCE).await.unwrap();
    transaction.commit_async().await.unwrap();

    assert_eq!(files.each_ref().map(|file| table_names(&file.open()).len()), [2, 2, 1, 2]);
    assert_eq!(files.each_ref().map(journal), ["delete"; 4]);
}

#[test]
fn several_processes_can_create_a_database_at_once() {
    for round in 0..5 {
        let file = TempFile::new("create");
        let start = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let db = Db::new(SharedConnection::new(file.open()));
                    start.wait();
                    db.ensure_created().unwrap();
                    db.user.add(&User { id: 0, name: "Finn".into(), age: 30, email: None });
                    db.save_changes().unwrap();
                });
            }
        });
        assert_eq!((number(&file.open(), "SELECT count(*) FROM users"), journal(&file)), (3, "wal".to_owned()), "round {round}");
    }
}

#[tokio::test]
async fn several_processes_can_create_a_database_at_once_async() {
    async fn start(file: &TempFile) {
        let pool = create_pool(file).await;
        PoolDb::new(pool.clone()).ensure_created_async().await.unwrap();
        pool.close().await;
    }
    for round in 0..5 {
        let file = TempFile::new("create_async");
        tokio::join!(start(&file), start(&file), start(&file));
        assert_eq!(table_names(&file.open()), ["files", "users"], "round {round}");
        assert_eq!(journal(&file), "wal", "round {round}");
    }
}

/// What another connection does while the database is created, which locks it.
const LOCKS: [&str; 2] = ["BEGIN IMMEDIATE", "BEGIN; SELECT * FROM sqlite_schema"];

#[test]
fn creating_a_database_waits_for_other_connections() {
    for lock in LOCKS {
        let file = TempFile::new("waits");
        let db = Db::new(SharedConnection::new(file.open()));
        let other = file.open();
        other.execute_batch(lock).unwrap();
        // No longer than the connection waits for a lock.
        db.source().lock().busy_timeout(Duration::from_millis(20)).unwrap();
        assert!(db.ensure_created().unwrap_err().to_string().contains("database is locked"), "{lock}");
        assert!(matches!(db.migrate(ONCE), Err(QueryError::Migration { .. })), "{lock}");
        db.source().lock().busy_timeout(Duration::from_secs(5)).unwrap();
        std::thread::scope(|scope| {
            let creating = scope.spawn(|| db.ensure_created().unwrap());
            std::thread::sleep(Duration::from_millis(100));
            assert!(!creating.is_finished(), "{lock}");
            other.execute_batch("ROLLBACK").unwrap();
            assert!(creating.join().unwrap(), "{lock}");
        });
        assert_eq!(journal(&file), "wal", "{lock}");
    }
}

#[tokio::test]
async fn creating_a_database_waits_for_other_connections_async() {
    for lock in LOCKS {
        let file = TempFile::new("waits_async");
        let db = AsyncDb::new(SharedConnection::connect(&file.url()).await.unwrap());
        let other = file.open();
        other.execute_batch(lock).unwrap();
        db.source().lock().await.unwrap().execute("PRAGMA busy_timeout = 20").await.unwrap();
        assert!(db.ensure_created_async().await.unwrap_err().to_string().contains("database is locked"), "{lock}");
        assert!(matches!(db.migrate_async(ONCE).await, Err(QueryError::Migration { .. })), "{lock}");
        db.source().lock().await.unwrap().execute("PRAGMA busy_timeout = 5000").await.unwrap();
        let unlock = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            other.execute_batch("ROLLBACK").unwrap();
        };
        let (created, ()) = tokio::join!(db.ensure_created_async(), unlock);
        assert!(created.unwrap(), "{lock}");
        assert_eq!(journal(&file), "wal", "{lock}");
    }
}

#[tokio::test]
async fn creating_a_database_leaves_no_transaction_open_when_it_is_cancelled_while_it_waits() {
    for lock in LOCKS {
        let file = TempFile::new("cancelled_create");
        let pool = SqlitePoolOptions::new().max_connections(1).connect(&format!("{}?mode=rwc", file.url())).await.unwrap();
        let db = PoolDb::new(pool.clone());
        let other = file.open();
        other.execute_batch(lock).unwrap();
        tokio::time::timeout(Duration::from_millis(100), db.ensure_created_async()).await.unwrap_err();
        // The connection gets the lock now, after nobody waits for it any more.
        other.execute_batch("ROLLBACK").unwrap();
        assert!(db.ensure_created_async().await.unwrap(), "{lock}");
        assert_eq!((table_names(&file.open()).len(), journal(&file)), (2, "wal".to_owned()), "{lock}");
        pool.close().await;

        let file = TempFile::new("cancelled_first");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let other = file.open();
        other.execute_batch(lock).unwrap();
        tokio::time::timeout(Duration::from_millis(100), conn.migrate_async(ONCE)).await.unwrap_err();
        other.execute_batch("ROLLBACK").unwrap();
        assert_eq!(conn.migrate_async(ONCE).await.unwrap(), ["1_create"], "{lock}");
        assert_eq!((table_names(&file.open()).len(), journal(&file)), (2, "wal".to_owned()), "{lock}");
    }
}

// Seeding

#[derive(DbContext)]
#[db_context(use_seeding(seed), exclude_from_migrations("audit"))]
struct Seeded {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
}

fn seed(db: &Seeded) -> Result<(), QueryError> {
    if !query!(db.user.where_(|u| u.name == "admin").any()).execute()? {
        db.user.add(&User { id: 0, name: "admin".into(), age: 1, email: None });
        db.save_changes()?;
    }
    Ok(())
}

mod async_seeding {
    use super::*;

    #[derive(DbContext)]
    #[db_context(use_async_seeding(self::seed))]
    pub struct Seeded {
        pub user: Table<User, SharedConnection<SqliteConnection>>,
    }

    async fn seed(db: &Seeded) -> Result<(), QueryError> {
        if db.user.count_async().await? == 0 {
            db.user.add(&User { id: 0, name: "admin".into(), age: 1, email: None });
            db.save_changes_async().await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_new_database_is_seeded_once() {
    let create = Migration::new("1", "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER NOT NULL, email TEXT)");
    for by_migration in [false, true] {
        let db = Seeded::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
        let other = async_seeding::Seeded::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
        for _ in 0..2 {
            if by_migration {
                db.migrate(&[create]).unwrap();
                other.migrate_async(&[create]).await.unwrap();
            } else {
                db.ensure_created().unwrap();
                other.ensure_created_async().await.unwrap();
            }
            assert_eq!(db.user.count().execute().unwrap(), 1);
            assert_eq!(other.user.count_async().await.unwrap(), 1);
        }
    }
    // What the function returns is the error of the whole.
    let db = Seeded::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    assert!(db.migrate(&[Migration::new("1", "CREATE TABLE users (id INTEGER PRIMARY KEY)")]).is_err());
    assert_eq!(db.applied_migrations().unwrap(), ["1"]);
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
    assert!(db.ensure_deleted().unwrap());
    assert!(objects(&db.source().lock()).is_empty());
}
