mod query_common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use linqrs::query;
use linqrs::query::{Entity, Queryable, Scalar, SqlQuery, Sqlite, Value};
use query_common::User;
use rusqlite::types::{FromSql, Value as SqliteValue};
use rusqlite::{Connection, Row, params_from_iter};

const SCHEMA: &str = "
    CREATE TABLE users (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        age INTEGER NOT NULL,
        email TEXT
    );
    INSERT INTO users (id, name, age, email) VALUES
        (1, 'Anna', 17, 'anna@example.com'),
        (2, 'Bob', 25, NULL),
        (3, 'Alice', 34, 'alice@example.com'),
        (4, 'al_x', 40, NULL),
        (5, 'Chris', 65, 'chris@example.com'),
        (6, 'Dana', 70, NULL),
        (7, 'Eve', 25, 'eve@example.com');
";

/// A SQLite database file in the temp directory, seeded with `SCHEMA` and deleted on drop.
struct TestDb {
    path: PathBuf,
    connection: Option<Connection>,
}

impl TestDb {
    fn create() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("linq_query_{}_{}.db", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        remove_database_files(&path);
        let connection = Connection::open(&path).expect("open sqlite database");
        connection.execute_batch(SCHEMA).expect("seed sqlite database");
        Self { path, connection: Some(connection) }
    }

    fn connection(&self) -> &Connection {
        self.connection.as_ref().expect("open connection")
    }

    fn fetch<T>(&self, (sql, params): (String, Vec<SqliteValue>), mut map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>) -> Vec<T> {
        let mut statement = self.connection().prepare(&sql).unwrap_or_else(|error| panic!("{error}: {sql}"));
        let rows = statement.query_map(params_from_iter(params), |row| map(row)).unwrap_or_else(|error| panic!("{error}: {sql}"));
        rows.collect::<rusqlite::Result<Vec<T>>>().unwrap_or_else(|error| panic!("{error}: {sql}"))
    }

    fn column<T: FromSql>(&self, query: &impl Render, backend: Backend) -> Vec<T> {
        self.fetch(query.render(backend), |row| row.get(0))
    }

    fn scalar<T: FromSql>(&self, query: &impl Render, backend: Backend) -> T {
        let mut values = self.column(query, backend);
        assert_eq!(values.len(), 1, "{backend:?} scalar query returned {} rows", values.len());
        values.remove(0)
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        drop(self.connection.take());
        remove_database_files(&self.path);
    }
}

fn remove_database_files(path: &Path) {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        let _ = std::fs::remove_file(file);
    }
}

#[derive(Debug, Clone, Copy)]
enum Backend {
    BuiltIn,
    #[cfg(feature = "sea-query")]
    SeaQuery,
}

const BACKENDS: &[Backend] = &[
    Backend::BuiltIn,
    #[cfg(feature = "sea-query")]
    Backend::SeaQuery,
];

fn builtin_params(query: SqlQuery) -> (String, Vec<SqliteValue>) {
    let params = query
        .params
        .into_iter()
        .map(|value| match value {
            Value::Null => SqliteValue::Null,
            Value::Bool(value) => SqliteValue::Integer(i64::from(value)),
            Value::Int(value) => SqliteValue::Integer(value),
            Value::Float(value) => SqliteValue::Real(value),
            Value::Text(value) => SqliteValue::Text(value),
        })
        .collect();
    (query.sql, params)
}

#[cfg(feature = "sea-query")]
fn sea_params(statement: sea_query::SelectStatement) -> (String, Vec<SqliteValue>) {
    use sea_query::Value as Sea;
    let (sql, values) = statement.build(sea_query::SqliteQueryBuilder);
    let params = values
        .0
        .into_iter()
        .map(|value| match value {
            Sea::Bool(Some(value)) => SqliteValue::Integer(i64::from(value)),
            Sea::BigInt(Some(value)) => SqliteValue::Integer(value),
            Sea::BigUnsigned(Some(value)) => SqliteValue::Integer(i64::try_from(value).expect("limit fits i64")),
            Sea::Double(Some(value)) => SqliteValue::Real(value),
            Sea::String(Some(value)) => SqliteValue::Text(value),
            other => panic!("unexpected parameter {other:?}"),
        })
        .collect();
    (sql, params)
}

trait Render {
    fn render(&self, backend: Backend) -> (String, Vec<SqliteValue>);
}

impl<R, O> Render for Queryable<User, R, O> {
    fn render(&self, backend: Backend) -> (String, Vec<SqliteValue>) {
        match backend {
            Backend::BuiltIn => builtin_params(self.to_sql(&Sqlite)),
            #[cfg(feature = "sea-query")]
            Backend::SeaQuery => sea_params(self.translate(&linqrs::query::SeaQuery)),
        }
    }
}

impl<T> Render for Scalar<T> {
    fn render(&self, backend: Backend) -> (String, Vec<SqliteValue>) {
        match backend {
            Backend::BuiltIn => builtin_params(self.to_sql(&Sqlite)),
            #[cfg(feature = "sea-query")]
            Backend::SeaQuery => sea_params(self.translate(&linqrs::query::SeaQuery)),
        }
    }
}

#[test]
fn database_file_is_created_and_removed() {
    let db = TestDb::create();
    let path = db.path.clone();
    assert!(path.exists());
    drop(db);
    assert!(!path.exists());
}

#[test]
fn filter_and_multi_key_ordering() {
    let db = TestDb::create();
    let min_age = 25;
    let query = query!(User::query().where_(|u| u.age >= min_age).order_by_descending(|u| u.age).then_by(|u| u.name).select(|u| u.name));
    for &backend in BACKENDS {
        let names: Vec<String> = db.column(&query, backend);
        assert_eq!(names, ["Dana", "Chris", "al_x", "Alice", "Bob", "Eve"], "{backend:?}");
    }
}

