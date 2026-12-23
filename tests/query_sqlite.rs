mod query_common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use linqrs::query;
use linqrs::query::{Entity, QuerySource, Queryable, Scalar, SqlQuery, Sqlite, Value, functions};
use query_common::{Order, User};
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
    CREATE TABLE orders (
        id INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL,
        total REAL NOT NULL
    );
    INSERT INTO orders (id, user_id, total) VALUES
        (1, 1, 10.5),
        (2, 1, 4.5),
        (3, 3, 20.0),
        (4, 5, 7.0),
        (5, 9, 3.0);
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
            Value::Blob(value) => SqliteValue::Blob(value),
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

impl<E: QuerySource, R, O> Render for Queryable<E, R, O> {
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
fn contains_tells_letter_cases_apart() {
    let db = TestDb::create();
    let ids = |found: Queryable<User>, backend| db.column::<i64>(&query!(found.order_by(|u| u.id).select(|u| u.id)), backend);
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains("a"))), Backend::BuiltIn), [1, 4, 6]);
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains("A"))), Backend::BuiltIn), [1, 3]);
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains("l_") || u.name.contains("%"))), Backend::BuiltIn), [4]);
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains(""))), Backend::BuiltIn).len(), 7);
    // `SeaQuery` does not know the database yet, so `LIKE` decides.
    #[cfg(feature = "sea-query")]
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains("A"))), Backend::SeaQuery), [1, 3, 4, 6]);
}

#[test]
fn a_column_to_look_for_has_no_wildcards() {
    let db = TestDb::create();
    db.connection().execute_batch(r"UPDATE users SET email = CASE id WHEN 1 THEN '%' WHEN 2 THEN 'Bo' WHEN 3 THEN 'al' WHEN 4 THEN 'l_x' WHEN 5 THEN '' WHEN 6 THEN '_ana' ELSE 'Eve?' END;").unwrap();
    let ids = |found: Queryable<User>, backend| db.column::<i64>(&query!(found.order_by(|u| u.id).select(|u| u.id)), backend);
    for &backend in BACKENDS {
        assert_eq!(ids(query!(User::query().where_(|u| u.name.starts_with(u.email.unwrap_or("x")))), backend), [2, 5], "{backend:?}");
        assert_eq!(ids(query!(User::query().where_(|u| u.name.ends_with(u.email.unwrap_or("x")))), backend), [4, 5], "{backend:?}");
        assert_eq!(ids(query!(User::query().where_(|u| !u.name.starts_with(u.email.unwrap_or("x")) && u.id < 4)), backend), [1, 3], "{backend:?}");
    }
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains(u.email.unwrap_or("x")))), Backend::BuiltIn), [2, 4, 5]);
    // Its `LIKE` takes the `al` of `Alice` for the same.
    #[cfg(feature = "sea-query")]
    assert_eq!(ids(query!(User::query().where_(|u| u.name.contains(u.email.unwrap_or("x")))), Backend::SeaQuery), [2, 3, 4, 5]);
}

