//! Concurrency, cancellation and failure cases of running queries on SQLite, sync and async.

mod db_common;
mod query_common;

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use db_common::{File, SCHEMA};
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{Entity, QueryError, SharedConnection, Table};
use query_common::{Order, User};

fn user(name: &str, age: i32) -> User {
    User {
        id: 0,
        name: name.to_owned(),
        age,
        email: None,
    }
}

/// A SQLite file in the temp directory, deleted on drop, so that a second connection can
/// check what was committed.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let file = format!("linqrs_{name}_{}_{}.db", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let file = TempFile(std::env::temp_dir().join(file));
        file.remove();
        file
    }

    /// Creates the file with the shared schema.
    fn seeded(name: &str) -> Self {
        let file = Self::new(name);
        rusqlite::Connection::open(&file.0).unwrap().execute_batch(SCHEMA).unwrap();
        file
    }

    fn url(&self) -> String {
        format!("sqlite:{}", self.0.display().to_string().replace('\\', "/"))
    }

    /// The names of the users another connection sees, so only committed rows.
    fn committed_names(&self) -> Vec<String> {
        let other = rusqlite::Connection::open(&self.0).unwrap();
        query!(User::query().order_by(|u| u.id).select(|u| u.name)).to_list_on(&other).unwrap()
    }

    fn remove(&self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Polls `future` once and drops it, as a timeout or a closed request does. The first poll
/// sends the first statement to the database, so the operation is usually cut short after
/// it; when the database answers fast enough for the whole operation to end in that poll,
/// what it returned is dropped instead. The tests hold in both cases.
fn cancel_after_first_poll<F: Future>(future: F) {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
        drop(output);
    }
}

const SEEDED: [&str; 5] = ["Anna", "Bob", "Alice", "Chris", "Eve"];

fn seeded_and(names: &[&str]) -> Vec<String> {
    SEEDED.iter().chain(names).map(|name| (*name).to_owned()).collect()
}

/// A child whose parent key is checked only at commit.
#[derive(Entity, Debug)]
#[entity(table = "child")]
struct Child {
    id: i64,
    parent_id: i64,
}

const DEFERRED_FOREIGN_KEY: &str = "
    CREATE TABLE parent (id INTEGER PRIMARY KEY);
    CREATE TABLE child (
        id INTEGER PRIMARY KEY,
        parent_id INTEGER NOT NULL REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED
    );
";

// Concurrency

#[tokio::test]
async fn concurrent_saves_write_each_change_once() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    users.add(&user("Finn", 30));
    let (first, second) = tokio::join!(conn.save_changes_async(), conn.save_changes_async());
    assert_eq!(first.unwrap() + second.unwrap(), 1);
    assert_eq!(users.count_async().await.unwrap(), 6);
}

#[test]
fn concurrent_blocking_saves_write_each_change_once() {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    for round in 0..20 {
        users.add(&user(&format!("Finn {round}"), 30));
        let threads: Vec<_> = (0..4).map(|_| std::thread::spawn({
            let conn = conn.clone();
            move || conn.save_changes().unwrap()
        })).collect();
        let written: usize = threads.into_iter().map(|thread| thread.join().unwrap()).sum();
        assert_eq!(written, 1, "round {round}");
    }
    assert_eq!(users.count().execute().unwrap(), 25);
}

// Cancellation

#[tokio::test]
async fn a_cancelled_save_leaves_no_savepoint_open() {
    let file = TempFile::seeded("cancelled_save");
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    users.add(&user("Finn", 30));
    cancel_after_first_poll(conn.save_changes_async());
    users.add(&user("Gwen", 40));
    conn.save_changes_async().await.unwrap();
    assert_eq!(file.committed_names(), seeded_and(&["Finn", "Gwen"]));
}

#[tokio::test]
async fn a_cancelled_begin_leaves_no_transaction_open() {
    let file = TempFile::seeded("cancelled_begin");
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    cancel_after_first_poll(conn.begin_transaction_async());
    users.add(&user("Finn", 30));
    conn.save_changes_async().await.unwrap();
    assert_eq!(file.committed_names(), seeded_and(&["Finn"]));
}

#[tokio::test]
async fn a_cancelled_batch_leaves_no_savepoint_open() {
    let file = TempFile::seeded("cancelled_batch");
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    cancel_after_first_poll(conn.batch_async((users.count(), users.count())));
    users.add(&user("Finn", 30));
    conn.save_changes_async().await.unwrap();
    assert_eq!(file.committed_names(), seeded_and(&["Finn"]));
}

#[tokio::test]
async fn a_pooled_connection_left_in_a_transaction_is_not_reused() {
    let file = TempFile::seeded("pooled_transaction");
    let pool = SqlitePoolOptions::new().max_connections(1).connect(&file.url()).await.unwrap();
    {
        let conn = SharedConnection::acquire(&pool).await.unwrap();
        cancel_after_first_poll(conn.begin_transaction_async());
    }
    pool.execute("INSERT INTO users (name, age) VALUES ('Finn', 30)").await.unwrap();
    assert_eq!(file.committed_names(), seeded_and(&["Finn"]));
}

// Failures at commit

#[test]
fn a_failed_commit_ends_the_transaction() {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(DEFERRED_FOREIGN_KEY).unwrap();
    let transaction = conn.begin_transaction().unwrap();
    conn.lock().execute("INSERT INTO child (parent_id) VALUES (99)", []).unwrap();
    assert!(transaction.commit().is_err());
    assert!(conn.lock().is_autocommit(), "the transaction is still open");
}

