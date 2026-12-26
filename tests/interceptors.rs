//! What a program sees of the statements and saves of a connection, like interceptors and `LogTo`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use linqrs::query;
use linqrs::query::{Change, DataSource, DbContext, Entity, EntityState, Interceptor, QueryError, SharedConnection, SqlQuery, Table};
use linqrs::sql;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    changed_at: i64,
    is_deleted: bool,
}

/// An entity whose key the program sets.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "words")]
struct Word {
    #[entity(key)]
    text: String,
    meaning: String,
    changed_at: i64,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    post: Table<Post, S>,
    word: Table<Word, S>,
}

type Blocking = Db<SharedConnection<rusqlite::Connection>>;

fn open() -> Blocking {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db
}

fn post(title: &str) -> Post {
    Post { id: 0, title: title.into(), changed_at: 0, is_deleted: false }
}

type Lines = Arc<Mutex<Vec<String>>>;

/// The lines so far, without the time that a statement took.
fn take(lines: &Lines) -> Vec<String> {
    let lines = std::mem::take(&mut *lines.lock().unwrap());
    lines.into_iter().map(|line| match (line.find('('), line.find(") ")) {
        (Some(start), Some(end)) => format!("{}{}", &line[..start], &line[end + 2..]),
        _ => line,
    }).collect()
}

/// Sets the time of a change and keeps deleted posts.
struct Audit(Mutex<i64>);

impl Interceptor for Audit {
    fn saving_changes(&self, changes: &mut [Change]) -> Result<(), QueryError> {
        let mut time = self.0.lock().unwrap();
        *time += 1;
        for change in changes {
            if change.state() == EntityState::Deleted && change.table() == "posts" {
                change.update_instead("is_deleted", true);
            } else if change.state() != EntityState::Deleted {
                assert!(change.set("changed_at", *time));
                assert!(!change.set("missing", 1i64) && !change.set("text", "x"));
            }
        }
        Ok(())
    }
}

