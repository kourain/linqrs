//! Entities a context tracks by default, like the change tracker of Entity Framework, with
//! `as_no_tracking`, `[ConcurrencyCheck]` and `[Timestamp]`.

mod db_common;
mod query_common;

use std::time::Duration;

use db_common::{SCHEMA, TempFile, at_every_wait, cancel_after, cancel_commit};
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

/// What the database holds, without tracking it.
fn stored_user(db: &Db, id: i64) -> User {
    db.user.as_no_tracking().find(id).execute().unwrap().unwrap()
}

fn stored_account(db: &Db) -> Account {
    db.account.as_no_tracking().find(1).execute().unwrap().unwrap()
}

fn stored_document(db: &Db) -> Document {
    db.document.as_no_tracking().find(1).execute().unwrap().unwrap()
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

    // A batch tracks what each of its queries returns.
    let (count, bob, orders, _untracked) = db
        .source()
        .batch((db.user.count(), db.user.find(2), query!(db.order.where_(|o| o.user_id == 1)), db.account.as_no_tracking()))
        .unwrap();
    assert_eq!((count, bob.is_some(), orders.len()), (5, true, 2));
    assert_eq!(db.source().tracked_count(), 1 + 2);
    db.source().discard_changes();
    db.source().batch(vec![db.user.find(1), db.user.find(2), db.user.find(9)]).unwrap();
    assert_eq!(db.source().tracked_count(), 2);
}

#[test]
fn as_no_tracking_on_one_side_holds_for_the_whole_query() {
    let db = open();
    let orders = db.order.as_no_tracking();
    query!(db.user.join(&orders, |u| u.id, |o| o.user_id)).to_list().unwrap();
    query!(db.user.include_many(&orders, |u| u.id, |o| o.user_id)).to_list().unwrap();
    db.user.concat(db.user.as_no_tracking()).to_list().unwrap();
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

// Repeated changes of one entity

#[test]
fn the_last_update_before_a_save_wins() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    // Taken back before the save: the row must end with the values of the entity.
    bob.age = 25;
    db.user.update(&bob);
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).age, 25);
}

#[test]
fn an_entity_with_a_token_can_change_twice_in_one_save() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    document.title = "Review".into();
    db.document.update(&document);
    document.title = "Final".into();
    let updated = db.document.update(&document);
    let mut account = db.account.find(1).execute().unwrap().unwrap();
    account.balance = 90;
    account.stamp = Some("b".into());
    db.account.update(&account);
    account.balance = 80;
    db.account.update(&account);
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(stored_document(&db), Document { id: 1, title: "Final".into(), version: 3 });
    assert_eq!(updated.row_version(), Some(3));
    assert_eq!(stored_account(&db), Account { id: 1, balance: 80, stamp: Some("b".into()) });

    // An update and then a delete in one save.
    document.title = "Last".into();
    db.document.update(&document);
    db.document.remove(&document);
    db.save_changes().unwrap();
    assert_eq!(db.document.count().execute().unwrap(), 0);
}

#[test]
fn an_added_entity_can_change_before_the_save() {
    let db = open();
    let mut account = Account { id: 9, balance: 1, stamp: Some("a".into()) };
    db.account.add(&account);
    account.balance = 2;
    account.stamp = Some("b".into());
    db.account.update(&account);
    db.save_changes().unwrap();
    assert_eq!(db.account.as_no_tracking().find(9).execute().unwrap(), Some(account));
}

#[test]
fn the_last_of_a_remove_and_an_update_wins() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    db.document.remove(&document);
    db.document.remove(&document);
    assert_eq!(db.source().pending_changes().len(), 1, "removing twice deletes once");
    // An update after a remove keeps the row, as the last call sets the entity's state in
    // Entity Framework.
    document.title = "Kept".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    assert_eq!(stored_document(&db).title, "Kept");
    // An unchanged entity is kept too, without a statement.
    db.document.remove(&document);
    db.document.update(&document);
    assert!(!db.source().has_changes());

    // A removed row can be added again with other values.
    db.document.remove(&document);
    db.document.add(&Document { id: 1, title: "New".into(), version: 7 });
    db.save_changes().unwrap();
    assert_eq!(stored_document(&db), Document { id: 1, title: "New".into(), version: 7 });
}

#[test]
fn an_unchanged_entity_with_a_row_version_queues_nothing_after_a_save() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    document.title = "Review".into();
    let updated = db.document.update(&document);
    db.save_changes().unwrap();
    // Neither the entity with the old version nor the one with the new version differs.
    db.document.update(&document);
    updated.assign_row_version(&mut document);
    db.document.update(&document);
    assert!(!db.source().has_changes());
}

// Entities loaded again

#[test]
fn an_entity_loaded_again_with_other_values_is_written_as_it_is() {
    let db = open();
    let first = db.user.find(2).execute().unwrap().unwrap();
    query!(db.user.where_(|u| u.id == 2).execute_update(|u| u.age.set(99))).unwrap();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    assert_eq!((first.age, bob.age), (25, 99));
    bob.age = 25;
    db.user.update(&bob);
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).age, 25, "the age the entity was first loaded with is a change too");
}

