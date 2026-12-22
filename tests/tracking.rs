//! Entities a context tracks by default, like the change tracker of Entity Framework, with
//! `as_no_tracking`, `[ConcurrencyCheck]` and `[Timestamp]`.

mod db_common;
mod query_common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{Change, DbContext, Entity, EntityValues, QueryError, SharedConnection, Sqlite, Table, Value};
use query_common::{Order, User};

/// A balance guarded by a token the application changes on every write, like
/// `[ConcurrencyCheck]`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "accounts")]
struct Account {
    id: i64,
    balance: i64,
    #[entity(concurrency_token)]
    stamp: Option<String>,
}

/// A document whose version the database increases on every update, like `[Timestamp]`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "documents")]
struct Document {
    id: i64,
    title: String,
    #[entity(row_version)]
    version: i64,
}

const TABLES: &str = "
    CREATE TABLE accounts (id INTEGER PRIMARY KEY, balance INTEGER NOT NULL, stamp TEXT);
    INSERT INTO accounts VALUES (1, 100, 'a'), (2, 50, NULL);
    CREATE TABLE documents (id INTEGER PRIMARY KEY, title TEXT NOT NULL, version INTEGER NOT NULL);
    INSERT INTO documents VALUES (1, 'Draft', 1);
";

#[derive(DbContext)]
struct Db {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    order: Table<Order, SharedConnection<rusqlite::Connection>>,
    account: Table<Account, SharedConnection<rusqlite::Connection>>,
    document: Table<Document, SharedConnection<rusqlite::Connection>>,
}

fn open_connection(connection: rusqlite::Connection) -> Db {
    Db::new(SharedConnection::new(connection))
}

fn open() -> Db {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch(TABLES).unwrap();
    open_connection(connection)
}

fn raw(db: &Db, sql: &str) {
    db.source().lock().execute_batch(sql).unwrap();
}

// SQL

