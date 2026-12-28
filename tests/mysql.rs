//! MySQL, on the server that `LINQRS_MYSQL_URL` names, such as `mysql://root@localhost`, without a database. Every test has a
//! database of its own there, whose name begins with `linqrs_`. Without the variable, the tests do nothing.
#![cfg(all(feature = "dbctx", feature = "db-mysql", feature = "time", feature = "uuid", feature = "rust_decimal", feature = "enumflags2"))]

use linqrs::query::sqlx::MySqlConnection as Conn;
use linqrs::query::sqlx::mysql::{MySqlPool, MySqlPoolOptions};
use linqrs::query::{BlockingConnection, MySql, RawSql};

const DIALECT: &MySql = &MySql;
const RETYPE: &str = "ALTER TABLE things MODIFY id bigint NOT NULL; ALTER TABLE things MODIFY name longtext";

/// The URL of the server and that of the database `name`.
fn urls(name: &str) -> Option<(String, String)> {
    let url = std::env::var("LINQRS_MYSQL_URL").ok()?;
    let database = format!("{}/linqrs_{name}", url.trim_end_matches('/'));
    Some((url, database))
}

fn create(name: &str) -> RawSql {
    RawSql::trusted(format!("CREATE DATABASE IF NOT EXISTS linqrs_{name}"))
}

async fn connect(name: &str) -> Option<Shared> {
    let (server, database) = urls(name)?;
    SharedConnection::connect_mysql(&server).await.expect("the server answers").execute_sql_async(create(name)).await.unwrap();
    Some(SharedConnection::connect_mysql(&database).await.unwrap())
}

async fn pool(name: &str) -> MySqlPool {
    MySqlPoolOptions::new().max_connections(3).connect(&urls(name).unwrap().1).await.unwrap()
}

fn block(name: &str) -> Option<BlockingConnection<Conn>> {
    let (server, database) = urls(name)?;
    BlockingConnection::open_mysql(&server).unwrap().execute_sql(create(name)).unwrap();
    Some(BlockingConnection::open_mysql(&database).unwrap())
}

async fn acquire(pool: &MySqlPool) -> Shared {
    SharedConnection::acquire(pool).await.unwrap()
}

include!("server_common/suite.rs");

/// What only MySQL has: types, a database without case, and limits.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "documents")]
struct Document {
    #[entity(key, sql_type = "varchar(20)")]
    code: String,
    #[entity(sql_type = "json")]
    data: String,
    #[entity(sql_type = "decimal(10,2)")]
    price: Decimal,
    #[entity(sql_type = "bigint unsigned")]
    big: i64,
    #[entity(sql_type = "timestamp(6)")]
    at: UtcDateTime,
    #[entity(sql_type = "enum('small', 'large')")]
    size: String,
    #[entity(sql_type = "time(3)")]
    span: Duration,
    #[entity(sql_type = "varchar(20) COLLATE utf8mb4_bin")]
    exact: String,
    #[entity(sql_type = "longtext COLLATE utf8mb4_0900_bin")]
    long: Option<String>,
    #[entity(sql_type = "varbinary(20)")]
    bytes: Vec<u8>,
}

#[derive(DbContext)]
struct Documents<S: DataSource> {
    document: Table<Document, S>,
}

