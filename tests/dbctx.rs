mod db_common;
mod query_common;

use std::rc::Rc;

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqlitePool};
use linqrs::query::{Entity, QueryError, Table};
use query_common::{Order, User};
use rusqlite::Connection;

/// A database context: one table per entity, all on the same pool.
struct AppDb {
    user: Table<User, SqlitePool>,
    order: Table<Order, SqlitePool>,
}

impl AppDb {
    async fn open() -> Self {
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.expect("open sqlite pool");
        pool.execute(SCHEMA).await.expect("seed sqlite database");
        AppDb {
            user: Table::from_source(pool.clone()),
            order: Table::from_source(pool),
        }
    }
}

/// Queries through a shared reference, as a service or a handler would.
async fn find_user(db: &AppDb, id: i64) -> Result<Option<User>, QueryError> {
    query!(db.user.where_(|m| m.id == id)).first_or_default_async().await
}

#[tokio::test]
async fn first_async_on_a_table_field() {
    let db = AppDb::open().await;
    let user = query!(db.user.where_(|m| m.id == 1)).first_async().await.unwrap();
    assert_eq!(user.name, "Anna");

    // The field is not consumed, so it can be queried again.
    let user = query!(db.user.where_(|m| m.id == 3)).first_async().await.unwrap();
    assert_eq!(user.name, "Alice");
    assert!(matches!(query!(db.user.where_(|m| m.id == 99)).first_async().await, Err(QueryError::NoElements)));

    assert_eq!(find_user(&db, 5).await.unwrap().map(|user| user.name).as_deref(), Some("Eve"));
    assert!(find_user(&db, 99).await.unwrap().is_none());
}

#[tokio::test]
async fn element_operators() {
    let db = AppDb::open().await;
    let eve = query!(db.user.where_(|m| m.name == "Eve")).single_async().await.unwrap();
    assert_eq!(eve.id, 5);
    let many = query!(db.user.where_(|m| m.age == 25)).single_or_default_async().await;
    assert!(matches!(many, Err(QueryError::MoreThanOneElement)));
    assert_eq!(query!(db.user.order_by(|m| m.id).select(|m| m.name)).element_at_async(2).await.unwrap(), "Alice");
    assert_eq!(query!(db.user.order_by(|m| m.id).select(|m| m.name)).element_at_or_default_async(9).await.unwrap(), None);
    assert_eq!(query!(db.user.order_by(|m| m.age).select(|m| m.name)).last_async().await.unwrap(), "Chris");
    assert_eq!(query!(db.user.order_by(|m| m.age).select(|m| m.name)).last_or_default_async().await.unwrap().as_deref(), Some("Chris"));
    assert_eq!(query!(db.user.select(|m| m.name).min_by_async(|m| m.age)).await.unwrap().as_deref(), Some("Anna"));
    assert_eq!(query!(db.user.select(|m| m.name).max_by_async(|m| m.age)).await.unwrap().as_deref(), Some("Chris"));
}

#[tokio::test]
async fn counts_quantifiers_and_aggregates() {
    let db = AppDb::open().await;
    assert_eq!(db.user.count_async().await.unwrap(), 5);
    assert_eq!(query!(db.user.where_(|m| m.age >= 25)).long_count_async().await.unwrap(), 4);
    assert!(query!(db.user.where_(|m| m.age > 60)).any_async().await.unwrap());
    assert!(query!(db.user.all_async(|m| m.age > 10)).await.unwrap());
    assert!(!query!(db.user.all_async(|m| m.age > 20)).await.unwrap());
    assert!(query!(db.user.select(|m| m.name)).contains_async("Eve").await.unwrap());
    assert_eq!(query!(db.user.sum_async(|m| m.age)).await.unwrap(), 166);
    assert_eq!(query!(db.order.sum_async(|o| o.total)).await.unwrap(), 42.0);
    assert_eq!(query!(db.user.min_async(|m| m.age)).await.unwrap(), Some(17));
    assert_eq!(query!(db.user.max_async(|m| m.name)).await.unwrap().as_deref(), Some("Eve"));
    assert_eq!(query!(db.order.average_async(|o| o.total)).await.unwrap(), Some(10.5));
    assert_eq!(db.user.count().execute_async().await.unwrap(), 5);
}

#[tokio::test]
async fn to_list_joins_and_set_operations_across_fields() {
    let db = AppDb::open().await;
    let adults = query!(db.user.where_(|m| m.age >= 18).order_by(|m| m.name).select(|m| m.name)).to_list_async().await.unwrap();
    assert_eq!(adults, ["Alice", "Bob", "Chris", "Eve"]);

    let totals = query!(db
        .user
        .join(&db.order, |u| u.id, |o| o.user_id)
        .group_by(|(u, _)| u.name)
        .order_by(|g| g.key())
        .select(|g| (g.key(), g.sum(|(_, o)| o.total))))
    .to_list_async()
    .await
    .unwrap();
    assert_eq!(totals, [("Alice".to_owned(), 20.0), ("Anna".to_owned(), 15.0), ("Chris".to_owned(), 7.0)]);

    let young = query!(db.user.where_(|m| m.age < 20).select(|m| m.id));
    let old = query!(db.user.where_(|m| m.age > 60).select(|m| m.id));
    let mut ids = young.union(&old).to_list_async().await.unwrap();
    ids.sort();
    assert_eq!(ids, [1, 4]);
}

#[tokio::test]
async fn a_detached_query_runs_after_with_source() {
    let db = AppDb::open().await;
    let adults = query!(User::query().where_(|m| m.age >= 18)).with_source(db.user.source().clone());
    assert_eq!(adults.count_async().await.unwrap(), 4);
}

#[tokio::test]
async fn futures_borrow_nothing_and_can_be_spawned() {
    let db = AppDb::open().await;
    let count = tokio::spawn(query!(db.user.where_(|m| m.age >= 18)).count_async());
    let first = tokio::spawn(db.user.first_async());
    drop(db);
    assert_eq!(count.await.unwrap().unwrap(), 4);
    assert_eq!(first.await.unwrap().unwrap().id, 1);
}

fn connection() -> Connection {
    let connection = Connection::open_in_memory().expect("open sqlite database");
    connection.execute_batch(SCHEMA).expect("seed sqlite database");
    connection
}

#[test]
fn blocking_tables_on_a_borrowed_connection() {
    let connection = connection();
    let user: Table<User, &Connection> = Table::from_source(&connection);
    let adults = query!(user.where_(|m| m.age >= 18).order_by(|m| m.id).select(|m| m.id)).to_list().unwrap();
    assert_eq!(adults, [2, 3, 4, 5]);
    assert_eq!(query!(user.where_(|m| m.id == 1)).first().execute().unwrap().name, "Anna");
    assert_eq!(user.count().execute().unwrap(), 5);
    assert!(matches!(query!(user.where_(|m| m.age == 25)).single().execute(), Err(QueryError::MoreThanOneElement)));
}

#[test]
fn blocking_tables_on_a_shared_connection() {
    struct Db {
        user: Table<User, Rc<Connection>>,
        order: Table<Order, Rc<Connection>>,
    }
    let connection = Rc::new(connection());
    let db = Db {
        user: Table::from_source(connection.clone()),
        order: Table::from_source(connection),
    };
    let pairs = query!(db.user.join(&db.order, |u| u.id, |o| o.user_id).order_by(|(_, o)| o.id).select(|(u, o)| (u.name, o.total))).to_list().unwrap();
    assert_eq!(pairs[0], ("Anna".to_owned(), 10.5));
    assert_eq!(query!(db.order.sum(|o| o.total)).execute().unwrap(), 42.0);
}
