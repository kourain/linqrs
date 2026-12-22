//! Related rows loaded with their parents, like `Include` with `AsSplitQuery()`.

mod db_common;
mod query_common;

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{DbContext, Entity, SharedConnection, Sqlite, Table};
use query_common::{Order, User};

#[derive(DbContext)]
struct Db {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    order: Table<Order, SharedConnection<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct PoolDb {
    user: Table<User, SqlitePool>,
    order: Table<Order, SqlitePool>,
}

fn open() -> Db {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    // An order whose user does not exist.
    conn.lock().execute_batch("INSERT INTO orders (id, user_id, total) VALUES (5, 99, 3.0)").unwrap();
    Db::new(conn)
}

/// The names of the parents with the ids of their related rows.
fn summary(loaded: Vec<(User, Vec<Order>)>) -> Vec<(String, Vec<i64>)> {
    loaded.into_iter().map(|(user, orders)| (user.name, orders.into_iter().map(|order| order.id).collect())).collect()
}

#[test]
fn parents_are_read_with_their_key() {
    let include = query!(User::query().where_(|u| u.age >= 18).include_many(Order::query(), |u| u.id, |o| o.user_id));
    assert_eq!(include.parents_sql(&Sqlite).sql, r#"SELECT "id", "name", "age", "email", "id" FROM "users" WHERE "age" >= ?"#);
}

#[test]
fn include_many_loads_every_parent_with_its_rows() {
    let db = open();
    let users = query!(db.user.order_by(|u| u.id).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(
        summary(users),
        [
            ("Anna".to_owned(), vec![1, 2]),
            ("Bob".to_owned(), vec![]),
            ("Alice".to_owned(), vec![3]),
            ("Chris".to_owned(), vec![4]),
            ("Eve".to_owned(), vec![]),
        ]
    );

    // The parents keep their filter, order and paging; the related rows their own, like a
    // filtered include.
    let users = query!(db
        .user
        .where_(|u| u.age < 60)
        .order_by_descending(|u| u.age)
        .take(3)
        .include_many(db.order.where_(|o| o.total > 5.0).order_by_descending(|o| o.total), |u| u.id, |o| o.user_id))
    .to_list()
    .unwrap();
    assert_eq!(summary(users), [("Alice".to_owned(), vec![3]), ("Bob".to_owned(), vec![]), ("Eve".to_owned(), vec![])]);
    let anna = query!(db.user.where_(|u| u.id == 1).include_many(db.order.order_by_descending(|o| o.total), |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(summary(anna), [("Anna".to_owned(), vec![1, 2])], "10.5 before 4.5");
}

#[test]
fn include_one_loads_the_referenced_row_or_none() {
    let db = open();
    let orders = query!(db.order.order_by(|o| o.id).include_one(&db.user, |o| o.user_id, |u| u.id)).to_list().unwrap();
    let names: Vec<(i64, Option<String>)> = orders.into_iter().map(|(order, user)| (order.id, user.map(|user| user.name))).collect();
    // Orders 1 and 2 share their user, and both get it.
    assert_eq!(
        names,
        [(1, Some("Anna".to_owned())), (2, Some("Anna".to_owned())), (3, Some("Alice".to_owned())), (4, Some("Chris".to_owned())), (5, None)]
    );
}

#[test]
fn many_parents_are_looked_up_in_several_queries() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 1299)
             INSERT INTO users (id, name, age) SELECT i, 'user ' || i, 30 FROM n;
             INSERT INTO orders (user_id, total) SELECT id, 1.0 FROM users WHERE id >= 100;
             INSERT INTO orders (user_id, total) SELECT id, 2.0 FROM users WHERE id >= 100;",
        )
        .unwrap();
    let users = query!(User::query().where_(|u| u.id >= 100).include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on(&connection).unwrap();
    assert_eq!(users.len(), 1200);
    assert!(users.iter().all(|(user, orders)| orders.len() == 2 && orders.iter().all(|order| order.user_id == user.id)));
}

#[tokio::test]
async fn includes_run_asynchronously() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let db = PoolDb::new(pool.clone());
    let users = query!(db.user.where_(|u| u.id <= 3).order_by(|u| u.id).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list_async().await.unwrap();
    assert_eq!(summary(users), [("Anna".to_owned(), vec![1, 2]), ("Bob".to_owned(), vec![]), ("Alice".to_owned(), vec![3])]);
    let orders = query!(Order::query().order_by(|o| o.id).include_one(User::query(), |o| o.user_id, |u| u.id)).to_list_on_async(&pool).await.unwrap();
    assert_eq!(orders.len(), 4);
    assert!(orders.iter().all(|(order, user)| user.as_ref().map(|user| user.id) == Some(order.user_id)));

    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let loaded = query!(users.where_(|u| u.id == 1).include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_async().await.unwrap();
    assert_eq!(loaded[0].1.len(), 2);
}