#[test]
fn a_failed_release_ends_the_savepoint_and_keeps_the_changes() {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(DEFERRED_FOREIGN_KEY).unwrap();
    let children: Table<Child, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    children.add(&Child { id: 0, parent_id: 99 });
    assert!(matches!(conn.save_changes(), Err(QueryError::Database(_))));
    assert!(conn.lock().is_autocommit(), "the savepoint of save_changes is still open");
    assert_eq!(conn.pending_changes().len(), 1);
}

#[tokio::test]
async fn a_failed_async_commit_ends_the_transaction() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(DEFERRED_FOREIGN_KEY).await.unwrap();
    let transaction = conn.begin_transaction_async().await.unwrap();
    conn.lock().await.unwrap().execute("INSERT INTO child (parent_id) VALUES (99)").await.unwrap();
    assert!(transaction.commit_async().await.is_err());
    // A new transaction can start only when the failed one ended.
    conn.begin_transaction_async().await.unwrap().rollback_async().await.unwrap();
}

#[tokio::test]
async fn a_failed_async_release_ends_the_savepoint_and_keeps_the_changes() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(DEFERRED_FOREIGN_KEY).await.unwrap();
    let children: Table<Child, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    children.add(&Child { id: 0, parent_id: 99 });
    assert!(matches!(conn.save_changes_async().await, Err(QueryError::Database(_))));
    assert_eq!(conn.pending_changes().len(), 1);
    conn.begin_transaction_async().await.unwrap().rollback_async().await.unwrap();
}

// SQLite behaviour shared by both drivers

#[tokio::test]
async fn connect_creates_a_missing_database_like_open() {
    let file = TempFile::new("created");
    SharedConnection::connect(&file.url()).await.unwrap();
    assert!(file.0.exists());
}

#[test]
fn booleans_read_any_nonzero_integer_as_true() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute("UPDATE files SET public = 2 WHERE id = 1", []).unwrap();
    let public = query!(File::query().order_by(|f| f.id).select(|f| f.public)).to_list_on(&connection).unwrap();
    assert_eq!(public, [true, false]);
}

#[test]
fn math_functions_run_on_the_bundled_sqlite() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    let rows = query!(Order::query().where_(|o| o.id == 1).select(|o| (o.total.floor(), o.total.ceil(), o.total.powi(2), (o.total * 4.0).sqrt())))
        .first()
        .execute_on(&connection)
        .unwrap();
    assert_eq!(rows, (10.0, 11.0, 110.25, 42f64.sqrt()));
}

#[tokio::test]
async fn math_functions_run_on_the_bundled_sqlite_async() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let floors = query!(Order::query().order_by(|o| o.id).select(|o| o.total.floor())).to_list_on_async(&pool).await.unwrap();
    assert_eq!(floors, [10.0, 4.0, 20.0, 7.0]);
}

// Async futures of bound queries

#[tokio::test]
async fn every_bound_async_future_can_be_spawned() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let users: Table<User, linqrs::query::sqlx::SqlitePool> = Table::from_source(pool);
    let list = tokio::spawn(query!(users.where_(|u| u.age >= 18)).to_list_async());
    let count = tokio::spawn(users.count().execute_async());
    drop(users);
    assert_eq!(list.await.unwrap().unwrap().len(), 4);
    assert_eq!(count.await.unwrap().unwrap(), 5);
}

// Setters chosen at run time

#[test]
fn setters_that_set_nothing_return_an_error() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    let new_name: Option<&str> = None;
    let result = query!(User::query().where_(|u| u.id == 1).execute_update_on(&connection, |u, s| {
        if let Some(name) = new_name {
            s.set(u.name, name);
        }
    }));
    assert!(matches!(result, Err(QueryError::NothingToUpdate)));
}

#[tokio::test]
async fn async_setters_that_set_nothing_return_an_error() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let users: Table<User, linqrs::query::sqlx::SqlitePool> = Table::from_source(pool.clone());
    let result = query!(users.execute_update_async(|u, s| {
        if false {
            s.set(u.age, 1);
        }
    }))
    .await;
    assert!(matches!(result, Err(QueryError::NothingToUpdate)));
    let result = query!(User::query().execute_update_on_async(&pool, |_u, _s| {})).await;
    assert!(matches!(result, Err(QueryError::NothingToUpdate)));
}

enum Change {
    Rename(&'static str),
    Birthday,
}

#[test]
fn setter_blocks_need_no_semicolons() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    // A trailing `set`, an `if` without semicolons, a `match` arm and a tail that returns the
    // setter all read as statements, as they do in C#.
    let apply = |id: i64, change: Change| {
        query!(User::query().where_(|u| u.id == id).execute_update_on(&connection, |u, s| {
            if true {
                s.set(u.email, None)
            }
            match change {
                Change::Rename(name) => s.set(u.name, name),
                Change::Birthday => s.set(u.age, u.age + 1),
            }
            s
        }))
        .unwrap()
    };
    assert_eq!(apply(1, Change::Birthday), 1);
    assert_eq!(apply(3, Change::Rename("Alicia")), 1);
    assert_eq!(query!(User::query().where_(|u| u.id == 3).select(|u| u.name)).first().execute_on(&connection).unwrap(), "Alicia");
    let changed = query!(User::query().where_(|u| u.id == 2).execute_update_on(&connection, |u, s| { s.set(u.age, 30) })).unwrap();
    assert_eq!(changed, 1);
    let rows = query!(User::query().where_(|u| u.id <= 2).order_by(|u| u.id).select(|u| (u.age, u.email))).to_list_on(&connection).unwrap();
    assert_eq!(rows, [(18, None), (30, None)]);
}