#[test]
fn update_from_writes_only_what_changed() {
    let mut eve = User { id: 5, name: "Eve".into(), age: 25, email: None };
    let original = eve.values();
    assert!(Change::update_from(&original, &eve).is_none(), "nothing changed, nothing to write");
    eve.age = 26;
    eve.email = Some("eve@new.example".into());
    let update = Change::update_from(&original, &eve).unwrap().to_sql(&Sqlite);
    assert_eq!(update.sql, r#"UPDATE "users" SET "age" = ?, "email" = ? WHERE "id" = ?"#);
}

#[test]
fn concurrency_tokens_and_row_versions_guard_updates_and_deletes() {
    assert_eq!((Account::CONCURRENCY_TOKENS, Account::ROW_VERSION), (&[2usize][..], None));
    assert_eq!((Document::CONCURRENCY_TOKENS, Document::ROW_VERSION), (&[2usize][..], Some(2)));

    let account = Account { id: 1, balance: 90, stamp: Some("b".into()) };
    assert_eq!(Change::update(&account).to_sql(&Sqlite).sql, r#"UPDATE "accounts" SET "balance" = ?, "stamp" = ? WHERE "id" = ? AND "stamp" = ?"#);
    assert_eq!(Change::delete(&account).to_sql(&Sqlite).sql, r#"DELETE FROM "accounts" WHERE "id" = ? AND "stamp" = ?"#);
    // The token checked is the original one, and the new one is written.
    let original = Account { id: 1, balance: 100, stamp: Some("a".into()) }.values();
    let update = Change::update_from(&original, &account).unwrap().to_sql(&Sqlite);
    assert_eq!(update.params, [Value::Int(90), Value::Text("b".into()), Value::Int(1), Value::Text("a".into())]);
    // A NULL token is compared with IS NULL.
    let unstamped = Account { id: 2, balance: 40, stamp: None };
    assert_eq!(Change::delete(&unstamped).to_sql(&Sqlite).sql, r#"DELETE FROM "accounts" WHERE "id" = ? AND "stamp" IS NULL"#);
    // The database increases the row version and the update reads it back.
    let document = Document { id: 1, title: "Final".into(), version: 1 };
    assert_eq!(
        Change::update(&document).to_sql(&Sqlite).sql,
        r#"UPDATE "documents" SET "title" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#
    );
}

// Tracking by default

#[test]
fn loaded_entities_are_tracked_and_update_only_what_changed() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    assert_eq!(db.source().tracked_count(), 1);
    // Another writer changes Bob's age meanwhile.
    raw(&db, "UPDATE users SET age = 99 WHERE id = 2");
    bob.name = "Robert".into();
    db.user.update(&bob);
    assert_eq!(db.save_changes().unwrap(), 1);
    let saved = db.user.as_no_tracking().find(2).execute().unwrap().unwrap();
    assert_eq!((saved.name.as_str(), saved.age), ("Robert", 99), "only the name was written");

    // The save refreshed what is tracked: an unchanged entity queues nothing.
    db.user.update(&bob);
    assert!(!db.source().has_changes());
}

#[test]
fn as_no_tracking_leaves_entities_untracked() {
    let db = open();
    let users = db.user.as_no_tracking().to_list().unwrap();
    assert_eq!((users.len(), db.source().tracked_count()), (5, 0));
    // An untracked entity is updated as a whole, as Entity Framework updates a detached one.
    let mut bob = users.into_iter().find(|user| user.id == 2).unwrap();
    raw(&db, "UPDATE users SET age = 99 WHERE id = 2");
    bob.name = "Robert".into();
    db.user.update(&bob);
    db.save_changes().unwrap();
    assert_eq!(db.user.as_no_tracking().find(2).execute().unwrap().unwrap().age, 25, "every column was written");

    // A projection holds no entity, so nothing is tracked.
    let names = query!(db.user.select(|u| u.name)).to_list().unwrap();
    assert_eq!(names.len(), 5);
    assert_eq!(db.source().tracked_count(), 1, "only Bob, tracked by the save");
}

#[test]
fn every_way_of_loading_tracks_its_entities() {
    let db = open();
    db.user.to_list().unwrap();
    assert_eq!(db.source().tracked_count(), 5);
    db.source().discard_changes();
    assert_eq!(db.source().tracked_count(), 0, "discard_changes clears the tracker, like ChangeTracker.Clear()");

    // Both entities of a join, and the parents and related rows of an include.
    query!(db.user.join(&db.order, |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(db.source().tracked_count(), 3 + 4);
    db.source().discard_changes();
    query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(db.source().tracked_count(), 1 + 2);
    db.source().discard_changes();
    let mut seen = 0;
    query!(db.user.where_(|u| u.age > 30)).for_each(|_| seen += 1).unwrap();
    assert_eq!((seen, db.source().tracked_count()), (2, 2));
    db.source().discard_changes();
    query!(db.user.where_(|u| u.age > 30)).as_no_tracking().for_each(|_| ()).unwrap();
    assert_eq!(db.source().tracked_count(), 0);
}

#[test]
fn added_entities_are_tracked_with_their_generated_key() {
    let db = open();
    let mut finn = User { id: 0, name: "Finn".into(), age: 30, email: None };
    let added = db.user.add(&finn);
    db.save_changes().unwrap();
    added.assign_key(&mut finn);
    assert_eq!(db.source().tracked_count(), 1);
    finn.age = 31;
    db.user.update(&finn);
    db.save_changes().unwrap();
    assert_eq!(db.user.find(finn.id).execute().unwrap().unwrap().age, 31);
    // A removed entity is no longer tracked.
    db.user.remove(&finn);
    db.save_changes().unwrap();
    assert!(db.user.find(finn.id).execute().unwrap().is_none());
}

#[test]
fn a_tracked_row_version_follows_every_save() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    document.title = "Review".into();
    let updated = db.document.update(&document);
    db.save_changes().unwrap();
    assert_eq!(updated.row_version(), Some(2));

    // The tracker holds the new version, so the entity updates again without being reloaded.
    document.title = "Final".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    let saved = db.document.as_no_tracking().find(1).execute().unwrap().unwrap();
    assert_eq!((saved.title.as_str(), saved.version), ("Final", 3));
}

// Concurrency between contexts, as between two requests

struct TempFile(PathBuf);

impl TempFile {
    fn seeded() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("linqrs_tracking_{}_{}.db", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&path);
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection.execute_batch(TABLES).unwrap();
        TempFile(path)
    }

    fn context(&self) -> Db {
        open_connection(rusqlite::Connection::open(&self.0).unwrap())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn a_stale_concurrency_token_fails_and_writes_nothing() {
    let file = TempFile::seeded();
    let (first, second) = (file.context(), file.context());
    let mut mine = first.account.find(1).execute().unwrap().unwrap();
    let mut theirs = second.account.find(1).execute().unwrap().unwrap();

    mine.balance -= 10;
    mine.stamp = Some("b".into());
    first.account.update(&mine);
    first.save_changes().unwrap();

    // The second context loaded the token "a", which the row no longer has.
    theirs.balance -= 30;
    theirs.stamp = Some("c".into());
    second.account.update(&theirs);
    assert!(matches!(second.save_changes(), Err(QueryError::RowNotFound { .. })));
    assert_eq!(second.account.as_no_tracking().find(1).execute().unwrap().unwrap().balance, 90);

    // Removing with the stale token fails too.
    second.source().discard_changes();
    second.account.remove(&theirs);
    assert!(second.save_changes().is_err());
}

#[test]
fn a_stale_row_version_fails() {
    let file = TempFile::seeded();
    let (first, second) = (file.context(), file.context());
    let mut mine = first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    mine.title = "Mine".into();
    first.document.update(&mine);
    first.save_changes().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    assert!(matches!(second.save_changes(), Err(QueryError::RowNotFound { .. })));
}

// Async

#[tokio::test]
async fn async_queries_track_by_default() {
    use futures_util::StreamExt;

    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(TABLES).await.unwrap();
    let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());

    let mut document = documents.find_async(1).await.unwrap().unwrap();
    assert_eq!(conn.tracked_count(), 1);
    document.title = "Async".into();
    documents.update(&document);
    conn.save_changes_async().await.unwrap();
    document.title = "Again".into();
    documents.update(&document);
    conn.save_changes_async().await.unwrap();
    let saved = documents.as_no_tracking().find_async(1).await.unwrap().unwrap();
    assert_eq!((saved.title.as_str(), saved.version), ("Again", 3));

    conn.discard_changes();
    documents.to_list_async().await.unwrap();
    assert_eq!(conn.tracked_count(), 1);
    conn.discard_changes();
    let streamed: Vec<_> = documents.as_stream().collect().await;
    assert_eq!((streamed.len(), conn.tracked_count()), (1, 1));
    conn.discard_changes();
    documents.as_no_tracking().to_list_async().await.unwrap();
    assert_eq!(conn.tracked_count(), 0);
}
