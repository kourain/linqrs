//! SQL Server, on the server that `LINQRS_SQLSERVER_URL` names with an ADO.NET connection string without a database, such as
//! `Server=(localdb)\linqrs;Trusted_Connection=True`. Every test has a database of its own there, whose name begins with
//! `linqrs_`. Without the variable, the tests do nothing.
#![cfg(all(feature = "dbctx", feature = "db-sqlserver", feature = "time", feature = "uuid", feature = "rust_decimal", feature = "enumflags2"))]

use linqrs::query::SqlServerConnection as Conn;
use linqrs::query::{BlockingConnection, RawSql, SqlServer, SqlServerPool};

const DIALECT: &SqlServer = &SqlServer;
const RETYPE: &str = "ALTER TABLE things ALTER COLUMN name nvarchar(max)";

/// The connection strings of the server and of the database `name`.
fn urls(name: &str) -> Option<(String, String)> {
    let url = std::env::var("LINQRS_SQLSERVER_URL").ok()?;
    let database = format!("{};Database=linqrs_{name}", url.trim_end_matches(';'));
    Some((url, database))
}

fn create(name: &str) -> RawSql {
    RawSql::trusted(format!("IF DB_ID(N'linqrs_{name}') IS NULL BEGIN CREATE DATABASE linqrs_{name}; ALTER DATABASE linqrs_{name} SET READ_COMMITTED_SNAPSHOT ON END"))
}

async fn connect(name: &str) -> Option<Shared> {
    let (server, database) = urls(name)?;
    SharedConnection::connect_sqlserver(&server).await.expect("the server answers").execute_sql_async(create(name)).await.unwrap();
    Some(SharedConnection::connect_sqlserver(&database).await.unwrap())
}

fn block(name: &str) -> Option<BlockingConnection<Conn>> {
    let (server, database) = urls(name)?;
    BlockingConnection::open_sqlserver(&server).unwrap().execute_sql(create(name)).unwrap();
    Some(BlockingConnection::open_sqlserver(&database).unwrap())
}

async fn pool(name: &str) -> SqlServerPool {
    SqlServerPool::with_max_connections(urls(name).unwrap().1, 3)
}

async fn acquire(pool: &SqlServerPool) -> Shared {
    SharedConnection::acquire_sqlserver(pool).await.unwrap()
}

include!("server_common/suite.rs");

/// What only SQL Server has: types, texts without case, and limits.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "documents")]
struct Document {
    #[entity(key, sql_type = "varchar(20)")]
    code: String,
    #[entity(sql_type = "money")]
    price: Decimal,
    #[entity(sql_type = "datetime")]
    old: PlainDateTime,
    #[entity(sql_type = "datetimeoffset(3)")]
    at: OffsetDateTime,
    #[entity(sql_type = "time(0)")]
    clock: Time,
    #[entity(sql_type = "nchar(3)")]
    unit: String,
    fine: PlainDateTime,
    #[entity(unique)]
    label: Option<String>,
}

#[derive(DbContext)]
struct Documents<S: DataSource> {
    document: Table<Document, S>,
}

#[tokio::test]
async fn types_and_texts_of_sqlserver() {
    let Some(conn) = connect("documents").await else {
        return;
    };
    let db = Documents::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    let document = |code: &str| Document {
        code: code.into(),
        price: Decimal::new(123_456, 4),
        old: datetime!(2024-03-10 03:30:00.997),
        at: datetime!(2024-03-10 03:30:00.007 +07:00),
        clock: time!(23:59:58),
        unit: "kgs".into(),
        fine: datetime!(1753-01-01 00:00:00.000_000_1),
        label: None,
    };
    // Several rows without a value in a unique index, as in Entity Framework.
    db.document.add_range(&[document("Ab"), document("[a-c]%_ "), document("x")]);
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    let read = query!(db.document.where_(|d| d.code == "aB")).to_list_async().await.unwrap();
    assert_eq!(read, [document("Ab")]);
    assert_eq!(read[0].at.offset().whole_hours(), 7, "the offset stays");
    // `[`, `%` and `_` are letters, and a space at the end counts for the length.
    for part in ["[a", "%_", "_ "] {
        assert_eq!(query!(db.document.where_(|d| d.code.contains(part)).select(|d| d.code)).to_list_async().await.unwrap(), ["[a-c]%_ "], "{part}");
    }
    assert_eq!(query!(db.document.where_(|d| d.code.len() == 8 && d.code.ends_with("_ ")).count()).execute_async().await.unwrap(), 1);
    assert_eq!(query!(db.document.where_(|d| d.code.contains("")).count()).execute_async().await.unwrap(), 3);
    // Pages with an order, without one, of distinct rows and with nothing.
    assert_eq!(query!(db.document.order_by(|d| d.code).skip(1).take(1).select(|d| d.code)).to_list_async().await.unwrap(), ["Ab"]);
    assert_eq!(db.document.skip(1).to_list_async().await.unwrap().len(), 2);
    assert_eq!(query!(db.document.select(|d| d.unit).distinct().skip(0).take(5)).to_list_async().await.unwrap(), ["kgs"]);
    assert_eq!(db.document.skip(1).take(0).to_list_async().await.unwrap(), []);
    assert_eq!(query!(db.document.order_by(|d| d.code).then_by(|d| d.code).take(2)).count_async().await.unwrap(), 2);
    let error = db.execute_sql_async(sql!("SELECT * FROM documents WHERE price = {} FOR nothing", 1)).await.unwrap_err();
    assert!(error.to_string().contains("code: 102") && !error.is_transient(), "{error}");
}

