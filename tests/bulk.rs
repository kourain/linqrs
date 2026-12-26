mod db_common;
mod query_common;

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{Entity, Postgres, QueryError, SharedConnection, Sqlite, Table, Value};
use query_common::{Order, User};

/// An entity with a key of two columns.
#[derive(Entity, Debug)]
#[entity(table = "pairs")]
struct Pair {
    #[entity(key)]
    left: i64,
    #[entity(key)]
    right: i64,
    weight: i32,
}

// SQL

#[test]
fn delete_sql() {
    let sql = query!(User::query().where_(|u| u.age < 18)).to_delete_sql(&Sqlite);
    assert_eq!(sql.sql, r#"DELETE FROM "users" WHERE "age" < ?"#);
    assert_eq!(sql.params, [Value::Int(18)]);
    assert_eq!(User::query().to_delete_sql(&Sqlite).sql, r#"DELETE FROM "users""#);
    // An ordering without paging does not change which rows are deleted.
    assert_eq!(query!(User::query().order_by(|u| u.age)).to_delete_sql(&Sqlite).sql, r#"DELETE FROM "users""#);

    // With paging, the rows are found by their key, as Entity Framework does.
    let sql = query!(User::query().where_(|u| u.age > 20).order_by(|u| u.age).take(2)).to_delete_sql(&Postgres);
    assert_eq!(sql.sql, r#"DELETE FROM "users" WHERE "id" IN (SELECT "id" FROM "users" WHERE "age" > $1 ORDER BY "age" LIMIT 2)"#);
    let sql = query!(Pair::query().order_by(|p| p.weight).skip(1)).to_delete_sql(&Postgres);
    assert_eq!(sql.sql, r#"DELETE FROM "pairs" WHERE ("left", "right") IN (SELECT "left", "right" FROM "pairs" ORDER BY "weight" OFFSET 1)"#);
}

#[test]
fn update_sql() {
    let bonus = 1;
    let sql = query!(User::query().where_(|u| u.id == 2).to_update_sql(&Postgres, |u| u.age.set(u.age + bonus)));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "age" = "age" + $1 WHERE "id" = $2"#);
    assert_eq!(sql.params, [Value::Int(1), Value::Int(2)]);

    let sql = query!(User::query().where_(|u| u.email.is_none()).to_update_sql(&Sqlite, |u| (u.email.set(Some("none@example.com")), u.name.set(u.name.to_uppercase()))));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "email" = ?, "name" = UPPER("name") WHERE "email" IS NULL"#);

    let sql = query!(User::query().to_update_sql(&Sqlite, |u| u.email.set(None)));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "email" = ?"#);
    assert_eq!(sql.params, [Value::Null]);

    let sql = query!(User::query().order_by(|u| u.id).take(1).to_update_sql(&Sqlite, |u| u.age.set(0)));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "age" = ? WHERE "id" IN (SELECT "id" FROM "users" ORDER BY "id" LIMIT 1)"#);
}

// Blocking

fn connection() -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
}

#[test]
fn execute_delete_and_update_on_a_connection() {
    let connection = connection();
    assert_eq!(query!(User::query().where_(|u| u.age < 18)).execute_delete_on(&connection).unwrap(), 1);
    assert_eq!(User::query().count().execute_on(&connection).unwrap(), 4);

    let changed = query!(User::query().where_(|u| u.age >= 30).execute_update_on(&connection, |u| (u.age.set(u.age + 1), u.email.set(None)))).unwrap();
    assert_eq!(changed, 2);
    let ages = query!(User::query().order_by(|u| u.id).select(|u| (u.age, u.email))).to_list_on(&connection).unwrap();
    assert_eq!(ages, [(25, None), (35, None), (66, None), (25, Some("eve@example.com".to_owned()))]);

    // The two youngest by id, found by key.
    assert_eq!(query!(User::query().order_by(|u| u.id).take(2)).execute_delete_on(&connection).unwrap(), 2);
    assert_eq!(query!(User::query().select(|u| u.id).order_by(|u| u.id)).to_list_on(&connection).unwrap(), [4, 5]);
}

/// SQL's `+` would take both texts for numbers, and store `0`.
#[test]
fn an_update_joins_texts() {
    let connection = connection();
    let users: Table<User, &rusqlite::Connection> = Table::from_source(&connection);
    assert_eq!(query!(users.where_(|u| u.id == 1).execute_update(|u| u.name.set(u.name + "!"))).unwrap(), 1);
    let suffix = Some(".old");
    assert_eq!(query!(users.where_(|u| u.id < 3).execute_update(|u, s| s.set(u.email, u.email + suffix).set(u.name, "<" + u.name + ">"))).unwrap(), 2);
    let rows = query!(users.where_(|u| u.id < 3).order_by(|u| u.id).select(|u| (u.name, u.email))).to_list().unwrap();
    assert_eq!(rows, [("<Anna!>".to_owned(), Some("anna@example.com.old".to_owned())), ("<Bob>".to_owned(), Some(".old".to_owned()))]);
}

#[test]
fn execute_delete_and_update_on_bound_tables() {
    let connection = connection();
    let user: Table<User, &rusqlite::Connection> = Table::from_source(&connection);
    assert_eq!(query!(user.where_(|u| u.id == 2).execute_update(|u| u.name.set("Robert"))).unwrap(), 1);
    assert_eq!(query!(user.where_(|u| u.id == 2).select(|u| u.name)).first().execute().unwrap(), "Robert");
    assert_eq!(query!(user.where_(|u| u.age > 60)).execute_delete().unwrap(), 1);
    assert_eq!(user.count().execute().unwrap(), 4);
}

#[test]
fn bulk_changes_run_inside_a_transaction() {
    let conn = SharedConnection::new(connection());
    let user: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let transaction = conn.begin_transaction().unwrap();
    assert_eq!(user.execute_delete().unwrap(), 5);
    assert_eq!(user.count().execute().unwrap(), 0);
    transaction.rollback().unwrap();
    assert_eq!(user.count().execute().unwrap(), 5);
}

#[test]
fn batch_runs_queries_together() {
    let conn = SharedConnection::new(connection());
    let user: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let order: Table<Order, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());

    let (anna, orders, adults, names) = conn
        .batch((
            query!(user.where_(|u| u.id == 1)).first(),
            order.count(),
            query!(user.where_(|u| u.age >= 18)).count(),
            query!(user.order_by(|u| u.id).select(|u| u.name)).take(2),
        ))
        .unwrap();
    assert_eq!((anna.name.as_str(), orders, adults), ("Anna", 4, 4));
    assert_eq!(names, ["Anna", "Bob"]);

    // A list of queries of one kind returns a list.
    let counts = conn.batch(vec![query!(user.where_(|u| u.age < 30)).count(), query!(user.where_(|u| u.age >= 30)).count()]).unwrap();
    assert_eq!(counts, [3, 2]);

    // Queries by reference, and the error of the query that fails.
    let everyone = user.clone();
    let missing = query!(user.where_(|u| u.id == 99)).first();
    assert!(matches!(conn.batch((&everyone, &missing)), Err(QueryError::NoElements)));
}

// Async

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    pool
}

#[tokio::test]
async fn execute_delete_and_update_async() {
    let pool = pool().await;
    assert_eq!(query!(User::query().where_(|u| u.age < 18)).execute_delete_on_async(&pool).await.unwrap(), 1);
    let user: Table<User, SqlitePool> = Table::from_source(pool.clone());
    assert_eq!(query!(user.where_(|u| u.id == 5).execute_update_async(|u| u.age.set(u.age * 2))).await.unwrap(), 1);
    assert_eq!(query!(user.where_(|u| u.id == 5).select(|u| u.age)).first_async().await.unwrap(), 50);
    assert_eq!(query!(user.where_(|u| u.age > 60)).execute_delete_async().await.unwrap(), 1);
    assert_eq!(user.count_async().await.unwrap(), 3);

    // The futures borrow nothing.
    let task = tokio::spawn(query!(user.where_(|u| u.id == 2)).execute_delete_async());
    assert_eq!(task.await.unwrap().unwrap(), 1);
}

#[tokio::test]
async fn bulk_changes_and_batches_on_a_shared_connection() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let user: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let order: Table<Order, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());

    let transaction = conn.begin_transaction_async().await.unwrap();
    assert_eq!(query!(order.where_(|o| o.total < 10.0)).execute_delete_async().await.unwrap(), 2);
    assert_eq!(query!(user.execute_update_async(|u| u.age.set(u.age + 1))).await.unwrap(), 5);
    transaction.commit_async().await.unwrap();

    let (count, ages, oldest) = conn
        .batch_async((order.count(), query!(user.order_by(|u| u.id).select(|u| u.age)), query!(user.select(|u| u.name).max_by(|u| u.age))))
        .await
        .unwrap();
    assert_eq!(count, 2);
    assert_eq!(ages, [18, 26, 35, 66, 26]);
    assert_eq!(oldest.as_deref(), Some("Chris"));

    let missing = query!(user.where_(|u| u.id == 99)).single();
    assert!(matches!(conn.batch_async((user.count(), missing)).await, Err(QueryError::NoElements)));
}