#[test]
fn other_values_found_after_an_update_was_queued_are_not_forgotten() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    bob.name = "Robert".into();
    db.user.update(&bob);
    raw(&db, "UPDATE users SET age = 99 WHERE id = 2");
    let mut again = db.user.find(2).execute().unwrap().unwrap();
    assert_eq!((again.name.as_str(), again.age), ("Bob", 99));
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).age, 99, "the update wrote only the name");
    // The save did not write the age, so setting it back is still a change.
    again.name = "Robert".into();
    again.age = 25;
    db.user.update(&again);
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).age, 25);
}

/// The same table and columns as `Account`, with another key.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "accounts")]
struct AccountByBalance {
    id: i64,
    #[entity(key)]
    balance: i64,
    stamp: Option<String>,
}

/// Some of the columns of `accounts`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "accounts")]
struct AccountStamp {
    id: i64,
    stamp: Option<String>,
}

#[test]
fn entity_types_on_one_table_are_tracked_apart() {
    let db = open();
    raw(&db, "INSERT INTO accounts VALUES (7, 1, 'x')");
    let stamps: Table<AccountStamp, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    let by_balance: Table<AccountByBalance, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    stamps.find(1).execute().unwrap().unwrap();
    let mut account = db.account.find(1).execute().unwrap().unwrap();
    // The key of this one is `balance`, which is 1 as the key of `account`.
    let mut other = by_balance.find(1).execute().unwrap().unwrap();
    assert_eq!(db.source().tracked_count(), 3);
    account.balance = 95;
    db.account.update(&account);
    other.stamp = Some("y".into());
    by_balance.update(&other);
    db.save_changes().unwrap();
    let saved = query!(db.account.as_no_tracking().order_by(|a| a.id)).to_list().unwrap();
    let saved: Vec<_> = saved.iter().map(|account| (account.id, account.balance, account.stamp.as_deref())).collect();
    assert_eq!(saved, [(1, 95, Some("a")), (2, 50, None), (7, 1, Some("y"))]);
}

// Transactions

#[test]
fn a_rollback_takes_back_what_is_tracked() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    document.title = "Review".into();
    let updated = db.document.update(&document);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut document);
    transaction.rollback().unwrap();
    assert_eq!((stored_user(&db, 2).age, stored_document(&db).version), (25, 1));

    // Trying again writes the same changes again, also with the row version rolled back.
    db.user.update(&bob);
    db.document.update(&document);
    db.save_changes().unwrap();
    assert_eq!((stored_user(&db, 2).age, stored_document(&db).title.as_str()), (26, "Review"));
    assert_eq!(stored_document(&db).version, 2);
}

#[test]
fn a_dropped_transaction_takes_back_what_is_tracked() {
    let db = open();
    let bob = db.user.find(2).execute().unwrap().unwrap();
    {
        let _transaction = db.begin_transaction().unwrap();
        db.user.remove(&bob);
        db.user.add(&User { id: 20, name: "Finn".into(), age: 30, email: None });
        db.user.find(3).execute().unwrap();
        db.save_changes().unwrap();
        assert_eq!(db.source().tracked_count(), 2, "Alice and Finn");
    }
    assert_eq!(db.source().tracked_count(), 2, "Bob, as before the transaction, and Alice, whom it only loaded");
    db.user.remove(&bob);
    db.save_changes().unwrap();
    assert_eq!(db.user.count().execute().unwrap(), 4);
}

#[test]
fn a_change_queued_on_a_rolled_back_save_starts_again() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    document.title = "Review".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    document.title = "Final".into();
    db.document.update(&document);
    transaction.rollback().unwrap();
    // The queued update checks the version 2, which was rolled back.
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    document.title = "Final".into();
    db.document.update(&document);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored_document(&db), Document { id: 1, title: "Final".into(), version: 2 });
}

#[test]
fn a_committed_transaction_keeps_what_is_tracked() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    document.title = "Review".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    transaction.commit().unwrap();
    db.document.update(&document);
    assert!(!db.source().has_changes());
    document.title = "Final".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    assert_eq!(stored_document(&db).version, 3);
}

#[test]
fn other_values_loaded_in_a_transaction_are_not_forgotten_by_a_rollback() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    first.user.find(2).execute().unwrap().unwrap();
    raw(&second, "UPDATE users SET age = 99 WHERE id = 2");
    let transaction = first.begin_transaction().unwrap();
    let mut bob = first.user.find(2).execute().unwrap().unwrap();
    transaction.rollback().unwrap();
    // Back to the age it was first loaded with, which is not what the row has.
    bob.age = 25;
    first.user.update(&bob);
    first.save_changes().unwrap();
    assert_eq!(stored_user(&second, 2).age, 25);
}

#[test]
fn a_row_version_loaded_in_a_transaction_stays_valid_after_a_rollback() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    second.save_changes().unwrap();
    let transaction = first.begin_transaction().unwrap();
    let mut document = first.document.find(1).execute().unwrap().unwrap();
    transaction.rollback().unwrap();
    // The title the context knew first is a change of the row that the transaction loaded.
    document.title = "Draft".into();
    first.document.update(&document);
    assert_eq!(first.save_changes().unwrap(), 1);
    assert_eq!(stored_document(&second), Document { id: 1, title: "Draft".into(), version: 3 });
}

