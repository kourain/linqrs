//! Savepoints in a transaction, like `CreateSavepoint`, `RollbackToSavepoint` and `ReleaseSavepoint`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite", feature = "db-sqlite-async"))]

mod db_common;
mod query_common;

use std::collections::BTreeMap;

use db_common::{TempFile, at_every_wait, cancel_after};
use linqrs::query;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{DataSource, DbContext, Entity, SharedConnection, Table};

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "items")]
struct Item {
    id: i64,
    name: String,
    #[entity(row_version)]
    version: i64,
}

#[derive(Entity, Debug, Clone)]
#[entity(table = "boxes")]
struct Box {
    id: i64,
    things: Vec<Thing>,
}

#[derive(Entity, Debug, Clone)]
#[entity(table = "things")]
struct Thing {
    id: i64,
    name: String,
    #[entity(foreign_key = Box)]
    box_id: i64,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    item: Table<Item, S>,
    boxes: Table<Box, S>,
    thing: Table<Thing, S>,
}

type Blocking = Db<SharedConnection<rusqlite::Connection>>;

fn open() -> Blocking {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db
}

fn item(name: &str) -> Item {
    Item { id: 0, name: name.into(), version: 1 }
}

fn names(db: &Blocking) -> Vec<String> {
    query!(db.item.order_by(|i| i.id).select(|i| i.name)).to_list().unwrap()
}

/// Adds an item and returns it with its key.
fn add(db: &Blocking, name: &str) -> Item {
    let mut item = item(name);
    let added = db.item.add(&item);
    db.save_changes().unwrap();
    added.assign_key(&mut item);
    item
}

