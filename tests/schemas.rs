//! Tables in schemas, `#[entity(schema = "sales")]`, on every database. Those on a server need it, as in `postgres.rs` and
//! `mysql.rs`. SQLite and MySQL have no schemas in a database, and leave them out.
#![cfg(feature = "sql")]

use linqrs::query;
use linqrs::query::{Entity, MySql, Postgres, SqlServer, Sqlite};

#[derive(Entity)]
#[entity(table = "orders", schema = "sales")]
struct Sale {
    id: i64,
    total: i32,
}

#[derive(Entity)]
#[entity(table = "orders", schema = "old.data")]
struct Archived {
    id: i64,
    total: i32,
}

#[derive(Entity)]
#[entity(table = "a.b")]
struct Dotted {
    id: i64,
}

#[test]
fn sql_with_schemas() {
    assert_eq!((Sale::TABLE, Archived::TABLE, Dotted::TABLE), ("sales.orders", "old..data.orders", "a..b"));
    let sales = query!(Sale::query().where_(|s| s.total > 1).select(|s| s.id));
    assert_eq!(sales.to_sql(&Postgres).sql, r#"SELECT "id" FROM "sales"."orders" WHERE "total" > $1"#);
    assert_eq!(sales.to_sql(&SqlServer).sql, "SELECT [id] FROM [sales].[orders] WHERE [total] > @P1");
    assert_eq!(sales.to_sql(&MySql).sql, "SELECT `id` FROM `orders` WHERE `total` > ?");
    assert_eq!(sales.to_sql(&Sqlite).sql, r#"SELECT "id" FROM "orders" WHERE "total" > ?"#);
    assert_eq!(Dotted::query().to_sql(&Postgres).sql, r#"SELECT "id" FROM "a.b""#);
    // Beside another table of the same name, each has its own alias.
    let both = query!(Sale::query().where_(|s| Archived::query().where_(|a| a.id == s.id).any()).select(|s| s.id));
    assert_eq!(both.to_sql(&Postgres).sql, r#"SELECT "id" FROM "sales"."orders" WHERE EXISTS (SELECT 1 FROM "old.data"."orders" AS "t0" WHERE "t0"."id" = "orders"."id")"#);
    assert_eq!(Sale::query().to_delete_sql(&Postgres).sql, r#"DELETE FROM "sales"."orders""#);
    assert_eq!(query!(Sale::query().to_update_sql(&SqlServer, |s| s.total.set(1))).sql, "UPDATE [sales].[orders] SET [total] = @P1");
}

#[cfg(feature = "sea-query")]
#[test]
fn sea_query_has_them_too() {
    use linqrs::query::SeaQuery;
    let sql = query!(Sale::query().join(Archived::query(), |s| s.id, |a| a.id)).translate(&SeaQuery).to_string(sea_query::PostgresQueryBuilder);
    assert!(sql.contains(r#"FROM "sales"."orders" AS "j0" INNER JOIN "old.data"."orders" AS "j1""#), "{sql}");
}

#[cfg(feature = "dbctx")]
#[test]
fn tables_with_schemas() {
    use linqrs::query::{Database, TableSchema};
    let table = TableSchema::of::<Sale>();
    assert_eq!(table.name(), "sales.orders");
    assert!(table.create_sql().starts_with(r#"CREATE TABLE IF NOT EXISTS "orders" ("id" INTEGER NOT NULL CONSTRAINT "PK_orders" PRIMARY KEY"#));
    assert!(table.for_database(Database::Postgres).create_sql().starts_with(r#"CREATE TABLE IF NOT EXISTS "sales"."orders" ("id" bigint"#));
    let sql = table.for_database(Database::SqlServer);
    assert!(sql.create_sql().starts_with("CREATE TABLE [sales].[orders] (") && sql.create_sql().contains("[PK_orders]"), "{}", sql.create_sql());
}

/// Two tables that only differ in their schema would be one.
#[cfg(all(feature = "dbctx", feature = "db-sqlite"))]
#[test]
fn sqlite_tells_no_schemas_apart() {
    use linqrs::query::{DbContext, SharedConnection, Table};

    #[derive(DbContext)]
    struct Both {
        sale: Table<Sale, SharedConnection<rusqlite::Connection>>,
        archived: Table<Archived, SharedConnection<rusqlite::Connection>>,
    }

    let db = Both::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    for error in [db.ensure_created().unwrap_err(), Both::has_pending_model_changes(&[]).unwrap_err()] {
        assert!(error.to_string().contains("`sales.orders` and `old..data.orders` are one table"), "{error}");
    }
}

#[cfg(all(feature = "dbctx", feature = "db-sqlite-async"))]
mod sqlite {
    use linqrs::query::sqlx::SqliteConnection as Conn;
    const HAS_SCHEMAS: bool = false;

    async fn connect(_: &str) -> Option<Shared> {
        Some(SharedConnection::connect("sqlite::memory:").await.unwrap())
    }

    include!("server_common/schemas.rs");
}

#[cfg(all(feature = "dbctx", feature = "db-postgres"))]
mod postgres {
    use linqrs::query::sqlx::PgConnection as Conn;
    const HAS_SCHEMAS: bool = true;

    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_POSTGRES_URL").ok()?;
        let conn = SharedConnection::connect_postgres(&format!("{url}?options[search_path]=linqrs_{name}")).await.expect("the server answers");
        conn.execute_sql_async(RawSql::trusted(format!("CREATE SCHEMA IF NOT EXISTS linqrs_{name}"))).await.unwrap();
        Some(conn)
    }

    include!("server_common/schemas.rs");
}

#[cfg(all(feature = "dbctx", feature = "db-mysql"))]
mod mysql {
    use linqrs::query::sqlx::MySqlConnection as Conn;
    const HAS_SCHEMAS: bool = false;

    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_MYSQL_URL").ok()?;
        let server = SharedConnection::connect_mysql(&url).await.expect("the server answers");
        server.execute_sql_async(RawSql::trusted(format!("CREATE DATABASE IF NOT EXISTS linqrs_{name}"))).await.unwrap();
        Some(SharedConnection::connect_mysql(&format!("{}/linqrs_{name}", url.trim_end_matches('/'))).await.unwrap())
    }

    include!("server_common/schemas.rs");
}

#[cfg(all(feature = "dbctx", feature = "db-sqlserver"))]
mod sqlserver {
    use linqrs::query::SqlServerConnection as Conn;
    const HAS_SCHEMAS: bool = true;

    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_SQLSERVER_URL").ok()?;
        let server = SharedConnection::connect_sqlserver(&url).await.expect("the server answers");
        server.execute_sql_async(RawSql::trusted(format!("IF DB_ID(N'linqrs_{name}') IS NULL BEGIN CREATE DATABASE linqrs_{name}; ALTER DATABASE linqrs_{name} SET READ_COMMITTED_SNAPSHOT ON END"))).await.unwrap();
        Some(SharedConnection::connect_sqlserver(&format!("{};Database=linqrs_{name}", url.trim_end_matches(';'))).await.unwrap())
    }

    include!("server_common/schemas.rs");
}