#[test]
fn an_entity_loaded_in_a_dropped_transaction_stays_tracked() {
    let db = open();
    let (mut account, mut bob) = {
        let _transaction = db.begin_transaction().unwrap();
        (db.account.find(1).execute().unwrap().unwrap(), db.user.find(2).execute().unwrap().unwrap())
    };
    // The update checks the stamp the account was loaded with, not the new one.
    account.balance = 90;
    account.stamp = Some("b".into());
    db.account.update(&account);
    bob.age = 26;
    db.user.update(&bob);
    assert_eq!(db.source().pending_changes()[1].to_sql(&Sqlite).sql, r#"UPDATE "users" SET "age" = ? WHERE "id" = ?"#);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(stored_account(&db), account);
}

#[test]
fn a_rollback_takes_back_what_was_written_of_a_forgotten_row() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    db.save_changes().unwrap();
    db.source().discard_changes();
    let bob = db.user.find(2).execute().unwrap().unwrap();
    transaction.rollback().unwrap();
    // The query loaded an age that was rolled back.
    db.user.update(&bob);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored_user(&db, 2).age, 26);
}

#[test]
fn a_rollback_tells_the_copy_of_another_version_from_the_tracked_one() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    second.save_changes().unwrap();
    // The first context still knows the version 1 and is given a copy with the version 2.
    let mut document = first.document.as_no_tracking().find(1).execute().unwrap().unwrap();
    let transaction = first.begin_transaction().unwrap();
    document.title = "Mine".into();
    first.document.update(&document);
    assert_eq!(first.save_changes().unwrap(), 1);
    transaction.rollback().unwrap();
    first.document.update(&document);
    assert_eq!(first.save_changes().unwrap(), 1);
    assert_eq!(stored_document(&second), Document { id: 1, title: "Mine".into(), version: 3 });
}

#[test]
fn a_rollback_takes_back_the_save_before_a_conflict() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    document.title = "Review".into();
    let updated = db.document.update(&document);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut document);
    raw(&db, "UPDATE documents SET version = 9");
    document.title = "Final".into();
    db.document.update(&document);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    transaction.rollback().unwrap();
    // The entity has the version 2, which was rolled back with the save that wrote it.
    db.document.update(&document);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored_document(&db), Document { id: 1, title: "Final".into(), version: 2 });
}

#[test]
fn a_rollback_takes_back_an_update_and_the_delete_after_it() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    document.title = "Review".into();
    let updated = db.document.update(&document);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut document);
    db.document.remove(&document);
    db.save_changes().unwrap();
    transaction.rollback().unwrap();
    // The entity has the version 2, which was rolled back with the delete.
    db.document.update(&document);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored_document(&db), Document { id: 1, title: "Review".into(), version: 2 });
}

// Saves that fail

#[test]
fn a_failed_save_can_be_corrected_and_retried() {
    let db = open();
    raw(&db, "CREATE UNIQUE INDEX users_email ON users (email)");
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    bob.name = "Robert".into();
    bob.email = Some("eve@example.com".into());
    db.user.update(&bob);
    assert!(db.save_changes().is_err());
    // The next update replaces the one that failed.
    bob.email = Some("bob@example.com".into());
    db.user.update(&bob);
    assert_eq!(db.save_changes().unwrap(), 1);
    let saved = stored_user(&db, 2);
    assert_eq!((saved.name.as_str(), saved.email.as_deref()), ("Robert", Some("bob@example.com")));
    // Taking the change back leaves nothing to save.
    bob.email = Some("eve@example.com".into());
    db.user.update(&bob);
    assert!(db.save_changes().is_err());
    bob.email = Some("bob@example.com".into());
    db.user.update(&bob);
    assert!(!db.source().has_changes());
}

/// A team whose key the caller chooses, such as a GUID.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "teams")]
struct Team {
    #[entity(key)]
    code: String,
    size: i64,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "members")]
struct Member {
    #[entity(key)]
    name: String,
    team: String,
}

const TEAMS: &str = "
    CREATE TABLE teams (code TEXT PRIMARY KEY, size INTEGER NOT NULL CHECK (size > 0));
    CREATE TABLE members (name TEXT PRIMARY KEY, team TEXT NOT NULL REFERENCES teams (code));
";

#[test]
fn a_failed_insert_can_be_corrected_added_again_or_removed() {
    let db = open();
    raw(&db, TEAMS);
    let teams: Table<Team, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    let members: Table<Member, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    let mut team = Team { code: "red".into(), size: 0 };
    teams.add(&team);
    members.add(&Member { name: "Ann".into(), team: "red".into() });
    assert!(db.save_changes().is_err(), "the size must be positive");
    // The corrected team is still inserted, and before its member.
    team.size = 1;
    teams.update(&team);
    assert_eq!(db.save_changes().unwrap(), 2);

    let mut team = Team { code: "blue".into(), size: -1 };
    teams.add(&team);
    members.add(&Member { name: "Ben".into(), team: "blue".into() });
    assert!(db.save_changes().is_err());
    team.size = 2;
    teams.add(&team);
    assert_eq!(db.save_changes().unwrap(), 2);

    let team = Team { code: "green".into(), size: -1 };
    teams.add(&team);
    assert!(db.save_changes().is_err());
    teams.remove(&team);
    assert!(!db.source().has_changes(), "the team was never inserted");
    assert_eq!(teams.as_no_tracking().to_list().unwrap().len(), 2);
}

