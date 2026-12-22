//! Rows read one at a time, like `foreach` over `AsEnumerable()` and `await foreach` over
//! `AsAsyncEnumerable()`.

mod db_common;
mod query_common;

use db_common::{SCHEMA, StrictUser};
use futures_util::StreamExt;
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Connection as _, Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{Entity, QueryError, SharedConnection, Table};
use query_common::{Order, User};

const NAMES: [&str; 5] = ["Anna", "Bob", "Alice", "Chris", "Eve"];

fn connection() -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
}

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    pool
}

// Blocking

#[test]
fn for_each_reads_every_row_in_order() {
    let connection = connection();
    let mut names = Vec::new();
    query!(User::query().order_by(|u| u.id)).for_each_on(&connection, |user| names.push(user.name)).unwrap();
    assert_eq!(names, NAMES);

    let conn = SharedConnection::new(connection);
    let users: Table<User, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let mut total = 0;
    query!(users.where_(|u| u.age >= 18).select(|u| u.age)).for_each(|age| total += age).unwrap();
    assert_eq!(total, 149);
    // The connection is free again afterwards.
    assert_eq!(users.count().execute().unwrap(), 5);
}

#[test]
fn for_each_reports_a_row_that_does_not_read() {
    let connection = connection();
    let mut read = Vec::new();
    let error = query!(StrictUser::query().order_by(|u| u.id)).for_each_on(&connection, |user| read.push(user.id)).unwrap_err();
    assert!(matches!(error, QueryError::Conversion { column: 3, .. }), "{error}");
    // The rows before the one that failed were handed over.
    assert_eq!(read, [1]);
}

// Async

#[tokio::test]
async fn as_stream_reads_rows_one_at_a_time() {
    let pool = pool().await;
    let mut users = std::pin::pin!(query!(User::query().order_by(|u| u.id)).as_stream_on(&pool));
    let first = users.next().await.unwrap().unwrap();
    assert_eq!(first.name, "Anna");
    let rest: Vec<String> = users.map(|user| user.unwrap().name).collect().await;
    assert_eq!(rest, NAMES[1..]);

    let mut connection = SqliteConnection::connect("sqlite::memory:").await.unwrap();
    connection.execute(SCHEMA).await.unwrap();
    let floors: Vec<f64> = query!(Order::query().order_by(|o| o.id).select(|o| o.total.floor()))
        .as_stream_on(&mut connection)
        .map(Result::unwrap)
        .collect()
        .await;
    assert_eq!(floors, [10.0, 4.0, 20.0, 7.0]);
}

#[tokio::test]
async fn bound_streams_own_their_source_and_can_be_spawned() {
    let users: Table<User, SqlitePool> = Table::from_source(pool().await);
    let stream = query!(users.where_(|u| u.age >= 18).order_by(|u| u.age).select(|u| u.name)).as_stream();
    drop(users);
    let names = tokio::spawn(stream.map(Result::unwrap).collect::<Vec<String>>()).await.unwrap();
    assert_eq!(names, ["Bob", "Eve", "Alice", "Chris"]);
}

#[tokio::test]
async fn a_dropped_stream_frees_a_shared_connection() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    {
        let mut stream = std::pin::pin!(query!(users.order_by(|u| u.id)).as_stream());
        assert_eq!(stream.next().await.unwrap().unwrap().id, 1);
        // The stream holds the connection; dropping it after one row gives it back.
    }
    assert_eq!(users.count_async().await.unwrap(), 5);
}

#[tokio::test]
async fn a_row_that_does_not_read_ends_the_stream_with_its_error() {
    let pool = pool().await;
    let results: Vec<Result<StrictUser, QueryError>> = query!(StrictUser::query().order_by(|u| u.id)).as_stream_on(&pool).collect().await;
    assert!(results[0].is_ok());
    assert!(matches!(results[1], Err(QueryError::Conversion { column: 3, .. })));
    assert_eq!(results.len(), 2, "the stream ends at the error");
}