#[test]
fn plus_joins_texts() {
    let db = TestDb::create();
    let greeting = "Hi ";
    let greetings = query!(User::query().where_(|u| u.id < 3).order_by(|u| u.id).select(|u| greeting + u.name + "!"));
    let addresses = query!(User::query().where_(|u| u.id < 3).order_by(|u| u.id).select(|u| Some(u.name + ": ") + u.email));
    let found = query!(User::query().where_(|u| u.name + "@example.com" == "Anna@example.com").select(|u| u.id));
    let within = query!(User::query().where_(|u| ("_" + u.name + "_").contains("_" + u.name) && (u.name + "x").len() == 4).order_by(|u| u.id).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(db.column::<String>(&greetings, backend), ["Hi Anna!", "Hi Bob!"], "{backend:?}");
        assert_eq!(db.column::<String>(&addresses, backend), ["Anna: anna@example.com", "Bob: "], "{backend:?}");
        assert_eq!(db.column::<i64>(&found, backend), [1], "{backend:?}");
        assert_eq!(db.column::<i64>(&within, backend), [2, 7], "{backend:?}");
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

fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort();
    values
}

#[test]
fn element_operators() {
    let db = TestDb::create();
    let youngest = query!(User::query().order_by(|u| u.age).select(|u| u.id)).first();
    let only_eve = query!(User::query().where_(|u| u.name == "Eve").select(|u| u.id)).single();
    let any_two = query!(User::query().select(|u| u.id)).single_or_default();
    let third = query!(User::query().order_by(|u| u.id).select(|u| u.id)).element_at(2);
    let last = query!(User::query().order_by(|u| u.age).then_by(|u| u.id).select(|u| u.id)).last();
    let min_by = query!(User::query().select(|u| u.id).min_by(|u| u.age));
    let max_by = query!(User::query().select(|u| u.id).max_by(|u| u.age));
    for &backend in BACKENDS {
        assert_eq!(db.column::<i64>(&youngest, backend), [1], "{backend:?}");
        assert_eq!(db.column::<i64>(&only_eve, backend), [7], "{backend:?}");
        assert_eq!(db.column::<i64>(&any_two, backend).len(), 2, "{backend:?} single reads two rows to detect a second");
        assert_eq!(db.column::<i64>(&third, backend), [3], "{backend:?}");
        assert_eq!(db.column::<i64>(&last, backend), [6], "{backend:?}");
        assert_eq!(db.column::<i64>(&min_by, backend), [1], "{backend:?}");
        assert_eq!(db.column::<i64>(&max_by, backend), [6], "{backend:?}");
    }
}

#[test]
fn aggregates_and_quantifiers() {
    let db = TestDb::create();
    let total_age = query!(User::query().sum(|u| u.age));
    let empty_sum = query!(User::query().where_(|u| u.age > 100).sum(|u| u.age));
    let min_name = query!(User::query().min(|u| u.name));
    let max_age = query!(User::query().max(|u| u.age));
    let average = query!(User::query().average(|u| u.age));
    let empty_average = query!(User::query().where_(|u| u.age > 100).average(|u| u.age));
    let count = User::query().long_count();
    let all_seventeen = query!(User::query().all(|u| u.age >= 17));
    let all_adults = query!(User::query().all(|u| u.age >= 18));
    let has_eve = query!(User::query().select(|u| u.name)).contains("Eve");
    let has_zed = query!(User::query().select(|u| u.name)).contains("Zed");
    for &backend in BACKENDS {
        assert_eq!(db.scalar::<i64>(&total_age, backend), 276, "{backend:?}");
        assert_eq!(db.scalar::<i64>(&empty_sum, backend), 0, "{backend:?}");
        assert_eq!(db.scalar::<String>(&min_name, backend), "Alice", "{backend:?}");
        assert_eq!(db.scalar::<i64>(&max_age, backend), 70, "{backend:?}");
        assert!((db.scalar::<f64>(&average, backend) - 276.0 / 7.0).abs() < 1e-9, "{backend:?}");
        assert_eq!(db.scalar::<Option<f64>>(&empty_average, backend), None, "{backend:?}");
        assert_eq!(db.scalar::<i64>(&count, backend), 7, "{backend:?}");
        assert!(db.scalar::<bool>(&all_seventeen, backend), "{backend:?}");
        assert!(!db.scalar::<bool>(&all_adults, backend), "{backend:?}");
        assert!(db.scalar::<bool>(&has_eve, backend), "{backend:?}");
        assert!(!db.scalar::<bool>(&has_zed, backend), "{backend:?}");
    }
}

#[test]
fn set_operations() {
    let db = TestDb::create();
    let union = query!(User::query().where_(|u| u.age < 20).select(|u| u.id).union(User::query().where_(|u| u.age > 60).select(|u| u.id)));
    let concat = query!(User::query().where_(|u| u.age == 25).select(|u| u.name).concat(User::query().where_(|u| u.age == 25).select(|u| u.name)));
    let intersect = query!(User::query().where_(|u| u.age > 30).select(|u| u.id).intersect(User::query().where_(|u| u.age < 50).select(|u| u.id)));
    let except = query!(User::query().select(|u| u.id).except(User::query().where_(|u| u.age > 30).select(|u| u.id)));
    let paged = query!(User::query().order_by(|u| u.id).take(2).select(|u| u.id).concat(User::query().where_(|u| u.id == 7).select(|u| u.id)));
    let filtered = query!(User::query().union(User::query()).where_(|u| u.age > 60).select(|u| u.id));
    for &backend in BACKENDS {
        assert_eq!(sorted(db.column::<i64>(&union, backend)), [1, 5, 6], "{backend:?}");
        assert_eq!(sorted(db.column::<String>(&concat, backend)), ["Bob", "Bob", "Eve", "Eve"], "{backend:?}");
        assert_eq!(sorted(db.column::<i64>(&intersect, backend)), [3, 4], "{backend:?}");
        assert_eq!(sorted(db.column::<i64>(&except, backend)), [1, 2, 7], "{backend:?}");
        assert_eq!(sorted(db.column::<i64>(&paged, backend)), [1, 2, 7], "{backend:?}");
        assert_eq!(sorted(db.column::<i64>(&filtered, backend)), [5, 6], "{backend:?}");
    }
}

#[test]
fn grouping() {
    let db = TestDb::create();
    let shared_ages = query!(User::query()
        .group_by(|u| u.age)
        .where_(|g| g.count() > 1)
        .select(|g| (g.key(), g.count(), g.min(|u| u.name))));
    let by_size = query!(User::query().group_by(|u| u.age).order_by_descending(|g| g.count()).then_by(|g| g.key()).select(|g| g.key()));
    let group_count = query!(User::query().group_by(|u| u.age)).count();
    let by_email = query!(User::query().group_by(|u| u.email.is_some()).order_by(|g| g.key()).select(|g| (g.key(), g.sum(|u| u.age))));
    for &backend in BACKENDS {
        let rows = db.fetch(shared_ages.render(backend), |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)));
        assert_eq!(rows, [(25, 2, "Bob".to_owned())], "{backend:?}");
        assert_eq!(db.column::<i64>(&by_size, backend), [25, 17, 34, 40, 65, 70], "{backend:?}");
        assert_eq!(db.scalar::<i64>(&group_count, backend), 6, "{backend:?}");
        let rows = db.fetch(by_email.render(backend), |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)));
        assert_eq!(rows, [(false, 135), (true, 141)], "{backend:?}");
    }
}

