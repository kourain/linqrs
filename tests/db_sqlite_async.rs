mod db_common;
mod query_common;

use db_common::{File, SCHEMA, StrictUser};
use linqrs::query;
use linqrs::query::{Entity, QueryError, Value};
use query_common::{Order, User};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Connection, Executor, SqliteConnection, SqlitePool};

async fn connection() -> SqliteConnection {
    let mut connection = SqliteConnection::connect("sqlite::memory:").await.expect("open sqlite database");
    connection.execute(SCHEMA).await.expect("seed sqlite database");
    connection
}

/// A pool of one in-memory connection, so that every query sees the seeded tables.
async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.expect("open sqlite pool");
    pool.execute(SCHEMA).await.expect("seed sqlite database");
    pool
}

#[tokio::test]
async fn to_list_async_on_a_pool() {
    let pool = pool().await;
    let min_age = 25;
    let users = query!(User::query().where_(|u| u.age >= min_age).order_by(|u| u.name)).to_list_on_async(&pool).await.unwrap();
    let names: Vec<&str> = users.iter().map(|user| user.name.as_str()).collect();
    assert_eq!(names, ["Alice", "Bob", "Chris", "Eve"]);
    assert_eq!(users[1].email, None);

    let pairs = query!(User::query().where_(|u| u.name.starts_with("A")).order_by(|u| u.id).select(|u| (u.id, u.name, u.age >= 18)))
        .to_list_on_async(&pool)
        .await
        .unwrap();
    assert_eq!(pairs, [(1, "Anna".to_owned(), false), (3, "Alice".to_owned(), true)]);
}

#[tokio::test]
async fn to_list_async_on_a_connection() {
    let mut connection = connection().await;
    let files = query!(File::query().order_by(|f| f.id)).to_list_on_async(&mut connection).await.unwrap();
    assert_eq!(
        files,
        [
            File { id: 1, data: vec![0, 255, 16], public: true, size: Some(3.0) },
            File { id: 2, data: vec![], public: false, size: None },
        ]
    );
    let data = vec![0u8, 255, 16];
    let found = query!(File::query().where_(|f| f.data == data).select(|f| f.id)).to_list_on_async(&mut connection).await.unwrap();
    assert_eq!(found, [1]);
}

#[tokio::test]
async fn element_operators() {
    let pool = pool().await;
    let youngest = query!(User::query().order_by(|u| u.age)).first().execute_on_async(&pool).await.unwrap();
    assert_eq!(youngest.name, "Anna");
    let none = query!(User::query().where_(|u| u.age > 100)).first();
    assert!(matches!(none.execute_on_async(&pool).await, Err(QueryError::NoElements)));
    let none = query!(User::query().where_(|u| u.age > 100)).first_or_default().execute_on_async(&pool).await.unwrap();
    assert!(none.is_none());
    let email = query!(User::query().where_(|u| u.id == 2).select(|u| u.email)).first_or_default().execute_on_async(&pool).await.unwrap();
    assert_eq!(email, Some(None));

    let many = query!(User::query().where_(|u| u.age == 25)).single();
    assert!(matches!(many.execute_on_async(&pool).await, Err(QueryError::MoreThanOneElement)));
    let oldest = query!(User::query().order_by(|u| u.age).select(|u| u.name)).last().execute_on_async(&pool).await.unwrap();
    assert_eq!(oldest, "Chris");
}

#[tokio::test]
async fn counts_quantifiers_and_aggregates() {
    let pool = pool().await;
    assert_eq!(User::query().count().execute_on_async(&pool).await.unwrap(), 5);
    assert!(query!(User::query().all(|u| u.age > 10)).execute_on_async(&pool).await.unwrap());
    assert!(query!(User::query().select(|u| u.name)).contains("Eve").execute_on_async(&pool).await.unwrap());
    assert_eq!(query!(User::query().sum(|u| u.age)).execute_on_async(&pool).await.unwrap(), 166);
    assert_eq!(query!(User::query().where_(|u| u.age > 100).sum(|u| u.age)).execute_on_async(&pool).await.unwrap(), 0);
    assert_eq!(query!(Order::query().average(|o| o.total)).execute_on_async(&pool).await.unwrap(), Some(10.5));
    assert_eq!(query!(User::query().where_(|u| u.age > 100).max(|u| u.age)).execute_on_async(&pool).await.unwrap(), None);
}

#[tokio::test]
async fn joins_and_grouping() {
    let pool = pool().await;
    let left = query!(User::query().left_join(Order::query(), |u| u.id, |o| o.user_id).order_by(|(u, _)| u.id).then_by(|(_, o)| o.id))
        .to_list_on_async(&pool)
        .await
        .unwrap();
    let left: Vec<(i64, Option<i64>)> = left.into_iter().map(|(user, order)| (user.id, order.map(|order| order.id))).collect();
    assert_eq!(left, [(1, Some(1)), (1, Some(2)), (2, None), (3, Some(3)), (4, Some(4)), (5, None)]);

    let totals = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .group_by(|(u, _)| u.name)
        .order_by(|g| g.key())
        .select(|g| (g.key(), g.sum(|(_, o)| o.total))))
    .to_list_on_async(&pool)
    .await
    .unwrap();
    assert_eq!(totals, [("Alice".to_owned(), 20.0), ("Anna".to_owned(), 15.0), ("Chris".to_owned(), 7.0)]);
}

#[tokio::test]
async fn errors() {
    let pool = pool().await;
    let error = query!(StrictUser::query().where_(|u| u.id == 2)).to_list_on_async(&pool).await.unwrap_err();
    assert!(matches!(error, QueryError::Conversion { column: 3, found: Value::Null, .. }), "{error}");

    let mut empty = SqliteConnection::connect("sqlite::memory:").await.unwrap();
    let error = User::query().to_list_on_async(&mut empty).await.unwrap_err();
    assert!(error.to_string().contains("no such table: users"), "{error}");
}

#[tokio::test]
async fn runs_inside_a_transaction() {
    let pool = pool().await;
    let mut transaction = pool.begin().await.unwrap();
    transaction.execute("INSERT INTO users (id, name, age) VALUES (6, 'Finn', 30)").await.unwrap();
    assert_eq!(User::query().count().execute_on_async(&mut *transaction).await.unwrap(), 6);
    transaction.rollback().await.unwrap();
    assert_eq!(User::query().count().execute_on_async(&pool).await.unwrap(), 5);
}

#[tokio::test]
async fn futures_can_be_spawned() {
    let pool = pool().await;
    let task = tokio::spawn(async move { query!(User::query().where_(|u| u.age >= 18)).count().execute_on_async(&pool).await });
    assert_eq!(task.await.unwrap().unwrap(), 4);
}