#[test]
fn a_failed_replacement_keeps_its_delete() {
    let db = open();
    raw(&db, "CREATE UNIQUE INDEX documents_title ON documents (title); INSERT INTO documents VALUES (2, 'Other', 1);");
    let old = db.document.find(1).execute().unwrap().unwrap();
    let mut new = Document { id: 1, title: "Other".into(), version: 5 };
    db.document.remove(&old);
    db.document.add(&new);
    assert!(db.save_changes().is_err(), "the title is taken");
    // Correcting the new entity must not bring the old one back.
    new.title = "New".into();
    db.document.update(&new);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(stored_document(&db), new);
}

// Conflicts with another context

#[test]
fn a_conflict_can_be_resolved_after_loading_the_row_again() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mut mine = first.account.find(1).execute().unwrap().unwrap();
    let mut theirs = second.account.find(1).execute().unwrap().unwrap();
    theirs.balance -= 10;
    theirs.stamp = Some("b".into());
    second.account.update(&theirs);
    second.save_changes().unwrap();
    mine.balance -= 30;
    mine.stamp = Some("c".into());
    first.account.update(&mine);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
    // The same stale entity conflicts again, however often it is tried.
    first.account.update(&mine);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
    // Load the row and apply the change to it, as after a DbUpdateConcurrencyException.
    let mut fresh = first.account.find(1).execute().unwrap().unwrap();
    assert_eq!(fresh.balance, 90);
    fresh.balance -= 30;
    fresh.stamp = Some("c".into());
    first.account.update(&fresh);
    assert_eq!(first.save_changes().unwrap(), 1);
    assert_eq!(stored_account(&second).balance, 60);
}

#[test]
fn a_conflicting_delete_can_be_retried_after_loading_the_row_again() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mine = first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    second.save_changes().unwrap();
    first.document.remove(&mine);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
    let fresh = first.document.find(1).execute().unwrap().unwrap();
    first.document.remove(&fresh);
    assert_eq!(first.save_changes().unwrap(), 1);
}

#[test]
fn a_copy_older_than_the_tracked_row_version_conflicts() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mut stale = first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    second.save_changes().unwrap();
    // The first context now knows the new version, but the caller updates its old copy.
    first.document.to_list().unwrap();
    stale.title = "Stale".into();
    first.document.update(&stale);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
    assert_eq!(stored_document(&second).title, "Theirs");
    first.source().discard_changes();
    first.document.to_list().unwrap();
    first.document.remove(&stale);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
}

// Concurrency between contexts, as between two requests

fn seeded() -> TempFile {
    let file = TempFile::seeded("tracking");
    file.open().execute_batch(TABLES).unwrap();
    file
}

/// A context of its own on the database in `file`.
fn context(file: &TempFile) -> Db {
    open_connection(file.open())
}

#[test]
fn a_stale_concurrency_token_fails_and_writes_nothing() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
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
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mut mine = first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.document.find(1).execute().unwrap().unwrap();
    mine.title = "Mine".into();
    first.document.update(&mine);
    first.save_changes().unwrap();
    theirs.title = "Theirs".into();
    second.document.update(&theirs);
    assert!(matches!(second.save_changes(), Err(QueryError::RowNotFound { .. })));
}

// Reloading and detaching one entity

#[test]
fn reload_makes_an_entity_what_the_database_has() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let mut eve = db.user.find(5).execute().unwrap().unwrap();
    bob.name = "Robert".into();
    db.user.update(&bob);
    eve.age = 26;
    db.user.update(&eve);
    raw(&db, "UPDATE users SET age = 99 WHERE id = 2");
    assert!(db.user.reload(&mut bob).unwrap());
    assert_eq!(bob.values(), [Value::Int(2), Value::Text("Bob".into()), Value::Int(99), Value::Null]);
    // Its change is dropped, the one of the other entity is not.
    assert_eq!(db.source().pending_changes().len(), 1);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!((stored_user(&db, 2).values(), stored_user(&db, 5).age), (bob.values(), 26));
    // The context compares with the values it reloaded: only the name changed.
    db.user.update(&bob);
    assert!(!db.source().has_changes());
    bob.name = "Rob".into();
    db.user.update(&bob);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).sql, r#"UPDATE "users" SET "name" = ? WHERE "id" = ?"#);
}

#[test]
fn reload_ends_a_delete_and_tracks_an_entity_that_was_not() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    db.document.remove(&document);
    assert!(db.document.reload(&mut document).unwrap());
    assert!(!db.source().has_changes());

    // Only the key of an entity built by hand counts.
    let mut anna = User { id: 1, name: String::new(), age: 0, email: None };
    assert!(db.user.as_no_tracking().reload(&mut anna).unwrap());
    assert_eq!((anna.name.as_str(), db.source().tracked_count()), ("Anna", 2));
}

