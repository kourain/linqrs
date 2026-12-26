//! Command timeouts, and operations that are tried again, like `EnableRetryOnFailure`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite", feature = "db-sqlite-async"))]

mod db_common;
mod query_common;

use std::time::{Duration, Instant};

use db_common::TempFile;
use linqrs::query::{ExecutionStrategy, QueryError, SharedConnection};
use linqrs::sql;

fn quick() -> ExecutionStrategy {
    ExecutionStrategy::retry_on_failure().max_retry_delay(Duration::from_millis(5))
}

#[tokio::test]
async fn a_statement_waits_as_long_as_the_timeout_says() {
    let file = TempFile::seeded("command_timeout");
    let read = |value: Vec<i64>| value[0];
    let blocking = SharedConnection::open(&file.0).unwrap();
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    assert_eq!(read(blocking.sql_query::<i64>(sql!("PRAGMA busy_timeout")).to_list().unwrap()), 30_000);
    assert_eq!(read(conn.sql_query::<i64>(sql!("PRAGMA busy_timeout")).to_list_async().await.unwrap()), 30_000);
    blocking.set_command_timeout(Duration::from_millis(60)).unwrap();
    conn.set_command_timeout_async(Duration::from_millis(60)).await.unwrap();

    let writer = file.open();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    let error = blocking.execute_sql(sql!("DELETE FROM users")).unwrap_err();
    assert!(error.is_transient() && start.elapsed() >= Duration::from_millis(50), "{error}");
    let error = conn.execute_sql_async(sql!("DELETE FROM users")).await.unwrap_err();
    assert!(error.is_transient(), "{error}");
    assert!(!blocking.execute_sql(sql!("DELETE FROM missing")).unwrap_err().is_transient());
    assert!(!conn.execute_sql_async(sql!("DELETE FROM missing")).await.unwrap_err().is_transient());
}

#[tokio::test]
async fn an_operation_is_tried_again_while_the_database_is_locked() {
    let file = TempFile::seeded("retries");
    let blocking = SharedConnection::open(&file.0).unwrap();
    blocking.set_command_timeout(Duration::ZERO).unwrap();
    let writer = file.open();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut tries = 0;
    let changed = quick().execute(|| {
        tries += 1;
        if tries == 4 {
            writer.execute_batch("ROLLBACK").unwrap();
        }
        blocking.execute_sql(sql!("UPDATE users SET age = 1 WHERE id = 1"))
    });
    assert_eq!((changed.unwrap(), tries), (1, 4));

    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    conn.set_command_timeout_async(Duration::ZERO).await.unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut tries = 0;
    let failed = quick().max_retry_count(2).execute_async(async || {
        tries += 1;
        conn.execute_sql_async(sql!("DELETE FROM users")).await
    });
    assert!(failed.await.unwrap_err().is_transient());
    assert_eq!(tries, 3, "once, and twice again");

    // Another error is final.
    let mut tries = 0;
    let failed: Result<(), QueryError> = quick().execute(|| {
        tries += 1;
        Err(QueryError::NoElements)
    });
    assert!(matches!(failed, Err(QueryError::NoElements)));
    assert_eq!(tries, 1);
}
