//! Generated migrations on PostgreSQL, on the server that `LINQRS_POSTGRES_URL` names, as in `postgres.rs`.
#![cfg(all(feature = "dbctx", feature = "db-postgres"))]

use linqrs::query::sqlx::PgConnection as Conn;

/// The columns of a table that are not computed.
const COLUMNS: &str = "SELECT column_name FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = '{table}' AND generation_expression IN ('') IS NOT FALSE ORDER BY column_name";
/// Adds a row with the key that is given.
const INSERT: &str = "INSERT INTO {table} ({columns}) VALUES ({values})";
const TEXT: &str = "text";
/// Whether a migration that fails leaves the tables as they were.
const KEEPS_TABLES: bool = true;

async fn connect(name: &str) -> Option<Shared> {
    let url = std::env::var("LINQRS_POSTGRES_URL").ok()?;
    let conn = SharedConnection::connect_postgres(&format!("{url}?options[search_path]=linqrs_{name}")).await.expect("the server answers");
    conn.execute_sql_async(RawSql::trusted(format!("CREATE SCHEMA IF NOT EXISTS linqrs_{name}"))).await.unwrap();
    Some(conn)
}

/// The columns, constraints and indexes of all tables.
async fn catalog(conn: &Shared) -> Vec<String> {
    let mut found = texts(conn, "SELECT concat(c.relname, '.', a.attname, ' ', format_type(a.atttypid, a.atttypmod), CASE WHEN a.attnotnull THEN ' NOT NULL' END, ' ', a.attidentity, CASE WHEN a.attgenerated <> '' THEN pg_get_expr(d.adbin, d.adrelid) END) \
        FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind = 'r'".into()).await;
    found.extend(texts(conn, "SELECT concat(conrelid::regclass, ' ', conname, ' ', pg_get_constraintdef(oid)) FROM pg_constraint WHERE connamespace = current_schema()::regnamespace AND contype <> 'n'".into()).await);
    found.extend(texts(conn, "SELECT replace(indexdef, schemaname || '.', '') FROM pg_indexes WHERE schemaname = current_schema()".into()).await);
    found.sort();
    found
}

async fn defaults(conn: &Shared) -> Vec<String> {
    texts(conn, "SELECT concat(table_name, '.', column_name, ' ', column_default) FROM information_schema.columns WHERE table_schema = current_schema() AND column_default IS NOT NULL".into()).await
}

include!("server_common/migrations.rs");
include!("server_common/computed.rs");