#[test]
fn any_number_of_assignments_in_a_vec_or_an_array() {
    let sql = query!(User::query().where_(|u| u.id == 1).to_update_sql(&Sqlite, |u| vec![u.age.set(u.age + 1), u.email.set(None)]));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "age" = "age" + ?, "email" = ? WHERE "id" = ?"#);
    let sql = query!(User::query().to_update_sql(&Sqlite, |u| [u.name.set(u.name.trim()), u.age.set(u.age), u.email.set(u.email)]));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "name" = TRIM("name"), "age" = "age", "email" = "email""#);

    // More than the eight of a tuple.
    let sql = query!(User::query().to_update_sql(&Sqlite, |u| vec![
        u.age.set(1),
        u.age.set(2),
        u.age.set(3),
        u.age.set(4),
        u.age.set(5),
        u.age.set(6),
        u.age.set(7),
        u.age.set(8),
        u.age.set(9),
    ]));
    assert_eq!(sql.params.len(), 9);

    let connection = connection();
    let changed = query!(User::query().where_(|u| u.id == 2).execute_update_on(&connection, |u| vec![u.name.set("Robert"), u.age.set(u.age + 1)])).unwrap();
    assert_eq!(changed, 1);
    let bob = query!(User::query().where_(|u| u.id == 2).select(|u| (u.name, u.age))).first().execute_on(&connection).unwrap();
    assert_eq!(bob, ("Robert".to_owned(), 26));
}