#[test]
fn a_rollback_to_a_savepoint_takes_back_a_part() {
    let db = open();
    let transaction = db.begin_transaction().unwrap();
    let mut a = add(&db, "a");
    transaction.create_savepoint("one").unwrap();
    a.name = "b".into();
    let updated = db.item.update(&a);
    db.save_changes().unwrap();
    updated.assign_row_version(&mut a);
    let new = add(&db, "new");
    assert_eq!(names(&db), ["b", "new"]);
    transaction.rollback_to_savepoint("ONE").unwrap();
    assert_eq!(names(&db), ["a"]);

    // The context knows it, where Entity Framework takes the entity for saved.
    a.version = 1;
    db.item.update(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    db.item.add(&Item { id: 0, ..new });
    db.save_changes().unwrap();
    assert_eq!(names(&db), ["b", "new"]);
    // The savepoint is still there.
    transaction.rollback_to_savepoint("one").unwrap();
    assert_eq!(names(&db), ["a"]);
    // What waits to be saved goes on waiting.
    db.item.add(&item("waits"));
    transaction.rollback_to_savepoint("one").unwrap();
    db.save_changes().unwrap();
    transaction.release_savepoint("one").unwrap();
    assert!(transaction.rollback_to_savepoint("one").unwrap_err().to_string().contains("no such savepoint: one"));
    assert!(transaction.release_savepoint("other").unwrap_err().to_string().contains("no such savepoint: other"));
    transaction.commit().unwrap();
    assert_eq!(names(&db), ["a", "waits"]);
}

#[test]
fn savepoints_are_in_each_other() {
    let db = open();
    let transaction = db.begin_transaction().unwrap();
    transaction.create_savepoint("outer").unwrap();
    add(&db, "1");
    transaction.create_savepoint("inner").unwrap();
    add(&db, "2");
    transaction.rollback_to_savepoint("outer").unwrap();
    assert!(names(&db).is_empty());
    assert!(transaction.rollback_to_savepoint("inner").is_err(), "it went with the outer one");

    // The last one of a name counts, until it is released.
    add(&db, "3");
    transaction.create_savepoint("outer").unwrap();
    add(&db, "4");
    transaction.rollback_to_savepoint("outer").unwrap();
    assert_eq!(names(&db), ["3"]);
    transaction.release_savepoint("outer").unwrap();
    transaction.rollback_to_savepoint("outer").unwrap();
    assert!(names(&db).is_empty());

    // A name is only text.
    for name in ["", "a \"b' c; --", "linqrs_save_changes"] {
        transaction.create_savepoint(name).unwrap();
        add(&db, "x");
        transaction.rollback_to_savepoint(name).unwrap();
    }
    add(&db, "5");
    transaction.commit().unwrap();
    assert_eq!(names(&db), ["5"]);
    // The next transaction has none of them.
    let transaction = db.begin_transaction().unwrap();
    assert!(transaction.rollback_to_savepoint("outer").is_err());
}

#[test]
fn lists_are_saved_again_after_a_rollback() {
    let db = open();
    let mut own = Box { id: 0, things: vec![Thing { id: 0, name: "a".into(), box_id: 0 }] };
    let added = db.boxes.add(&own);
    db.save_changes().unwrap();
    added.assign_key(&mut own);
    let transaction = db.begin_transaction().unwrap();
    transaction.create_savepoint("list").unwrap();
    own.things.clear();
    db.boxes.update(&own);
    db.save_changes().unwrap();
    assert_eq!(db.thing.count().execute().unwrap(), 0);
    transaction.rollback_to_savepoint("list").unwrap();
    let mut own = query!(db.boxes.include(|b| b.things)).first().execute().unwrap();
    assert_eq!(own.things.len(), 1);
    own.things[0].name = "b".into();
    own.things.push(Thing { id: 0, name: "c".into(), box_id: 0 });
    db.boxes.update(&own);
    assert_eq!(db.save_changes().unwrap(), 2);
    transaction.commit().unwrap();
    assert_eq!(query!(db.thing.order_by(|t| t.id).select(|t| t.name)).to_list().unwrap(), ["b", "c"]);
}

/// Random transactions: after every step the database has what a simple model of it has, and an entity is written
/// exactly when it differs from its row.
#[test]
fn the_context_knows_the_rows_after_any_rollback() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % end as u64) as usize
    };
    type Rows = BTreeMap<String, String>;
    #[derive(Entity, Debug, Clone)]
    #[entity(table = "words")]
    struct Word {
        #[entity(key)]
        key: String,
        text: String,
    }
    #[derive(DbContext)]
    struct Words {
        word: Table<Word, SharedConnection<rusqlite::Connection>>,
    }
    for round in 0..300 {
        let db = Words::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
        db.ensure_created().unwrap();
        let mut rows = Rows::new();
        let mut log = String::new();
        for _ in 0..3 {
            let transaction = db.begin_transaction().unwrap();
            let start = rows.clone();
            let mut savepoints: Vec<(String, Rows)> = Vec::new();
            for step in 0..14 {
                let key = ["a", "b", "c"][below(3)].to_owned();
                match below(8) {
                    0 | 1 => {
                        let name = ["x", "y"][below(2)].to_owned();
                        transaction.create_savepoint(&name).unwrap();
                        log += &format!("savepoint {name}, ");
                        savepoints.push((name, rows.clone()));
                    }
                    2 | 3 if !savepoints.is_empty() => {
                        let name = savepoints[below(savepoints.len())].0.clone();
                        let position = savepoints.iter().rposition(|(other, _)| *other == name).unwrap();
                        transaction.rollback_to_savepoint(&name).unwrap();
                        log += &format!("back to {name}, ");
                        savepoints.truncate(position + 1);
                        rows = savepoints[position].1.clone();
                    }
                    4 if !savepoints.is_empty() => {
                        let name = savepoints[below(savepoints.len())].0.clone();
                        savepoints.truncate(savepoints.iter().rposition(|(other, _)| *other == name).unwrap());
                        transaction.release_savepoint(&name).unwrap();
                        log += &format!("release {name}, ");
                    }
                    5 if rows.contains_key(&key) => {
                        db.word.remove(&Word { text: rows[&key].clone(), key: key.clone() });
                        db.save_changes().unwrap();
                        log += &format!("remove {key}, ");
                        rows.remove(&key);
                    }
                    _ => {
                        let word = Word { text: ["1", "2"][below(2)].into(), key: key.clone() };
                        log += &format!("{key} = {}, ", word.text);
                        let is_new = !rows.contains_key(&key);
                        let is_changed = rows.get(&key) != Some(&word.text);
                        if is_new { drop(db.word.add(&word)) } else { drop(db.word.update(&word)) }
                        assert_eq!(db.save_changes().unwrap(), usize::from(is_changed), "{round}, {step}: {log}");
                        rows.insert(key, word.text);
                    }
                }
                let stored: Rows = db.word.as_no_tracking().to_list().unwrap().into_iter().map(|word| (word.key, word.text)).collect();
                assert_eq!(stored, rows, "{round}, {step}: {log}");
            }
            if below(2) == 0 {
                transaction.commit().unwrap();
                log += "commit; ";
            } else {
                drop(transaction);
                rows = start;
                log += "rollback; ";
            }
        }
    }
}