#[test]
fn like_escapes_wildcards() {
    let db = TestDb::create();
    let query = query!(User::query().where_(|u| u.name.starts_with("al_")).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&query, backend), [4], "{backend:?}");
    }
}

#[test]
fn like_follows_sqlite_case_rules() {
    let db = TestDb::create();
    let query = query!(User::query().where_(|u| u.name.starts_with("a")).order_by(|u| u.id).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&query, backend), [1, 3, 4], "{backend:?} default LIKE is case-insensitive");
    }
    db.connection().execute_batch("PRAGMA case_sensitive_like = ON;").unwrap();
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&query, backend), [4], "{backend:?} case-sensitive LIKE");
    }
}

#[test]
fn in_list_and_null_checks() {
    let db = TestDb::create();
    let ids = [1i64, 2, 4];
    let query = query!(User::query().where_(|u| ids.contains(&u.id) && u.email.is_none()).order_by(|u| u.id).select(|u| u.id));
    let without_email = query!(User::query().where_(|u| u.email == None).order_by(|u| u.id).select(|u| u.id));
    let none: [i64; 0] = [];
    let empty = query!(User::query().where_(|u| none.contains(&u.id)).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&query, backend), [2, 4], "{backend:?}");
        assert_eq!(db.column::<i64>(&without_email, backend), [2, 4, 6], "{backend:?}");
        assert!(db.column::<i64>(&empty, backend).is_empty(), "{backend:?}");
    }
}

#[test]
fn string_functions_and_column_patterns() {
    let db = TestDb::create();
    let lower = query!(User::query().where_(|u| u.name.to_lowercase().contains("li")).select(|u| u.name));
    let long = query!(User::query().where_(|u| u.name.len() > 4).order_by(|u| u.id).select(|u| u.name));
    let self_prefix = query!(User::query().where_(|u| u.name.starts_with(u.name) && u.name.ends_with(u.name)).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(db.column::<String>(&lower, backend), ["Alice"], "{backend:?}");
        assert_eq!(db.column::<String>(&long, backend), ["Alice", "Chris"], "{backend:?}");
        assert_eq!(db.column::<i64>(&self_prefix, backend).len(), 7, "{backend:?}");
    }
}

#[test]
fn arithmetic_and_negation() {
    let db = TestDb::create();
    let older = query!(User::query().where_(|u| u.age + 5 > 70).select(|u| u.name));
    let negated = query!(User::query().where_(|u| -u.age < -60).order_by(|u| u.id).select(|u| u.name));
    for &backend in BACKENDS {
        assert_eq!(db.column::<String>(&older, backend), ["Dana"], "{backend:?}");
        assert_eq!(db.column::<String>(&negated, backend), ["Chris", "Dana"], "{backend:?}");
    }
}

#[test]
fn projection_and_paging() {
    let db = TestDb::create();
    let page = query!(User::query().order_by(|u| u.id).select(|u| (u.id, u.name)).skip(2).take(3));
    let tail = query!(User::query().order_by(|u| u.id).select(|u| u.id).skip(5));
    for &backend in BACKENDS {
        let rows = db.fetch(page.render(backend), |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)));
        assert_eq!(rows, [(3, "Alice".to_owned()), (4, "al_x".to_owned()), (5, "Chris".to_owned())], "{backend:?}");
        assert_eq!(db.column::<i64>(&tail, backend), [6, 7], "{backend:?}");
    }
}

#[test]
fn filtering_after_paging_uses_the_page() {
    let db = TestDb::create();
    let query = query!(User::query().order_by(|u| u.age).then_by(|u| u.id).take(3).where_(|u| u.name != "Bob"));
    for &backend in BACKENDS {
        let mut ids: Vec<i64> = db.column(&query, backend);
        ids.sort_unstable();
        assert_eq!(ids, [1, 7], "{backend:?}");
    }
}

#[test]
fn distinct_values() {
    let db = TestDb::create();
    let query = query!(User::query().select(|u| u.age).distinct().order_by(|u| u.age));
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&query, backend), [17, 25, 34, 40, 65, 70], "{backend:?}");
    }
}

#[test]
fn count_and_any() {
    let db = TestDb::create();
    let over_thirty = query!(User::query().where_(|u| u.age > 30)).count();
    let first_three = User::query().take(3).count();
    let missing = query!(User::query().where_(|u| u.name == "Zed")).any();
    let present = query!(User::query().where_(|u| u.name == "Eve")).any();
    for &backend in BACKENDS {
        assert_eq!(db.scalar::<i64>(&over_thirty, backend), 4, "{backend:?}");
        assert_eq!(db.scalar::<i64>(&first_three, backend), 3, "{backend:?}");
        assert!(!db.scalar::<bool>(&missing, backend), "{backend:?}");
        assert!(db.scalar::<bool>(&present, backend), "{backend:?}");
    }
}

#[test]
fn full_rows_load_every_column() {
    let db = TestDb::create();
    let query = query!(User::query().where_(|u| u.id == 3));
    for &backend in BACKENDS {
        let users = db.fetch(query.render(backend), |row| {
            Ok(User {
                id: row.get(0)?,
                name: row.get(1)?,
                age: row.get(2)?,
                email: row.get(3)?,
            })
        });
        assert_eq!(users.len(), 1, "{backend:?}");
        assert_eq!(
            (users[0].id, users[0].name.as_str(), users[0].age, users[0].email.as_deref()),
            (3, "Alice", 34, Some("alice@example.com"))
        );
    }
}