/// How an update changes the age, chosen at run time.
enum AgeChange {
    Reset,
    Bump(i32),
    Keep,
}

#[test]
fn setters_choose_assignments_with_rust_control_flow() {
    let update = |reset_email: bool, change: AgeChange| {
        query!(User::query().where_(|u| u.id == 1).to_update_sql(&Sqlite, |u, s| {
            s.set(u.name, u.name.trim());
            if reset_email {
                s.set(u.email, None);
            }
            match change {
                AgeChange::Reset => {
                    s.set(u.age, 0);
                }
                AgeChange::Bump(years) => {
                    s.set(u.age, u.age + years);
                }
                AgeChange::Keep => {}
            }
        }))
    };
    let sql = update(true, AgeChange::Bump(2));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "name" = TRIM("name"), "email" = ?, "age" = "age" + ? WHERE "id" = ?"#);
    assert_eq!(sql.params, [Value::Null, Value::Int(2), Value::Int(1)]);
    assert_eq!(update(false, AgeChange::Reset).sql, r#"UPDATE "users" SET "name" = TRIM("name"), "age" = ? WHERE "id" = ?"#);
    assert_eq!(update(false, AgeChange::Keep).sql, r#"UPDATE "users" SET "name" = TRIM("name") WHERE "id" = ?"#);

    // Loops, and calls chained like `SetProperty`.
    let names = ["first", "second"];
    let sql = query!(User::query().to_update_sql(&Sqlite, |u, s| {
        for name in names {
            s.set(u.name, name);
        }
    }));
    assert_eq!(sql.params, [Value::Text("first".into()), Value::Text("second".into())]);
    let sql = query!(User::query().to_update_sql(&Sqlite, |u, s| s.set(u.age, 1).set(u.name, u.email.unwrap_or("none"))));
    assert_eq!(sql.sql, r#"UPDATE "users" SET "age" = ?, "name" = COALESCE("email", ?)"#);
}

#[test]
#[should_panic(expected = "execute_update needs at least one `set`")]
fn setters_that_set_nothing_panic() {
    let enabled = false;
    query!(User::query().to_update_sql(&Sqlite, |u, s| {
        if enabled {
            s.set(u.age, 1);
        }
    }));
}

#[test]
fn setters_run_on_a_connection() {
    let connection = connection();
    let bump = Some(5);
    let changed = query!(User::query().where_(|u| u.age >= 30).execute_update_on(&connection, |u, s| {
        if let Some(years) = bump {
            s.set(u.age, u.age + years);
        }
        s.set(u.email, None);
    }))
    .unwrap();
    assert_eq!(changed, 2);
    let rows = query!(User::query().where_(|u| u.id == 3).select(|u| (u.age, u.email))).first().execute_on(&connection).unwrap();
    assert_eq!(rows, (39, None));
}

#[tokio::test]
async fn setters_run_asynchronously() {
    let pool = pool().await;
    let user: Table<User, SqlitePool> = Table::from_source(pool.clone());
    let rename = "Robert".to_owned();
    let changed = query!(user.where_(|u| u.id == 2).execute_update_async(|u, s| {
        s.set(u.name, rename.clone());
    }))
    .await
    .unwrap();
    assert_eq!(changed, 1);
    assert_eq!(query!(user.where_(|u| u.id == 2).select(|u| u.name)).first_async().await.unwrap(), "Robert");
}
