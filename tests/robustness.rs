//! Concurrency, cancellation and failure cases of running queries on SQLite, sync and async.

mod db_common;
mod query_common;

use std::time::Duration;

use db_common::{File, SCHEMA, TempFile, at_every_wait, cancel_after, cancel_commit};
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

/// The names of the users in `file` that another connection sees, so only committed rows.
fn committed_names(file: &TempFile) -> Vec<String> {
    query!(User::query().order_by(|u| u.id).select(|u| u.name)).to_list_on(&file.open()).unwrap()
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
    at_every_wait(async |polls| {
        let file = TempFile::seeded("cancelled_save");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        users.add(&user("Finn", 30));
        users.add(&user("Gwen", 40));
        let ended = cancel_after(polls, conn.save_changes_async()).await;
        users.add(&user("Hugo", 50));
        conn.save_changes_async().await.unwrap();
        assert_eq!(committed_names(&file), seeded_and(&["Finn", "Gwen", "Hugo"]), "after {polls} polls");
        assert!(!conn.has_changes());
        ended
    })
    .await;
}

#[tokio::test]
async fn a_save_cancelled_while_its_commit_fails_keeps_its_changes() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(DEFERRED_FOREIGN_KEY).await.unwrap();
        let children: Table<Child, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        children.add(&Child { id: 0, parent_id: 99 });
        let ended = cancel_after(polls, conn.save_changes_async()).await;
        assert_eq!(children.count_async().await.unwrap(), 0, "after {polls} polls");
        assert_eq!(conn.pending_changes().len(), 1, "after {polls} polls");
        conn.lock().await.unwrap().execute("INSERT INTO parent (id) VALUES (99)").await.unwrap();
        assert_eq!(conn.save_changes_async().await.unwrap(), 1, "after {polls} polls");
        assert_eq!(children.count_async().await.unwrap(), 1, "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test]
async fn a_save_cancelled_in_a_transaction_that_rolls_back_stays_queued() {
    for dropped in [true, false] {
        at_every_wait(async |polls| {
            let file = TempFile::seeded("cancelled_save_in_transaction");
            let conn = SharedConnection::connect(&file.url()).await.unwrap();
            let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
            let transaction = conn.begin_transaction_async().await.unwrap();
            users.add(&user("Finn", 30));
            let ended = cancel_after(polls, conn.save_changes_async()).await;
            if dropped {
                drop(transaction);
            } else {
                transaction.rollback_async().await.unwrap();
            }
            conn.save_changes_async().await.unwrap();
            // A save that ended was rolled back with the transaction, as in Entity Framework.
            let added: &[&str] = if ended { &[] } else { &["Finn"] };
            assert_eq!(committed_names(&file), seeded_and(added), "after {polls} polls, dropped: {dropped}");
            ended
        })
        .await;
    }
}

#[tokio::test]
async fn a_cancelled_begin_leaves_no_transaction_open() {
    at_every_wait(async |polls| {
        let file = TempFile::seeded("cancelled_begin");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        // One that ends in time is dropped without a commit.
        let ended = cancel_after(polls, conn.begin_transaction_async()).await;
        users.add(&user("Finn", 30));
        conn.save_changes_async().await.unwrap();
        assert_eq!(committed_names(&file), seeded_and(&["Finn"]), "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_commit_keeps_everything_or_nothing() {
    at_every_wait(async |polls| {
        let file = TempFile::seeded("cancelled_commit");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let transaction = conn.begin_transaction_async().await.unwrap();
        for name in ["Finn", "Gwen"] {
            users.add(&user(name, 30));
            conn.save_changes_async().await.unwrap();
        }
        let ended = cancel_after(polls, transaction.commit_async()).await;
        users.add(&user("Hugo", 50));
        conn.save_changes_async().await.unwrap();
        let names = committed_names(&file);
        assert!(
            names == seeded_and(&["Finn", "Gwen", "Hugo"]) || (!ended && names == seeded_and(&["Hugo"])),
            "after {polls} polls: {names:?}"
        );
        ended
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_batch_leaves_no_savepoint_open() {
    at_every_wait(async |polls| {
        let file = TempFile::seeded("cancelled_batch");
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let ended = cancel_after(polls, conn.batch_async((users.count(), users.count()))).await;
        users.add(&user("Finn", 30));
        conn.save_changes_async().await.unwrap();
        assert_eq!(committed_names(&file), seeded_and(&["Finn"]), "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test]
async fn a_pooled_connection_left_in_a_save_is_not_reused() {
    at_every_wait(async |polls| {
        let file = TempFile::seeded("pooled_save");
        let pool = SqlitePoolOptions::new().max_connections(1).connect(&file.url()).await.unwrap();
        pool.execute(DEFERRED_FOREIGN_KEY).await.unwrap();
        let conn = SharedConnection::acquire(&pool).await.unwrap();
        let children: Table<Child, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        children.add(&Child { id: 0, parent_id: 99 });
        let ended = cancel_after(polls, conn.save_changes_async()).await;
        drop((children, conn));
        pool.execute("INSERT INTO users (name, age) VALUES ('Finn', 30)").await.unwrap();
        assert_eq!(committed_names(&file), seeded_and(&["Finn"]), "after {polls} polls");
        pool.close().await;
        ended
    })
    .await;
}

#[tokio::test]
async fn a_pooled_connection_left_in_a_commit_is_not_reused() {
    let file = TempFile::seeded("pooled_commit");
    let pool = SqlitePoolOptions::new().max_connections(1).connect(&file.url()).await.unwrap();
    let conn = SharedConnection::acquire(&pool).await.unwrap();
    conn.lock().await.unwrap().execute("PRAGMA busy_timeout = 300").await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    users.add(&user("Gwen", 40));
    let reader = cancel_commit(&file, conn.save_changes_async()).await;
    // The commit gives up, which leaves the savepoint open.
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop((reader, users, conn));
    pool.execute("INSERT INTO users (name, age) VALUES ('Finn', 30)").await.unwrap();
    assert_eq!(committed_names(&file).last().unwrap(), "Finn");
    pool.close().await;
}

#[tokio::test]
async fn a_pooled_connection_left_in_a_transaction_is_not_reused() {
    at_every_wait(async |polls| {
        let file = TempFile::seeded("pooled_transaction");
        let pool = SqlitePoolOptions::new().max_connections(1).connect(&file.url()).await.unwrap();
        let conn = SharedConnection::acquire(&pool).await.unwrap();
        let ended = cancel_after(polls, conn.begin_transaction_async()).await;
        drop(conn);
        pool.execute("INSERT INTO users (name, age) VALUES ('Finn', 30)").await.unwrap();
        assert_eq!(committed_names(&file), seeded_and(&["Finn"]), "after {polls} polls");
        pool.close().await;
        ended
    })
    .await;
}

// Transactions of several connections

/// Adds a year to the age of Bob, who is 25: reads it, waits, and writes it.
fn celebrate(file: &TempFile) -> Result<(), QueryError> {
    let conn = SharedConnection::new(file.open());
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let transaction = conn.begin_transaction()?;
    let mut bob = users.find(2).execute()?.unwrap();
    std::thread::sleep(Duration::from_millis(50));
    bob.age += 1;
    users.update(&bob);
    conn.save_changes()?;
    transaction.commit()
}

#[test]
fn transactions_that_read_and_write_wait_for_each_other() {
    for journal in ["WAL", "DELETE"] {
        let file = TempFile::seeded("waiting");
        file.open().execute_batch(&format!("PRAGMA journal_mode = {journal}")).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| celebrate(&file).unwrap());
            }
        });
        assert_eq!(query!(User::query().where_(|u| u.id == 2).select(|u| u.age)).to_list_on(&file.open()).unwrap(), [28], "{journal}");
    }
}

#[tokio::test]
async fn async_transactions_that_read_and_write_wait_for_each_other() {
    async fn celebrate(file: &TempFile) -> Result<(), QueryError> {
        let conn = SharedConnection::connect(&file.url()).await?;
        let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let transaction = conn.begin_transaction_async().await?;
        let mut bob = users.find(2).execute_async().await?.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        bob.age += 1;
        users.update(&bob);
        conn.save_changes_async().await?;
        transaction.commit_async().await
    }
    let file = TempFile::seeded("waiting_async");
    file.open().execute_batch("PRAGMA journal_mode = WAL").unwrap();
    let (first, second) = tokio::join!(celebrate(&file), celebrate(&file));
    first.unwrap();
    second.unwrap();
    assert_eq!(query!(User::query().where_(|u| u.id == 2).select(|u| u.age)).to_list_on(&file.open()).unwrap(), [27]);
}

#[test]
fn a_deferred_transaction_reads_one_state_and_blocks_no_writer() {
    let file = TempFile::seeded("deferred");
    file.open().execute_batch("PRAGMA journal_mode = WAL").unwrap();
    let conn = SharedConnection::new(file.open());
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let snapshot = conn.begin_deferred_transaction().unwrap();
    assert_eq!(users.count().execute().unwrap(), 5);
    file.open().execute_batch("INSERT INTO users (name, age) VALUES ('Finn', 30)").unwrap();
    assert_eq!(users.count().execute().unwrap(), 5, "as when the transaction began");
    snapshot.commit().unwrap();
    assert_eq!(users.count().execute().unwrap(), 6);
}

#[tokio::test]
async fn an_async_deferred_transaction_reads_one_state_and_blocks_no_writer() {
    let file = TempFile::seeded("deferred_async");
    file.open().execute_batch("PRAGMA journal_mode = WAL").unwrap();
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let snapshot = conn.begin_deferred_transaction_async().await.unwrap();
    assert_eq!(users.count_async().await.unwrap(), 5);
    file.open().execute_batch("INSERT INTO users (name, age) VALUES ('Finn', 30)").unwrap();
    assert_eq!(users.count_async().await.unwrap(), 5, "as when the transaction began");
    snapshot.commit_async().await.unwrap();
    assert_eq!(users.count_async().await.unwrap(), 6);
}

#[test]
fn a_transaction_on_a_read_only_database_reads() {
    let file = TempFile::seeded("read_only");
    let connection = rusqlite::Connection::open_with_flags(&file.0, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let conn = SharedConnection::new(connection);
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let transaction = conn.begin_transaction().unwrap();
    assert_eq!(users.count().execute().unwrap(), 5);
    transaction.commit().unwrap();
}

#[test]
fn a_nested_transaction_fails_and_leaves_the_outer_one_alone() {
    let file = TempFile::seeded("nested");
    let conn = SharedConnection::new(file.open());
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let transaction = conn.begin_transaction().unwrap();
    users.add(&user("Finn", 30));
    conn.save_changes().unwrap();
    assert!(conn.begin_transaction().is_err());
    transaction.commit().unwrap();
    assert_eq!(committed_names(&file), seeded_and(&["Finn"]));
}

#[tokio::test]
async fn a_nested_async_transaction_fails_and_leaves_the_outer_one_alone() {
    let file = TempFile::seeded("nested_async");
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let transaction = conn.begin_transaction_async().await.unwrap();
    users.add(&user("Finn", 30));
    conn.save_changes_async().await.unwrap();
    assert!(conn.begin_transaction_async().await.is_err());
    transaction.commit_async().await.unwrap();
    assert_eq!(committed_names(&file), seeded_and(&["Finn"]));
    // One that was started by hand counts too.
    conn.lock().await.unwrap().execute("BEGIN").await.unwrap();
    assert!(conn.begin_transaction_async().await.is_err());
    conn.lock().await.unwrap().execute("ROLLBACK").await.unwrap();
    conn.begin_transaction_async().await.unwrap().rollback_async().await.unwrap();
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

#[test]
fn a_query_with_functions_can_run_inside_another_one() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    let rounded = |id: i64| query!(Order::query().where_(|o| o.id == id).select(|o| o.total.floor())).first().execute_on(&connection).unwrap();
    // The first query defines the functions, which SQLite does not let the second one replace.
    let mut floors = Vec::new();
    query!(Order::query().where_(|o| o.total.ceil() > 5.0).order_by(|o| o.id).select(|o| o.id)).for_each_on(&connection, |id| floors.push(rounded(id))).unwrap();
    assert_eq!(floors, [10.0, 20.0, 7.0]);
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