async fn connect(file: &TempFile) -> Db<SharedConnection<SqliteConnection>> {
    let db = Db::new(SharedConnection::connect(&file.url()).await.unwrap());
    db.ensure_created_async().await.unwrap();
    db
}

#[tokio::test]
async fn savepoints_async() {
    let file = TempFile::new("savepoints_async");
    let db = connect(&file).await;
    let transaction = db.begin_transaction_async().await.unwrap();
    db.item.add(&item("a"));
    db.save_changes_async().await.unwrap();
    transaction.create_savepoint_async("one").await.unwrap();
    db.item.add(&item("b"));
    db.save_changes_async().await.unwrap();
    transaction.create_savepoint_async("two").await.unwrap();
    db.item.add(&item("c"));
    db.save_changes_async().await.unwrap();
    transaction.rollback_to_savepoint_async("two").await.unwrap();
    transaction.release_savepoint_async("one").await.unwrap();
    assert!(transaction.rollback_to_savepoint_async("two").await.unwrap_err().to_string().contains("no such savepoint: two"));
    assert!(transaction.release_savepoint_async("one").await.is_err());
    transaction.commit_async().await.unwrap();
    assert_eq!(query!(db.item.order_by(|i| i.id).select(|i| i.name)).to_list_async().await.unwrap(), ["a", "b"]);
}

/// Wherever an operation is cancelled, the context and the database agree on what has become of it.
#[tokio::test]
async fn a_cancelled_operation_is_done_or_not() {
    for operation in ["create", "roll back", "release"] {
        at_every_wait(async |polls| {
            let file = TempFile::new("cancelled_savepoint");
            let db = connect(&file).await;
            let transaction = db.begin_transaction_async().await.unwrap();
            transaction.create_savepoint_async("x").await.unwrap();
            let mut a = item("a");
            let added = db.item.add(&a);
            db.save_changes_async().await.unwrap();
            added.assign_key(&mut a);
            if operation != "create" {
                transaction.create_savepoint_async("x").await.unwrap();
            }
            a.name = "b".into();
            let updated = db.item.update(&a);
            db.save_changes_async().await.unwrap();
            updated.assign_row_version(&mut a);
            let ended = match operation {
                "create" => cancel_after(polls, transaction.create_savepoint_async("x")).await,
                "roll back" => cancel_after(polls, transaction.rollback_to_savepoint_async("x")).await,
                _ => cancel_after(polls, transaction.release_savepoint_async("x")).await,
            };
            let stored = db.item.as_no_tracking().first_or_default_async().await.unwrap().unwrap();
            // An update that the context thinks unneeded has to be so.
            a.version = stored.version;
            db.item.update(&a);
            db.save_changes_async().await.unwrap();
            let now = db.item.as_no_tracking().first_or_default_async().await.unwrap().unwrap();
            assert_eq!(now.name, "b", "{operation} after {polls} polls: {stored:?}");
            // One that was cancelled is none, so this is the first one, before the item.
            if operation == "create" && !ended {
                transaction.rollback_to_savepoint_async("x").await.unwrap();
                assert_eq!(db.item.count_async().await.unwrap(), 0, "after {polls} polls");
            }
            transaction.commit_async().await.unwrap();
            ended
        })
        .await;
    }
}

/// A save that was cancelled before the rollback is taken back, and its changes go on waiting.
#[tokio::test]
async fn a_cancelled_save_waits_after_the_rollback() {
    at_every_wait(async |polls| {
        let file = TempFile::new("cancelled_save_and_savepoint");
        let db = connect(&file).await;
        let transaction = db.begin_transaction_async().await.unwrap();
        transaction.create_savepoint_async("x").await.unwrap();
        db.item.add(&item("a"));
        let ended = cancel_after(polls, db.save_changes_async()).await;
        transaction.rollback_to_savepoint_async("x").await.unwrap();
        assert_eq!(db.item.count_async().await.unwrap(), 0, "after {polls} polls");
        assert_eq!(db.save_changes_async().await.unwrap(), usize::from(!ended), "after {polls} polls");
        transaction.commit_async().await.unwrap();
        assert_eq!(db.item.count_async().await.unwrap(), usize::from(!ended), "after {polls} polls");
        ended
    })
    .await;
}