/// A key of the program goes into a column that the database numbers, one row or many.
#[tokio::test]
async fn keys_may_be_chosen() {
    let db = open!("chosen");
    for id in [50, 60] {
        db.author.add(&Author { id, name: format!("author {id}") });
    }
    db.author.add_range(&(100..120).map(|id| Author { id, name: format!("author {id}") }).collect::<Vec<_>>());
    db.author.add(&author("numbered"));
    assert_eq!(db.save_changes_async().await.unwrap(), 23);
    let ids = query!(db.author.order_by(|a| a.id).select(|a| a.id)).to_list_async().await.unwrap();
    assert_eq!((ids[0], ids[1], ids[2], ids[22]), (50, 60, 100, 120));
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
    db.execute_sql_async(sql!("SET DEADLOCK_PRIORITY LOW; SELECT 1")).await.unwrap();
    other.execute_sql_async(RawSql::trusted("SET DEADLOCK_PRIORITY HIGH\nGO\nSELECT 1")).await.unwrap();
    set(&other, 2, "b2").await.unwrap();
    set(&db, 1, "a1").await.unwrap();
    let (first, second) = tokio::join!(set(&db, 2, "b1"), async {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        set(&other, 1, "a2").await
    });
    let error = first.unwrap_err();
    assert!(error.is_transient(), "{error}");
    assert_eq!(second.unwrap(), 1);
    // Nothing runs in the name of the transaction that is no more.
    db.author.add(&author("after"));
    let refused = db.save_changes_async().await.unwrap_err();
    assert!(refused.to_string().contains("the server has rolled the transaction back"), "{refused}");
    two.commit_async().await.unwrap();
    assert!(one.commit_async().await.is_err());
    let names = query!(db.author.order_by(|a| a.id).select(|a| a.name)).to_list_async().await.unwrap();
    assert_eq!(names, ["a2", "b2", "c"]);
    // The change still waits, and goes now.
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
}

/// Some errors end a transaction, and others only their statement.
#[tokio::test]
async fn an_error_may_end_the_transaction() {
    let db = open!("ended");
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("one"));
    db.save_changes_async().await.unwrap();
    assert!(db.execute_sql_async(sql!("INSERT INTO authors (name) VALUES ('one')")).await.is_err());
    assert_eq!(db.author.count_async().await.unwrap(), 1, "the statement alone has failed");
    assert!(db.execute_sql_async(sql!("SELECT CAST('x' AS int)")).await.is_err());
    assert!(db.author.count_async().await.is_err());
    transaction.rollback_async().await.unwrap();
    assert_eq!(db.author.count_async().await.unwrap(), 0);
}

#[tokio::test]
async fn a_statement_ends_after_its_timeout() {
    let db = open!("timeout");
    db.source().set_command_timeout_async(std::time::Duration::from_millis(300)).await.unwrap();
    let start = std::time::Instant::now();
    let error = db.execute_sql_async(sql!("WAITFOR DELAY '00:00:20'")).await.unwrap_err();
    assert!(error.to_string().contains("longer than"), "{error}");
    assert!(start.elapsed().as_secs() < 10);
    // The connection goes on, also in a transaction.
    let transaction = db.begin_transaction_async().await.unwrap();
    db.author.add(&author("kept"));
    db.save_changes_async().await.unwrap();
    for sql in ["WAITFOR DELAY '00:00:20'", "WAITFOR DELAY '00:00:20'; SELECT 1", "DECLARE @n bigint = 0; WHILE 1 = 1 SET @n += 1"] {
        assert!(db.execute_sql_async(RawSql::trusted(sql)).await.unwrap_err().to_string().contains("longer than"), "{sql}");
        assert_eq!(db.author.count_async().await.unwrap(), 1, "each answer is the one to its question");
        let rows: Result<Vec<i64>, _> = futures_util::TryStreamExt::try_collect(db.source().sql_query::<i64>(sql!("SELECT COUNT_BIG(*) FROM sys.all_columns a CROSS JOIN sys.all_columns b CROSS JOIN sys.all_columns c")).as_stream()).await;
        assert!(rows.unwrap_err().to_string().contains("longer than"));
        assert_eq!(query!(db.author.select(|a| a.name)).to_list_async().await.unwrap(), ["kept"]);
    }
    transaction.commit_async().await.unwrap();
    assert_eq!(db.author.count_async().await.unwrap(), 1);
}

/// What a request leaves on a connection of a pool is gone for the next one, and as many as the pool has work at once.
#[tokio::test]
async fn a_pool_gives_clean_connections() {
    let db = open!("pooled");
    let pool = pool("pooled").await;
    let mut tasks = Vec::new();
    for number in 0..12 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let request = Db::new(acquire(&pool).await, false);
            let transaction = request.begin_transaction_async().await.unwrap();
            request.author.add(&author(&format!("author {number}")));
            request.save_changes_async().await.unwrap();
            if number % 2 == 0 {
                transaction.commit_async().await.unwrap();
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(db.author.count_async().await.unwrap(), 6);
}
