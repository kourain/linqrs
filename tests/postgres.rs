//! PostgreSQL, on the server that `LINQRS_POSTGRES_URL` names, such as `postgres://postgres@localhost/test`. Every test has a
//! schema of its own there. Without the variable, the tests do nothing.
#![cfg(all(feature = "dbctx", feature = "db-postgres", feature = "time", feature = "uuid", feature = "rust_decimal", feature = "enumflags2"))]

use linqrs::query::sqlx::PgConnection as Conn;
use linqrs::query::sqlx::postgres::{PgPool, PgPoolOptions};
use linqrs::query::{BlockingConnection, Postgres};

const DIALECT: &Postgres = &Postgres;
const RETYPE: &str = "ALTER TABLE things ALTER COLUMN id TYPE bigint; ALTER TABLE things ALTER COLUMN name TYPE text";

/// The URL of a connection that uses the schema `name`.
fn url(name: &str) -> Option<String> {
    let url = std::env::var("LINQRS_POSTGRES_URL").ok()?;
    Some(format!("{url}{}options[search_path]=linqrs_{name}", if url.contains('?') { '&' } else { '?' }))
}

async fn connect(name: &str) -> Option<Shared> {
    let conn = SharedConnection::connect_postgres(&url(name)?).await.expect("the server answers");
    let _ = conn.execute_sql_async(linqrs::query::RawSql::trusted(format!("CREATE SCHEMA IF NOT EXISTS linqrs_{name}"))).await;
    Some(conn)
}

async fn pool(name: &str) -> PgPool {
    PgPoolOptions::new().max_connections(3).connect(&url(name).unwrap()).await.unwrap()
}

fn block(name: &str) -> Option<BlockingConnection<Conn>> {
    let conn = BlockingConnection::open_postgres(&url(name)?).unwrap();
    conn.execute_sql(linqrs::query::RawSql::trusted(format!("CREATE SCHEMA IF NOT EXISTS linqrs_{name}"))).unwrap();
    Some(conn)
}

async fn acquire(pool: &PgPool) -> Shared {
    SharedConnection::acquire(pool).await.unwrap()
}

include!("server_common/suite.rs");

/// Types that only PostgreSQL has, given with `sql_type`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "documents")]
struct Document {
    #[entity(key)]
    code: Uuid,
    #[entity(sql_type = "jsonb")]
    data: String,
    #[entity(sql_type = "numeric(10,2)")]
    price: Decimal,
    #[entity(sql_type = "char(3)")]
    unit: Option<String>,
    #[entity(default_sql = "now()", sentinel = OffsetDateTime::UNIX_EPOCH)]
    created_at: OffsetDateTime,
    #[entity(default = true)]
    is_open: bool,
}

#[tokio::test]
async fn types_of_postgres() {
    #[derive(DbContext)]
    struct Documents {
        document: Table<Document, Shared>,
    }

    let Some(conn) = connect("documents").await else {
        return;
    };
    let db = Documents::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    // The session is elsewhere, and its clock changes on this day.
    db.execute_sql_async(sql!("SET TimeZone = 'America/New_York'")).await.unwrap();
    let now = datetime!(2024-03-10 03:30 UTC);
    let mut document = Document { code: Uuid::from_u128(5), data: r#"{"a": [1, "ế"]}"#.into(), price: Decimal::new(12345, 2), unit: Some("abc".into()), created_at: now, is_open: true };
    db.document.add(&document);
    db.document.add(&Document { code: Uuid::from_u128(6), unit: None, created_at: OffsetDateTime::UNIX_EPOCH, ..document.clone() });
    assert_eq!(db.save_changes_async().await.unwrap(), 2);
    assert_eq!(db.document.as_no_tracking().find_async(document.code).await.unwrap(), Some(document.clone()));
    document.data = "[]".into();
    db.document.update(&document);
    db.save_changes_async().await.unwrap();
    let day = query!(db.document.where_(|d| d.created_at == now).select(|d| (d.created_at.date(), d.created_at.hour(), d.created_at + Duration::DAY, d.created_at - now))).to_list_async().await.unwrap();
    assert_eq!(day, [(date!(2024-03-10), 3, datetime!(2024-03-11 03:30 UTC), Duration::ZERO)]);
    assert_eq!(query!(db.document.order_by(|d| d.unit).select(|d| d.unit)).to_list_async().await.unwrap(), [Some("abc".into()), None]);
    // What the server refuses is an error with its code, and the connection goes on.
    document.data = "no json".into();
    db.document.update(&document);
    let error = db.save_changes_async().await.unwrap_err();
    assert!(error.to_string().contains("json") && !error.is_transient(), "{error}");
    assert_eq!(db.document.count_async().await.unwrap(), 2);
}

#[tokio::test]
async fn a_transaction_that_failed_does_not_commit() {
    let db = open!("aborted");
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("Ann"));
    db.save_changes_async().await.unwrap();
    assert!(db.execute_sql_async(sql!("SELECT 1 / 0")).await.is_err());
    assert!(db.author.count_async().await.is_err());
    assert!(transaction.commit_async().await.unwrap_err().to_string().contains("aborted"));
    assert_eq!(db.author.count_async().await.unwrap(), 0);
}

#[tokio::test]
async fn a_statement_ends_after_its_timeout_and_a_deadlock_is_tried_again() {
    let db = open!("timeout");
    let timeout = async |conn: &Shared| conn.sql_query::<String>(sql!("SHOW statement_timeout")).to_list_async().await.unwrap().remove(0);
    assert_eq!(timeout(db.source()).await, "30s");
    let slow = SharedConnection::connect_postgres(&(url("timeout").unwrap() + "&options[statement_timeout]=5min")).await.unwrap();
    assert_eq!(timeout(&slow).await, "5min");
    db.source().set_command_timeout_async(std::time::Duration::from_millis(50)).await.unwrap();
    let error = db.execute_sql_async(sql!("SELECT pg_sleep(5)")).await.unwrap_err();
    assert!(error.to_string().contains("timeout") && !error.is_transient(), "{error}");
    let transient = db.execute_sql_async(sql!("DO $$ BEGIN RAISE EXCEPTION 'busy' USING ERRCODE = '40P01'; END $$")).await.unwrap_err();
    assert!(transient.is_transient());
    let mut tries = 0;
    let done = ExecutionStrategy::retry_on_failure()
        .execute_async(async || {
            tries += 1;
            if tries < 2 { db.execute_sql_async(sql!("DO $$ BEGIN RAISE EXCEPTION 'busy' USING ERRCODE = '40001'; END $$")).await } else { Ok(tries) }
        })
        .await
        .unwrap();
    assert_eq!(done, 2);
}