#[test]
fn log_to_writes_each_statement() {
    let db = open();
    let lines = Lines::default();
    let to = Arc::clone(&lines);
    db.source().log_to(move |line| to.lock().unwrap().push(line.to_owned()));
    db.post.add(&post("secret"));
    db.save_changes().unwrap();
    query!(db.post.where_(|p| p.title == "secret")).to_list().unwrap();
    db.execute_sql(sql!("DELETE FROM posts")).unwrap();
    assert!(db.execute_sql(sql!("DELETE FROM missing")).is_err());
    db.source().batch((db.post.count(), db.post.any())).unwrap();
    assert_eq!(
        take(&lines),
        [
            r#"Executed [?, ?, ?] INSERT INTO "posts" ("title", "changed_at", "is_deleted") VALUES (?, ?, ?) RETURNING "id""#,
            r#"Executed [?] SELECT "id", "title", "changed_at", "is_deleted" FROM "posts" WHERE "title" = ?"#,
            "Executed [] DELETE FROM posts",
            "Failed [] DELETE FROM missing: database error: no such table: missing",
            r#"Executed [] SELECT COUNT(*) FROM "posts""#,
            r#"Executed [] SELECT EXISTS (SELECT "id", "title", "changed_at", "is_deleted" FROM "posts")"#,
        ]
    );
    let to = Arc::clone(&lines);
    let db = open();
    db.source().log_to_with_values(move |line| to.lock().unwrap().push(line.to_owned()));
    query!(db.post.where_(|p| p.title == "secret")).count().execute().unwrap();
    assert!(take(&lines)[0].contains(r#"[Text("secret")]"#));
}

#[test]
fn an_interceptor_changes_what_is_saved() {
    let db = open();
    db.source().add_interceptor(Audit(Mutex::new(0)));
    let mut first = post("a");
    let added = db.post.add(&first);
    db.save_changes().unwrap();
    added.assign_key(&mut first);
    assert_eq!(first.changed_at, 0, "the entity does not get it");
    let stored = |db: &Blocking| db.post.as_no_tracking().first().execute().unwrap();
    assert_eq!(stored(&db).changed_at, 1);
    // What the entity still has is no change.
    db.post.update(&first);
    assert_eq!(db.save_changes().unwrap(), 0);
    first.title = "b".into();
    db.post.update(&first);
    assert_eq!(db.source().pending_changes()[0].value("changed_at"), None);
    db.save_changes().unwrap();
    assert_eq!((stored(&db).title.as_str(), stored(&db).changed_at), ("b", 2));
    db.post.update(&first);
    assert_eq!(db.save_changes().unwrap(), 0);
    // Also after a query has returned the row.
    let loaded = db.post.first().execute().unwrap();
    assert_eq!(loaded.changed_at, 2);
    db.post.update(&first);
    db.post.update(&loaded);
    assert_eq!(db.save_changes().unwrap(), 0);
    for title in ["c", "d", "e"] {
        first.title = title.into();
        db.post.update(&first);
        assert_eq!(db.save_changes().unwrap(), 1);
        db.post.update(&first);
        assert_eq!(db.save_changes().unwrap(), 0, "{title}");
    }

    db.post.remove(&first);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert!(stored(&db).is_deleted);

    let mut word = Word { text: "a".into(), meaning: "?".into(), changed_at: 0 };
    db.word.add(&word);
    db.save_changes().unwrap();
    db.word.to_list().unwrap();
    word.meaning = "!".into();
    db.word.update(&word);
    assert_eq!(db.save_changes().unwrap(), 1);
    let found = db.word.as_no_tracking().first().execute().unwrap();
    assert_eq!((found.meaning.as_str(), found.changed_at), ("!", 8));
}

#[test]
fn an_interceptor_refuses_a_save_or_a_statement() {
    #[derive(Default, Clone)]
    struct Guard(Lines);

    impl Interceptor for Guard {
        fn executing(&self, command: &mut SqlQuery) -> Result<(), QueryError> {
            if command.sql.starts_with("DROP") {
                return Err(QueryError::database("no drops"));
            }
            command.sql.push_str(" /* app */");
            Ok(())
        }

        fn executed(&self, command: &SqlQuery, _: Duration, _: Option<&QueryError>) {
            self.0.lock().unwrap().push(command.sql.clone());
        }

        fn saving_changes(&self, changes: &mut [Change]) -> Result<(), QueryError> {
            let is_bad = |change: &Change| change.value("title") == Some(&linqrs::query::Value::Text("bad".into()));
            if changes.iter().any(is_bad) { Err(QueryError::database("bad title")) } else { Ok(()) }
        }

        fn saved_changes(&self, rows: usize) {
            self.0.lock().unwrap().push(format!("saved {rows}"));
        }

        fn save_changes_failed(&self, error: &QueryError) {
            self.0.lock().unwrap().push(format!("failed: {error}"));
        }
    }

    let db = open();
    let guard = Guard::default();
    db.source().add_interceptor(guard.clone());
    let mut bad = post("bad");
    bad.id = db.post.add(&bad).temporary_key();
    assert!(db.save_changes().is_err());
    assert!(db.source().has_changes(), "the change goes on waiting");
    bad.title = "good".into();
    db.post.update(&bad);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert!(db.execute_sql(sql!("DROP TABLE posts")).unwrap_err().to_string().contains("no drops"));
    assert_eq!(db.post.count().execute().unwrap(), 1);
    let lines = guard.0.lock().unwrap();
    assert_eq!(lines[0], "failed: database error: bad title");
    assert!(lines[1].ends_with("RETURNING \"id\" /* app */"));
    assert_eq!(lines[2..], ["saved 1", "SELECT COUNT(*) FROM \"posts\" /* app */"]);
}

#[cfg(feature = "db-sqlite-async")]
#[tokio::test]
async fn interceptors_async() {
    use linqrs::query::sqlx::SqliteConnection;

    let db: Db<SharedConnection<SqliteConnection>> = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    let lines = Lines::default();
    let to = Arc::clone(&lines);
    db.source().log_to(move |line| to.lock().unwrap().push(line.to_owned()));
    db.source().add_interceptor(Audit(Mutex::new(6)));
    let first = post("a");
    db.post.add(&first);
    db.save_changes_async().await.unwrap();
    let found = db.post.first_async().await.unwrap();
    assert_eq!(found.changed_at, 7);
    db.post.remove(&found);
    db.save_changes_async().await.unwrap();
    let left = {
        use futures_util::StreamExt as _;
        let mut rows = std::pin::pin!(db.post.as_stream());
        rows.next().await.unwrap().unwrap()
    };
    assert!(left.is_deleted);
    let lines = take(&lines);
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[2].starts_with("Executed [?, ?] UPDATE \"posts\" SET \"is_deleted\" = ? WHERE \"id\" = ?") && lines[3].starts_with("Executed [] SELECT"), "{lines:?}");
}
