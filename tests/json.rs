//! JSON documents in columns, on every database. Those on a server need it, as in `postgres.rs` and `mysql.rs`.
#![cfg(all(feature = "dbctx", feature = "json"))]

#[cfg(feature = "db-sqlite-async")]
mod sqlite {
    use linqrs::query::sqlx::SqliteConnection as Conn;

    const DIALECT: &linqrs::query::Sqlite = &linqrs::query::Sqlite;

    async fn connect(_: &str) -> Option<Shared> {
        Some(SharedConnection::connect("sqlite::memory:").await.unwrap())
    }

    include!("server_common/json.rs");
}

#[cfg(feature = "db-postgres")]
mod postgres {
    use linqrs::query::sqlx::PgConnection as Conn;

    const DIALECT: &linqrs::query::Postgres = &linqrs::query::Postgres;

    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_POSTGRES_URL").ok()?;
        let conn = SharedConnection::connect_postgres(&format!("{url}?options[search_path]=linqrs_{name}")).await.expect("the server answers");
        conn.execute_sql_async(RawSql::trusted(format!("CREATE SCHEMA IF NOT EXISTS linqrs_{name}"))).await.unwrap();
        Some(conn)
    }

    include!("server_common/json.rs");
}

#[cfg(feature = "db-mysql")]
mod mysql {
    use linqrs::query::sqlx::MySqlConnection as Conn;

    const DIALECT: &linqrs::query::MySql = &linqrs::query::MySql;

    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_MYSQL_URL").ok()?;
        let server = SharedConnection::connect_mysql(&url).await.expect("the server answers");
        server.execute_sql_async(RawSql::trusted(format!("CREATE DATABASE IF NOT EXISTS linqrs_{name}"))).await.unwrap();
        Some(SharedConnection::connect_mysql(&format!("{}/linqrs_{name}", url.trim_end_matches('/'))).await.unwrap())
    }

    include!("server_common/json.rs");
}

#[cfg(feature = "db-sqlserver")]
mod sqlserver {
    use linqrs::query::SqlServerConnection as Conn;

    const DIALECT: &linqrs::query::SqlServer = &linqrs::query::SqlServer;
    async fn connect(name: &str) -> Option<Shared> {
        let url = std::env::var("LINQRS_SQLSERVER_URL").ok()?;
        let server = SharedConnection::connect_sqlserver(&url).await.expect("the server answers");
        server.execute_sql_async(RawSql::trusted(format!("IF DB_ID(N'linqrs_{name}') IS NULL BEGIN CREATE DATABASE linqrs_{name}; ALTER DATABASE linqrs_{name} SET READ_COMMITTED_SNAPSHOT ON END"))).await.unwrap();
        Some(SharedConnection::connect_sqlserver(&format!("{};Database=linqrs_{name}", url.trim_end_matches(';'))).await.unwrap())
    }

    include!("server_common/json.rs");
}
