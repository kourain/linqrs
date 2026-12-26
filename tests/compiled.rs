//! Queries that are translated once, like `EF.CompileQuery`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use std::sync::{Arc, LazyLock, Mutex};

use linqrs::query;
use linqrs::query::{CompiledQuery, DataSource, DbContext, Entity, Param, SharedConnection, Table};

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "users")]
struct User {
    id: i64,
    name: String,
    age: i32,
    email: Option<String>,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    user: Table<User, S>,
}

type Older = CompiledQuery<(i32, String), User>;

static OLDER: LazyLock<Older> = LazyLock::new(|| CompiledQuery::new(|(age, name): (Param<i32>, Param<String>)| query!(User::query().where_(|u| u.age > age && u.name != name && u.age < 100).order_by(|u| u.id))));

fn users() -> [User; 3] {
    [("Ann", 20), ("Bob", 30), ("Cid", 40)].map(|(name, age)| User { id: 0, name: name.into(), age, email: None })
}

fn names(users: &[User]) -> Vec<&str> {
    users.iter().map(|user| user.name.as_str()).collect()
}

#[test]
fn each_run_has_its_own_values() {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.user.add_range(&users());
    db.save_changes().unwrap();
    db.source().discard_changes();
    let lines = Arc::new(Mutex::new(Vec::new()));
    let to = Arc::clone(&lines);
    db.source().log_to_with_values(move |line| to.lock().unwrap().push(line.to_owned()));
    let mut found = OLDER.to_list(&db, (20, "Cid".into())).unwrap();
    assert_eq!(names(&found), ["Bob"]);
    assert_eq!(names(&OLDER.to_list(&db, (10, "x".into())).unwrap()), ["Ann", "Bob", "Cid"]);
    assert!(lines.lock().unwrap()[0].contains(r#"[Int(20), Text("Cid"), Int(100)] SELECT "id", "name", "age", "email" FROM "users" WHERE "age" > ? AND "name" <> ? AND "age" < ? ORDER BY "id""#));
    // The entities are tracked, so only the change is written.
    found[0].age = 31;
    db.user.update(&found[0]);
    assert_eq!(db.source().pending_changes()[0].value("name"), None);

    // One parameter in several places, a value of a row, and a search in a text.
    let adults = CompiledQuery::<(String,), (i64, String)>::new(|(part,)| query!(User::query().where_(|u| u.name.contains(part) || u.email == Some(part)).select(|u| (u.id, u.name))));
    assert_eq!(adults.first_or_default(&db, ("o".into(),)).unwrap(), Some((2, "Bob".into())));
    assert_eq!(adults.first_or_default(&db, ("%".into(),)).unwrap(), None);
    let count = db.source().tracked_count();
    let untracked = CompiledQuery::<(), User>::new(|()| User::query().as_no_tracking());
    assert_eq!(untracked.to_list(&db, ()).unwrap().len(), 3);
    assert_eq!(db.source().tracked_count(), count);
}

#[test]
#[should_panic(expected = "a parameter of a compiled query is a whole value")]
fn a_parameter_in_a_pattern_is_refused() {
    let _ = CompiledQuery::<(String,), User>::new(|(part,)| {
        let part = linqrs::query::SqlValue::<String>::to_value(&part);
        let linqrs::query::Value::Text(part) = part else { unreachable!() };
        let pattern = format!("%{part}");
        query!(User::query().where_(|u| linqrs::query::functions::like(u.name, pattern.clone())))
    });
}

#[cfg(feature = "db-sqlite-async")]
#[tokio::test]
async fn compiled_async() {
    use linqrs::query::sqlx::{SqliteConnection, SqlitePool, sqlite::SqlitePoolOptions};

    let db: Db<SharedConnection<SqliteConnection>> = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.user.add_range(&users());
    db.save_changes_async().await.unwrap();
    assert_eq!(names(&OLDER.to_list_async(&db, (25, "x".into())).await.unwrap()), ["Bob", "Cid"]);
    // One query for contexts of any kind.
    let pool: SqlitePool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    let db = Db::new(pool);
    db.ensure_created_async().await.unwrap();
    assert_eq!(OLDER.first_or_default_async(&db, (0, "x".into())).await.unwrap(), None);
}
