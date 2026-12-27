//! Generated migrations on SQL Server, on the server that `LINQRS_SQLSERVER_URL` names, as in `sqlserver.rs`.
#![cfg(all(feature = "dbctx", feature = "db-sqlserver"))]

use linqrs::query::SqlServerConnection as Conn;

/// The columns of a table that are not computed.
const COLUMNS: &str = "SELECT name FROM sys.columns WHERE object_id = OBJECT_ID(N'{table}') AND is_computed = 0 ORDER BY name";
/// Adds a row with the key that is given.
const INSERT: &str = "IF OBJECTPROPERTY(OBJECT_ID(N'{table}'), 'TableHasIdentity') = 1 SET IDENTITY_INSERT {table} ON; INSERT INTO {table} ({columns}) VALUES ({values}); IF OBJECTPROPERTY(OBJECT_ID(N'{table}'), 'TableHasIdentity') = 1 SET IDENTITY_INSERT {table} OFF";
const TEXT: &str = "NVARCHAR(MAX)";
/// Whether a migration that fails leaves the tables as they were.
const KEEPS_TABLES: bool = true;

async fn connect(name: &str) -> Option<Shared> {
    let url = std::env::var("LINQRS_SQLSERVER_URL").ok()?;
    let server = SharedConnection::connect_sqlserver(&url).await.expect("the server answers");
    server.execute_sql_async(RawSql::trusted(format!("IF DB_ID(N'linqrs_{name}') IS NULL BEGIN CREATE DATABASE linqrs_{name}; ALTER DATABASE linqrs_{name} SET READ_COMMITTED_SNAPSHOT ON END"))).await.unwrap();
    Some(SharedConnection::connect_sqlserver(&format!("{};Database=linqrs_{name}", url.trim_end_matches(';'))).await.unwrap())
}

/// The columns, constraints and indexes of all tables.
async fn catalog(conn: &Shared) -> Vec<String> {
    let mut found = texts(conn, "SELECT CONCAT_WS(' ', OBJECT_NAME(c.object_id), c.name, TYPE_NAME(c.user_type_id), c.max_length, c.precision, c.scale, c.is_nullable, c.is_identity, k.definition, k.is_persisted) \
        FROM sys.columns c JOIN sys.tables t ON t.object_id = c.object_id LEFT JOIN sys.computed_columns k ON k.object_id = c.object_id AND k.column_id = c.column_id".into()).await;
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', OBJECT_NAME(i.object_id), i.name, i.is_unique, i.is_primary_key, i.filter_definition, x.key_ordinal, COL_NAME(x.object_id, x.column_id), x.is_descending_key) \
        FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id JOIN sys.index_columns x ON x.object_id = i.object_id AND x.index_id = i.index_id WHERE i.name IS NOT NULL".into()).await);
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', OBJECT_NAME(k.parent_object_id), k.name, COL_NAME(x.parent_object_id, x.parent_column_id), OBJECT_NAME(k.referenced_object_id), COL_NAME(x.referenced_object_id, x.referenced_column_id), k.delete_referential_action_desc COLLATE DATABASE_DEFAULT) \
        FROM sys.foreign_keys k JOIN sys.foreign_key_columns x ON x.constraint_object_id = k.object_id".into()).await);
    found.extend(texts(conn, "SELECT CONCAT_WS(' ', OBJECT_NAME(parent_object_id), name, definition) FROM sys.check_constraints".into()).await);
    found.sort();
    found
}

async fn defaults(conn: &Shared) -> Vec<String> {
    texts(conn, "SELECT CONCAT_WS(' ', OBJECT_NAME(parent_object_id), COL_NAME(parent_object_id, parent_column_id), definition) FROM sys.default_constraints".into()).await
}

include!("server_common/migrations.rs");
// The same with the SQL of SQL Server.

// Defaults, computed columns and checks.
model! {
    fifth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "len(name) > 1"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, #[entity(default = "none")] url: String, #[entity(default = 5)] stars: i32, #[entity(default_sql = "abs(-2)")] rating: f64, #[entity(computed = "title + '!'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, #[entity(default = "empty")] body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(computed = "len(body)", stored)] size: Option<i64> }
}

// The same with other ones.
model! {
    sixth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "len(name) > 0"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs", check("CK_stars", "stars < 100"))]
    pub struct Blog { id: i64, title: String, url: Option<String>, #[entity(default = 6)] stars: i32, rating: f64, #[entity(computed = "title + '?'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, size: Option<i64>, #[entity(computed = "blog_id * 2")] sum: i64 }
}