#[test]
fn joins() {
    let db = TestDb::create();
    let inner = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .order_by(|(_, o)| o.id)
        .select(|(u, o)| (u.name, o.total)));
    let left = query!(User::query()
        .where_(|u| u.age < 30)
        .left_join(Order::query(), |u| u.id, |o| o.user_id)
        .order_by(|(u, _)| u.id)
        .select(|(u, o)| (u.name, o.id)));
    let right = query!(User::query()
        .right_join(Order::query().where_(|o| o.total < 15.0), |u| u.id, |o| o.user_id)
        .order_by(|(_, o)| o.id)
        .select(|(u, o)| (u.name, o.id)));
    let cross = query!(User::query().select_many(Order::query()).where_(|(u, o)| u.id == o.user_id && o.total > 5.0)).count();
    let totals = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .group_by(|(u, _)| u.name)
        .order_by(|g| g.key())
        .select(|g| (g.key(), g.sum(|(_, o)| o.total))));
    for &backend in BACKENDS {
        let rows = db.fetch(inner.render(backend), |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)));
        assert_eq!(rows, [("Anna".into(), 10.5), ("Anna".into(), 4.5), ("Alice".into(), 20.0), ("Chris".into(), 7.0)], "{backend:?}");

        let rows = db.fetch(left.render(backend), |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)));
        let mut rows = rows;
        rows.sort();
        assert_eq!(rows, [("Anna".into(), Some(1)), ("Anna".into(), Some(2)), ("Bob".into(), None), ("Eve".into(), None)], "{backend:?}");

        let rows = db.fetch(right.render(backend), |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?)));
        assert_eq!(rows, [(Some("Anna".into()), 1), (Some("Anna".into()), 2), (Some("Chris".into()), 4), (None, 5)], "{backend:?}");

        assert_eq!(db.scalar::<i64>(&cross, backend), 3, "{backend:?}");

        let rows = db.fetch(totals.render(backend), |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)));
        assert_eq!(rows, [("Alice".into(), 20.0), ("Anna".into(), 15.0), ("Chris".into(), 7.0)], "{backend:?}");
    }
}

#[test]
fn expressions() {
    let db = TestDb::create();
    let labels = query!(User::query().order_by(|u| u.id).select(|u| (
        u.email.unwrap_or("none".to_owned()),
        if u.age < 18 {
            "minor"
        } else if u.age < 65 {
            "adult"
        } else {
            "senior"
        },
    )));
    let text = query!(User::query().where_(|u| u.id == 3).select(|u| (u.name.replace("A", "a"), functions::substring(u.name, 1, 3), u.name.trim())));
    let like = query!(User::query().where_(|u| functions::like(u.name, "_ve")).select(|u| u.id));
    let numbers = query!(Order::query().where_(|o| o.total.round() == 11.0 && (-o.total).abs() > 10.0).select(|o| o.id));
    for &backend in BACKENDS {
        let rows = db.fetch(labels.render(backend), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)));
        assert_eq!(rows[0], ("anna@example.com".into(), "minor".into()), "{backend:?}");
        assert_eq!(rows[1], ("none".into(), "adult".into()), "{backend:?}");
        assert_eq!(rows[5], ("none".into(), "senior".into()), "{backend:?}");

        let rows = db.fetch(text.render(backend), |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)));
        assert_eq!(rows, [("alice".into(), "lic".into(), "Alice".into())], "{backend:?}");

        assert_eq!(db.column::<i64>(&like, backend), [7], "{backend:?}");
        assert_eq!(db.column::<i64>(&numbers, backend), [1], "{backend:?}");
    }
}

#[test]
fn shuffle_and_reverse() {
    let db = TestDb::create();
    let shuffled = query!(User::query().select(|u| u.id)).shuffle();
    let reversed = query!(User::query().order_by(|u| u.id).select(|u| u.id)).reverse();
    for &backend in BACKENDS {
        assert_eq!(sorted(db.column::<i64>(&shuffled, backend)), [1, 2, 3, 4, 5, 6, 7], "{backend:?}");
        assert_eq!(db.column::<i64>(&reversed, backend), [7, 6, 5, 4, 3, 2, 1], "{backend:?}");
    }
}