#[tokio::test]
async fn types_and_texts_of_mysql() {
    let Some(conn) = connect("documents").await else {
        return;
    };
    let db = Documents::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    let mut document = Document { code: "Ab".into(), data: r#"{"a": [1, "ế"]}"#.into(), price: Decimal::new(12345, 2), big: 1 << 50, at: datetime!(2024-03-10 03:30:00.000007 UTC).to_utc(), size: "large".into(), span: Duration::hours(30), exact: "Huế".into(), long: Some("é".into()), bytes: b"abc".to_vec() };
    db.document.add(&document);
    db.save_changes_async().await.unwrap();
    // The collation of the database has no case, as in Entity Framework.
    assert_eq!(query!(db.document.as_no_tracking().where_(|d| d.code == "aB" && d.price == Decimal::new(12345, 2))).first_async().await.unwrap(), document);
    // One with a collation of its own tells them apart, and is a text all the same.
    for (text, count) in [("Huế", 1), ("huế", 0)] {
        assert_eq!(query!(db.document.where_(|d| d.exact == text)).count_async().await.unwrap(), count);
    }
    document.data = "[]".into();
    document.price = Decimal::ONE;
    document.span = -Duration::days(3);
    db.document.update(&document);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    let span = document.span;
    assert_eq!(query!(db.document.where_(|d| d.span == span && d.span < Duration::ZERO)).count_async().await.unwrap(), 1);
    // A row that is set to what it has is found all the same.
    db.source().discard_changes();
    db.source().queue(linqrs::query::Change::update(&document));
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    let error = db.execute_sql_async(sql!("SELECT * FROM documents WHERE price = {} FOR nothing", 1)).await.unwrap_err();
    assert!(error.to_string().contains("1064") && !error.is_transient(), "{error}");
}

#[tokio::test]
async fn a_table_is_not_changed_in_a_transaction() {
    let db = open!("ddl");
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("Ann"));
    db.save_changes_async().await.unwrap();
    assert!(db.ensure_deleted_async().await.unwrap_err().to_string().contains("MySQL commits a transaction"));
    transaction.commit_async().await.unwrap();
    // The server has committed the first author by itself.
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("Bob"));
    db.save_changes_async().await.unwrap();
    db.execute_sql_async(sql!("CREATE TABLE extra (id int)")).await.unwrap();
    assert!(transaction.commit_async().await.unwrap_err().to_string().contains("linqrs_transaction"));
    assert_eq!(db.author.count_async().await.unwrap(), 2);
    // A migration that fails leaves no record, and what came before the statement stays.
    const HALF: Migration = Migration::new("1_half", "CREATE TABLE half (id int); INSERT INTO half VALUES (1); INSERT INTO nothing VALUES (1)");
    assert!(matches!(db.migrate_async(&[HALF]).await, Err(QueryError::Migration { .. })));
    assert!(db.applied_migrations_async().await.unwrap().is_empty());
}

/// The server ends the transaction of one of two that wait for each other.
#[tokio::test]
async fn nothing_is_written_after_a_deadlock() {
    let db = open!("deadlock");
    let other = Db::new(connect("deadlock").await.unwrap(), false);
    for name in ["a", "b", "c"] {
        db.author.add(&author(name));
    }
    db.save_changes_async().await.unwrap();
    let set = async |db: &Db<Shared>, id: i64, name: &str| {
        let name = name.to_owned();
        query!(db.author.where_(|a| a.id == id).execute_update_async(|a| a.name.set(name))).await
    };
    let (one, two) = (db.begin_transaction_async().await.unwrap(), other.begin_transaction_async().await.unwrap());
    // The one that has changed more rows goes on.
    set(&other, 2, "b2").await.unwrap();
    set(&other, 3, "c2").await.unwrap();
    set(&db, 1, "a1").await.unwrap();
    let (first, second) = tokio::join!(set(&db, 2, "b1"), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        set(&other, 1, "a2").await
    });
    let error = first.unwrap_err();
    assert!(error.is_transient(), "{error}");
    assert_eq!(second.unwrap(), 1);
    db.author.add(&author("after"));
    let saved = db.save_changes_async();
    two.commit_async().await.unwrap();
    saved.await.unwrap();
    assert!(one.commit_async().await.is_err());
    let names = query!(db.author.order_by(|a| a.id).select(|a| a.name)).to_list_async().await.unwrap();
    assert_eq!(names, ["a2", "b2", "c2"]);
}

#[tokio::test]
async fn a_select_ends_after_its_timeout() {
    let db = open!("timeout");
    db.source().set_command_timeout_async(std::time::Duration::from_millis(100)).await.unwrap();
    let error = db.source().sql_query::<i64>(sql!("SELECT COUNT(*) FROM information_schema.columns a, information_schema.columns b, information_schema.columns c")).to_list_async().await.unwrap_err();
    assert!(error.to_string().contains("3024"), "{error}");
}
