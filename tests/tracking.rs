//! Tracked entities and concurrency tokens, like the change tracker of Entity Framework with
//! `[ConcurrencyCheck]` and `[Timestamp]`.

mod db_common;
mod query_common;

use db_common::SCHEMA;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{Change, DbContext, Entity, EntityValues, QueryError, SharedConnection, Sqlite, Table, Tracked, Value};
use query_common::User;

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
    account: Table<Account, SharedConnection<rusqlite::Connection>>,
    document: Table<Document, SharedConnection<rusqlite::Connection>>,
}

fn open() -> Db {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    conn.lock().execute_batch(TABLES).unwrap();
    Db::new(conn)
}

fn sql(change: Option<Change>) -> String {
    change.expect("a change").to_sql(&Sqlite).sql
}

// SQL

#[test]
fn tracked_entities_update_only_what_changed() {
    let mut eve = Tracked::new(User { id: 5, name: "Eve".into(), age: 25, email: None });
    assert!(!eve.is_modified());
    assert!(Change::update_tracked(&eve).is_none(), "nothing changed, nothing to write");
    eve.age = 26;
    eve.email = Some("eve@new.example".into());
    assert_eq!(eve.modified_columns(), ["age", "email"]);
    assert_eq!(sql(Change::update_tracked(&eve)), r#"UPDATE "users" SET "age" = ?, "email" = ? WHERE "id" = ?"#);
    eve.accept_changes();
    assert!(!eve.is_modified());
}

#[test]
fn concurrency_tokens_and_row_versions_guard_updates_and_deletes() {
    assert_eq!((Account::CONCURRENCY_TOKENS, Account::ROW_VERSION), (&[2usize][..], None));
    assert_eq!((Document::CONCURRENCY_TOKENS, Document::ROW_VERSION), (&[2usize][..], Some(2)));

    let account = Account { id: 1, balance: 90, stamp: Some("b".into()) };
    assert_eq!(sql(Some(Change::update(&account))), r#"UPDATE "accounts" SET "balance" = ?, "stamp" = ? WHERE "id" = ? AND "stamp" = ?"#);
    assert_eq!(Change::delete(&account).to_sql(&Sqlite).sql, r#"DELETE FROM "accounts" WHERE "id" = ? AND "stamp" = ?"#);
    // A tracked entity checks the token it was loaded with and writes the new one.
    let mut tracked = Tracked::new(Account { id: 1, balance: 100, stamp: Some("a".into()) });
    tracked.balance = 90;
    tracked.stamp = Some("b".into());
    let update = Change::update_tracked(&tracked).unwrap().to_sql(&Sqlite);
    assert_eq!(update.sql, r#"UPDATE "accounts" SET "balance" = ?, "stamp" = ? WHERE "id" = ? AND "stamp" = ?"#);
    assert_eq!(update.params, [Value::Int(90), Value::Text("b".into()), Value::Int(1), Value::Text("a".into())]);
    // A NULL token is compared with IS NULL.
    let unstamped = Account { id: 2, balance: 40, stamp: None };
    assert_eq!(Change::delete(&unstamped).to_sql(&Sqlite).sql, r#"DELETE FROM "accounts" WHERE "id" = ? AND "stamp" IS NULL"#);

    // The database increases the row version and the update reads it back.
    let document = Document { id: 1, title: "Final".into(), version: 1 };
    assert_eq!(
        sql(Some(Change::update(&document))),
        r#"UPDATE "documents" SET "title" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#
    );
}

// Blocking

#[test]
fn a_tracked_update_keeps_columns_others_changed() {
    let db = open();
    let mut bob = Tracked::new(db.user.find(2).execute().unwrap().unwrap());
    // Another writer changes Bob's age meanwhile.
    db.source().lock().execute("UPDATE users SET age = 99 WHERE id = 2", []).unwrap();
    bob.name = "Robert".into();
    db.user.update(&bob);
    assert_eq!(db.save_changes().unwrap(), 1);
    bob.accept_changes();
    let saved = db.user.find(2).execute().unwrap().unwrap();
    assert_eq!((saved.name.as_str(), saved.age), ("Robert", 99), "only the name was written");
    // An unchanged tracked entity queues nothing.
    db.user.update(&bob);
    assert!(!db.source().has_changes());
}

#[test]
fn a_stale_concurrency_token_fails_and_writes_nothing() {
    let db = open();
    let mut first = Tracked::new(db.account.find(1).execute().unwrap().unwrap());
    let mut second = first.clone();

    first.balance -= 10;
    first.stamp = Some("b".into());
    db.account.update(&first);
    db.save_changes().unwrap();

    // The second copy still has the token "a", which the row no longer has.
    second.balance -= 30;
    second.stamp = Some("c".into());
    db.account.update(&second);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    db.source().discard_changes();
    assert_eq!(db.account.find(1).execute().unwrap().unwrap().balance, 90);

    // Removing with the stale token fails too; with the current one it succeeds.
    db.account.remove(&second);
    assert!(db.save_changes().is_err());
    db.source().discard_changes();
    first.accept_changes();
    db.account.remove(&first);
    assert_eq!(db.save_changes().unwrap(), 1);
}

#[test]
fn row_versions_are_increased_and_handed_back() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let stale = document.clone();

    document.title = "Review".into();
    let updated = db.document.update(&document);
    assert_eq!(updated.row_version(), None, "no version before save_changes");
    db.save_changes().unwrap();
    assert_eq!(updated.row_version(), Some(2));
    assert!(updated.assign_row_version(&mut document));
    assert_eq!(document.version, 2);

    // A copy with the old version cannot overwrite the review.
    let mut conflicting = stale;
    conflicting.title = "Overwritten".into();
    db.document.update(&conflicting);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    db.source().discard_changes();

    // The entity with the version handed back updates again, also when tracked.
    let mut tracked = Tracked::new(document);
    tracked.title = "Final".into();
    let updated = db.document.update(&tracked);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut tracked);
    tracked.accept_changes();
    assert_eq!((tracked.version, tracked.title.as_str()), (3, "Final"));
    assert_eq!(db.document.find(1).execute().unwrap().unwrap(), tracked.into_inner());
}

// Async

#[tokio::test]
async fn async_saves_hand_back_row_versions() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(TABLES).await.unwrap();
    let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let mut document = Tracked::new(documents.find_async(1).await.unwrap().unwrap());
    document.title = "Async".into();
    let updated = documents.update(&document);
    conn.save_changes_async().await.unwrap();
    updated.assign_row_version(&mut document);
    document.accept_changes();
    assert_eq!(documents.find_async(1).await.unwrap().unwrap(), *document);

    let stale = Document { id: 1, title: "Stale".into(), version: 1 };
    documents.update(&stale);
    assert!(matches!(conn.save_changes_async().await, Err(QueryError::RowNotFound { .. })));
}