#[test]
fn reload_of_a_deleted_row_leaves_the_entity_and_forgets_it() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    raw(&db, "DELETE FROM users WHERE id = 2");
    assert!(!db.user.reload(&mut bob).unwrap());
    assert_eq!((bob.age, db.source().tracked_count()), (26, 0));
    assert_eq!(db.save_changes().unwrap(), 0, "the update of the row that is gone is dropped");
    // The entity can be added as a new row.
    db.user.add(&bob);
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).values(), bob.values());
}

#[test]
fn reload_of_an_added_entity_waits_for_its_row() {
    let db = open();
    raw(&db, TEAMS);
    let teams: Table<Team, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    let mut team = Team { code: "red".into(), size: 1 };
    teams.add(&team);
    assert!(!teams.reload(&mut team).unwrap());
    assert_eq!(db.source().pending_changes().len(), 1, "the team still is to be added");
    // Another writer added the team first: it is a row like any other now.
    raw(&db, "INSERT INTO teams VALUES ('red', 7)");
    assert!(teams.reload(&mut team).unwrap());
    assert_eq!((team.size, db.source().has_changes()), (7, false));
    team.size = 8;
    teams.update(&team);
    assert_eq!(db.save_changes().unwrap(), 1);

    // An insert that a delete follows is no entity that waits to be added.
    let mut team = Team { code: "blue".into(), size: 1 };
    teams.add(&team);
    teams.remove(&team);
    assert!(!teams.reload(&mut team).unwrap());
    assert!(!db.source().has_changes());
}

/// A key of two columns, one of which ignores case.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "translations")]
struct Translation {
    #[entity(key)]
    name: String,
    #[entity(key)]
    language: i64,
    text: String,
}

#[test]
fn reload_finds_the_row_by_every_column_of_its_key() {
    let db = open();
    raw(
        &db,
        "CREATE TABLE translations (name TEXT NOT NULL COLLATE NOCASE, language INTEGER NOT NULL, text TEXT NOT NULL, PRIMARY KEY (name, language));
         INSERT INTO translations VALUES ('title', 1, 'Title'), ('title', 2, 'Titel');",
    );
    let translations: Table<Translation, SharedConnection<rusqlite::Connection>> = Table::from_source(db.source().clone());
    let mut tracked = translations.find(("title", 2)).execute().unwrap().unwrap();
    tracked.text = "Mein Titel".into();
    translations.update(&tracked);
    // The database finds the same row by another spelling of its key.
    let mut other = Translation { name: "TITLE".into(), language: 2, text: "TITEL".into() };
    translations.update(&other);
    assert!(translations.reload(&mut other).unwrap());
    assert_eq!(other, Translation { name: "title".into(), language: 2, text: "Titel".into() });
    assert_eq!((db.source().has_changes(), db.source().tracked_count()), (false, 1));
}

#[test]
fn a_conflict_is_resolved_with_reload() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mut mine = first.account.find(1).execute().unwrap().unwrap();
    let mut document = first.document.find(1).execute().unwrap().unwrap();
    let mut theirs = second.account.find(1).execute().unwrap().unwrap();
    theirs.balance -= 10;
    theirs.stamp = Some("b".into());
    second.account.update(&theirs);
    second.save_changes().unwrap();

    document.title = "Review".into();
    first.document.update(&document);
    mine.balance -= 30;
    mine.stamp = Some("c".into());
    first.account.update(&mine);
    assert!(matches!(first.save_changes(), Err(QueryError::RowNotFound { .. })));
    // The values of the database win for the account, and the document is saved.
    assert!(first.account.reload(&mut mine).unwrap());
    assert_eq!(mine, theirs);
    assert_eq!(first.save_changes().unwrap(), 1);
    assert_eq!((stored_account(&second), stored_document(&second).title.as_str()), (theirs, "Review"));

    // Or the change is made again on what the row is now.
    mine.balance -= 30;
    mine.stamp = Some("c".into());
    first.account.update(&mine);
    first.save_changes().unwrap();
    assert_eq!(stored_account(&second).balance, 60);
}

#[test]
fn a_copy_that_a_save_made_older_stays_one_after_reload() {
    let db = open();
    let mut document = db.document.find(1).execute().unwrap().unwrap();
    document.title = "Review".into();
    db.document.update(&document);
    db.save_changes().unwrap();
    // The save increased the version of the row, not the one of the copy.
    let mut copy = document.clone();
    db.document.reload(&mut document).unwrap();
    assert_eq!((document.version, copy.version), (2, 1));
    copy.title = "Final".into();
    db.document.update(&copy);
    assert_eq!(db.save_changes().unwrap(), 1);
    // A version from another writer is another row: the copy is stale.
    raw(&db, "UPDATE documents SET version = 9");
    db.document.reload(&mut document).unwrap();
    db.document.remove(&copy);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
}

