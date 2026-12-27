//! Generated migrations on MySQL, on the server that `LINQRS_MYSQL_URL` names, as in `mysql.rs`.
#![cfg(all(feature = "dbctx", feature = "db-mysql"))]

use linqrs::query::sqlx::MySqlConnection as Conn;

/// The columns of a table that are not computed.
const COLUMNS: &str = "SELECT column_name FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = '{table}' AND generation_expression IN ('') IS NOT FALSE ORDER BY column_name";
/// Adds a row with the key that is given.
const INSERT: &str = "INSERT INTO {table} ({columns}) VALUES ({values})";
const TEXT: &str = "CHAR";
/// Whether a migration that fails leaves the tables as they were.
const KEEPS_TABLES: bool = false;

async fn connect(name: &str) -> Option<Shared> {
    let url = std::env::var("LINQRS_MYSQL_URL").ok()?;
    let server = SharedConnection::connect_mysql(&url).await.expect("the server answers");
    server.execute_sql_async(RawSql::trusted(format!("CREATE DATABASE IF NOT EXISTS linqrs_{name}"))).await.unwrap();
    Some(SharedConnection::connect_mysql(&format!("{}/linqrs_{name}", url.trim_end_matches('/'))).await.unwrap())
}

/// The columns, constraints and indexes of all tables.
async fn catalog(conn: &Shared) -> Vec<String> {
    let mut found = texts(conn, "SELECT CONCAT_WS(' ', table_name, column_name, column_type, is_nullable, REPLACE(extra, 'DEFAULT_GENERATED', ''), CONVERT(generation_expression USING utf8mb4)) FROM information_schema.columns WHERE table_schema = DATABASE()".into()).await;
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', table_name, index_name, non_unique, seq_in_index, column_name, collation) FROM information_schema.statistics WHERE table_schema = DATABASE()".into()).await);
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', k.table_name, k.constraint_name, k.column_name, k.referenced_table_name, k.referenced_column_name, r.delete_rule) FROM information_schema.key_column_usage k JOIN information_schema.referential_constraints r ON r.constraint_schema = k.constraint_schema AND r.constraint_name = k.constraint_name WHERE k.table_schema = DATABASE()".into()).await);
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', constraint_name, CONVERT(check_clause USING utf8mb4)) FROM information_schema.check_constraints WHERE constraint_schema = DATABASE()".into()).await);
    found.sort();
    found
}

async fn defaults(conn: &Shared) -> Vec<String> {
    texts(conn, "SELECT CONCAT_WS(' ', table_name, column_name, CONVERT(column_default USING utf8mb4)) FROM information_schema.columns WHERE table_schema = DATABASE() AND column_default IS NOT NULL".into()).await
}

include!("server_common/migrations.rs");
include!("server_common/computed.rs");