#[test]
fn a_rollback_takes_back_what_reload_found() {
    let file = seeded();
    let (first, second) = (context(&file), context(&file));
    let mut bob = first.user.find(2).execute().unwrap().unwrap();
    let mut account = first.account.find(1).execute().unwrap().unwrap();
    let mut document = first.document.find(1).execute().unwrap().unwrap();
    raw(&second, "UPDATE users SET age = 99 WHERE id = 2; UPDATE accounts SET balance = 5, stamp = 'b' WHERE id = 1;");
    let transaction = first.begin_transaction().unwrap();
    first.user.reload(&mut bob).unwrap();
    first.account.reload(&mut account).unwrap();
    // The transaction writes this one itself.
    document.title = "Review".into();
    first.document.update(&document);
    first.save_changes().unwrap();
    first.document.reload(&mut document).unwrap();
    assert_eq!((bob.age, account.balance, document.version), (99, 5, 2));
    transaction.rollback().unwrap();

    // The entities have what the other writer committed, not what the context knew first.
    bob.age = 25;
    first.user.update(&bob);
    account.balance = 100;
    account.stamp = Some("a".into());
    first.account.update(&account);
    // The save of this one was rolled back, so it is written again.
    first.document.update(&document);
    assert_eq!(first.save_changes().unwrap(), 3);
    assert_eq!((stored_user(&second, 2).age, stored_account(&second)), (25, account));
    assert_eq!(stored_document(&second), Document { id: 1, title: "Review".into(), version: 2 });
}

#[test]
fn detach_drops_the_changes_of_one_entity() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let mut eve = db.user.find(5).execute().unwrap().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    bob.age = 27;
    db.user.update(&bob);
    eve.age = 26;
    db.user.update(&eve);
    db.user.detach(&bob);
    assert_eq!((db.source().pending_changes().len(), db.source().tracked_count()), (1, 1));
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!((stored_user(&db, 2).age, stored_user(&db, 5).age), (25, 26));
    // The context no longer knows what changed, so an update writes every column.
    db.user.update(&bob);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).sql, r#"UPDATE "users" SET "name" = ?, "age" = ?, "email" = ? WHERE "id" = ?"#);
    db.user.detach(&bob);
    // Detaching ends a delete and an insert too, and is no error for an entity that is not tracked.
    db.user.remove(&eve);
    db.user.detach(&eve);
    let finn = User { id: 20, name: "Finn".into(), age: 30, email: None };
    db.user.add(&finn);
    db.user.detach(&finn);
    db.user.detach(&finn);
    assert_eq!((db.source().has_changes(), db.source().tracked_count()), (false, 0));
}

#[test]
fn detach_lets_the_rest_of_a_failed_save_through() {
    let db = open();
    raw(&db, "CREATE UNIQUE INDEX users_email ON users (email)");
    let mut anna = db.user.find(1).execute().unwrap().unwrap();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let mut eve = db.user.find(5).execute().unwrap().unwrap();
    anna.age = 18;
    db.user.update(&anna);
    bob.email = Some("eve@example.com".into());
    db.user.update(&bob);
    eve.age = 26;
    db.user.update(&eve);
    assert!(db.save_changes().is_err(), "the email is taken");
    db.user.detach(&bob);
    // The other changes still are from the failed save: the next one of their entities takes their
    // place. One that was queued since is not, and the next one follows it.
    eve.age = 27;
    db.user.update(&eve);
    let mut chris = db.user.find(4).execute().unwrap().unwrap();
    for age in [66, 67] {
        chris.age = age;
        db.user.update(&chris);
    }
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!((stored_user(&db, 1).age, stored_user(&db, 2).email, stored_user(&db, 5).age, stored_user(&db, 4).age), (18, None, 27, 67));
}

#[test]
fn a_rollback_does_not_track_a_detached_entity_again() {
    let db = open();
    let mut bob = db.user.find(2).execute().unwrap().unwrap();
    let eve = db.user.find(5).execute().unwrap().unwrap();
    let transaction = db.begin_transaction().unwrap();
    bob.age = 26;
    db.user.update(&bob);
    db.save_changes().unwrap();
    db.user.detach(&bob);
    db.user.detach(&eve);
    let loaded = db.user.find(2).execute().unwrap().unwrap();
    transaction.rollback().unwrap();
    assert_eq!(db.source().tracked_count(), 0, "the age that was loaded last was rolled back");
    db.user.update(&loaded);
    db.save_changes().unwrap();
    assert_eq!(stored_user(&db, 2).age, 26);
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

#[tokio::test]
async fn async_batches_and_transactions_track_like_blocking_ones() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(TABLES).await.unwrap();
    let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let (count, found, _untracked) = conn.batch_async((documents.count(), documents.find(1), documents.as_no_tracking().first())).await.unwrap();
    assert_eq!((count, conn.tracked_count()), (1, 1));
    let mut document = found.unwrap();

    let transaction = conn.begin_transaction_async().await.unwrap();
    document.title = "Review".into();
    documents.update(&document);
    document.title = "Final".into();
    let updated = documents.update(&document);
    assert_eq!(conn.save_changes_async().await.unwrap(), 2);
    updated.assign_row_version(&mut document);
    transaction.rollback_async().await.unwrap();
    documents.update(&document);
    assert_eq!(conn.save_changes_async().await.unwrap(), 1);
    // Dropping a transaction rolls it back on the next use of the connection.
    {
        let _transaction = conn.begin_transaction_async().await.unwrap();
        documents.remove(&document);
        conn.save_changes_async().await.unwrap();
    }
    documents.update(&document);
    assert!(!conn.has_changes(), "the document still is as it was saved");
    let saved = documents.as_no_tracking().find_async(1).await.unwrap().unwrap();
    assert_eq!((saved.title.as_str(), saved.version), ("Final", 2));
}

#[tokio::test]
async fn an_async_save_that_fails_can_be_corrected() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(TABLES).await.unwrap();
    conn.lock().await.unwrap().execute("CREATE UNIQUE INDEX documents_title ON documents (title); INSERT INTO documents VALUES (2, 'Other', 1);").await.unwrap();
    let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let mut document = documents.find_async(1).await.unwrap().unwrap();
    document.title = "Other".into();
    documents.update(&document);
    assert!(conn.save_changes_async().await.is_err());
    document.title = "New".into();
    documents.update(&document);
    assert_eq!(conn.save_changes_async().await.unwrap(), 1);
    // A conflict forgets the row, so that loading it again starts afresh.
    conn.lock().await.unwrap().execute("UPDATE documents SET version = 9, title = 'Theirs' WHERE id = 1").await.unwrap();
    document.title = "Mine".into();
    documents.update(&document);
    assert!(matches!(conn.save_changes_async().await, Err(QueryError::RowNotFound { .. })));
    let mut fresh = documents.find_async(1).await.unwrap().unwrap();
    fresh.title = "Mine".into();
    documents.update(&fresh);
    assert_eq!(conn.save_changes_async().await.unwrap(), 1);
    let saved = documents.as_no_tracking().find_async(1).await.unwrap().unwrap();
    assert_eq!((saved.title.as_str(), saved.version), ("Mine", 10));
}

#[tokio::test]
async fn an_entity_can_change_again_after_a_cancelled_save() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(TABLES).await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut document = documents.find_async(1).await.unwrap().unwrap();
        document.title = "Review".into();
        let updated = documents.update(&document);
        let added = documents.add(&Document { id: 0, title: "New".into(), version: 1 });
        let ended = cancel_after(polls, conn.save_changes_async()).await;
        document.title = "Final".into();
        documents.update(&document);
        conn.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        let saved = query!(documents.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap();
        let saved: Vec<_> = saved.iter().map(|document| (document.id, document.title.as_str(), document.version)).collect();
        assert_eq!(saved, [(1, "Final", 3), (2, "New", 1)], "after {polls} polls");
        assert_eq!((updated.row_version(), added.key()), (Some(2), Some(2)), "after {polls} polls");
        assert!(!conn.has_changes(), "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test]
async fn a_save_whose_transaction_is_dropped_while_it_runs_is_written_again() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(TABLES).await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut document = documents.find_async(1).await.unwrap().unwrap();
        let transaction = conn.begin_transaction_async().await.unwrap();
        document.title = "Review".into();
        documents.update(&document);
        let mut save = std::pin::pin!(conn.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        drop(transaction);
        if !ended {
            assert_eq!(save.await.unwrap(), 1, "after {polls} polls");
        }
        let saved = documents.as_no_tracking().find_async(1).await.unwrap().unwrap();
        assert_eq!(saved.title, "Draft", "the transaction rolled the save back, after {polls} polls");
        documents.update(&document);
        assert_eq!(conn.save_changes_async().await.unwrap(), 1, "after {polls} polls");
        ended
    })
    .await;
}

/// The commit that was cancelled ends, or it gives up, before the connection is used again.
#[tokio::test]
async fn a_save_cancelled_while_it_commits_is_tracked_once_its_outcome_is_known() {
    for gives_up in [false, true] {
        let file = seeded();
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        conn.lock().await.unwrap().execute("PRAGMA busy_timeout = 400").await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut document = documents.find_async(1).await.unwrap().unwrap();
        document.title = "Review".into();
        let updated = documents.update(&document);
        let added = documents.add(&Document { id: 0, title: "New".into(), version: 1 });

        let reader = cancel_commit(&file, conn.save_changes_async()).await;
        // Nobody knows yet whether the changes were written, so they still are pending.
        assert_eq!((conn.pending_changes().len(), added.key()), (2, None));
        document.title = "Final".into();
        documents.update(&document);
        if gives_up {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        drop(reader);

        assert_eq!(conn.save_changes_async().await.unwrap(), 1, "the first save was committed, gives up: {gives_up}");
        assert_eq!((updated.row_version(), added.key()), (Some(2), Some(2)));
        assert!(!conn.has_changes());
        let saved = query!(documents.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap();
        let saved: Vec<_> = saved.iter().map(|document| (document.id, document.title.as_str(), document.version)).collect();
        assert_eq!(saved, [(1, "Final", 3), (2, "New", 1)]);
    }
}

#[tokio::test]
async fn reload_async_changes_everything_or_nothing_when_cancelled() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(TABLES).await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut document = documents.find_async(1).await.unwrap().unwrap();
        document.title = "Mine".into();
        documents.update(&document);
        conn.lock().await.unwrap().execute("UPDATE documents SET title = 'Theirs', version = 5").await.unwrap();
        let mine = document.clone();
        let ended = cancel_after(polls, documents.reload_async(&mut document)).await;
        if ended {
            assert_eq!((document.title.as_str(), document.version, conn.has_changes()), ("Theirs", 5, false));
        } else {
            assert_eq!((&document, conn.pending_changes().len()), (&mine, 1), "after {polls} polls");
        }
        // The connection works on, and the row is found whether the first call was cancelled or not.
        assert!(documents.reload_async(&mut document).await.unwrap(), "after {polls} polls");
        document.title = "Final".into();
        documents.update(&document);
        assert_eq!(conn.save_changes_async().await.unwrap(), 1, "after {polls} polls");
        ended
    })
    .await;
}

/// The entity is detached while a save writes it, at every place where the save waits.
#[tokio::test]
async fn detach_while_a_save_runs_drops_no_change_queued_after_it() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(TABLES).await.unwrap();
        conn.lock().await.unwrap().execute("INSERT INTO documents VALUES (2, 'Second', 1), (3, 'Third', 1)").await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut found = documents.to_list_async().await.unwrap();
        for document in &mut found {
            document.title += " again";
        }
        documents.update_range(&found[..2]);
        let mut save = std::pin::pin!(conn.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        documents.detach(&found[0]);
        documents.update(&found[2]);
        if !ended {
            assert_eq!(save.await.unwrap(), 2, "after {polls} polls");
        }
        assert_eq!(conn.pending_changes().len(), 1, "the change queued last still waits, after {polls} polls");
        assert_eq!(conn.save_changes_async().await.unwrap(), 1, "after {polls} polls");
        let saved = query!(documents.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap();
        let saved: Vec<_> = saved.iter().map(|document| (document.title.as_str(), document.version)).collect();
        assert_eq!(saved, [("Draft again", 2), ("Second again", 2), ("Third again", 2)], "after {polls} polls");
        ended
    })
    .await;
}

/// The save fails on an entity that was detached while it ran: the next save leaves it out.
#[tokio::test]
async fn a_change_detached_while_its_save_fails_is_not_tried_again() {
    at_every_wait(async |polls| {
        let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
        conn.lock().await.unwrap().execute(TABLES).await.unwrap();
        conn.lock().await.unwrap().execute("CREATE UNIQUE INDEX documents_title ON documents (title); INSERT INTO documents VALUES (2, 'Second', 1), (3, 'Third', 1);").await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        let mut found = documents.to_list_async().await.unwrap();
        found[1].title = "Taken".into();
        documents.update(&found[1]);
        found[0].title = "Taken".into();
        documents.update(&found[0]);
        let mut save = std::pin::pin!(conn.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        documents.detach(&found[0]);
        if !ended {
            assert!(save.await.is_err(), "the title is taken, after {polls} polls");
        }
        // The other change is from the failed save, so its next one takes its place. One that was
        // queued since is not, and the next one follows it.
        found[1].title = "New".into();
        documents.update(&found[1]);
        for title in ["Review", "Final"] {
            found[2].title = title.into();
            documents.update(&found[2]);
        }
        assert_eq!(conn.save_changes_async().await.unwrap(), 3, "after {polls} polls");
        let saved = query!(documents.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap();
        let saved: Vec<_> = saved.iter().map(|document| (document.title.as_str(), document.version)).collect();
        assert_eq!(saved, [("Draft", 1), ("New", 2), ("Final", 3)], "after {polls} polls");
        ended
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn reload_async_runs_in_a_spawned_task() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(TABLES).await.unwrap();
    let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn);
    let mut document = Document { id: 1, title: String::new(), version: 0 };
    let task = tokio::spawn(async move { documents.reload_async(&mut document).await.map(|found| (found, document)) });
    assert_eq!(task.await.unwrap().unwrap(), (true, Document { id: 1, title: "Draft".into(), version: 1 }));
}

/// Several contexts add to one title at once, as requests do. Each of them loads the row again on
/// a conflict and makes its change again.
#[tokio::test(flavor = "multi_thread")]
async fn no_write_is_lost_when_conflicts_are_resolved_with_reload() {
    let file = seeded();
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let conn = SharedConnection::connect(&file.url()).await.unwrap();
        let documents: Table<Document, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
        tasks.push(tokio::spawn(async move {
            let mut document = documents.find_async(1).await.unwrap().unwrap();
            for _ in 0..10 {
                document.title.push('+');
                documents.update(&document);
                while let Err(error) = conn.save_changes_async().await {
                    assert!(matches!(error, QueryError::RowNotFound { .. }), "{error}");
                    assert!(documents.reload_async(&mut document).await.unwrap());
                    document.title.push('+');
                    documents.update(&document);
                }
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let db = context(&file);
    assert_eq!(stored_document(&db), Document { id: 1, title: format!("Draft{}", "+".repeat(40)), version: 41 });
}
