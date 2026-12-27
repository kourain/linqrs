//! PostgreSQL through `sqlx`.

use sqlx::encode::{Encode, IsNull};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgArguments, PgConnection, PgPool, PgRow, PgTypeInfo};
use sqlx::{Arguments as _, AssertSqlSafe, Either, Executor as _, Row, SqlSafeStr, Statement as _, Type, ValueRef as _};

use super::execute::next_item;
use super::postgres_values::{announced, decode, encode, oid};
#[cfg(feature = "dbctx")]
use super::TableSchema;
use super::{AsyncExecutor, AsyncStreamExecutor, Postgres, QueryError, SqlQuery, Value};

/// A parameter in the bytes of its type.
struct Param {
    bytes: Option<Vec<u8>>,
    ty: PgTypeInfo,
}

impl Type<sqlx::Postgres> for Param {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(Oid(oid::UNKNOWN))
    }
}

impl Encode<'_, sqlx::Postgres> for Param {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, sqlx::error::BoxDynError> {
        Ok(match &self.bytes {
            Some(bytes) => {
                buffer.extend_from_slice(bytes);
                IsNull::No
            }
            None => IsNull::Yes,
        })
    }

    fn produces(&self) -> Option<PgTypeInfo> {
        Some(self.ty.clone())
    }
}

/// The parameters of `query` for its statement, whose types the server tells: a text may be a date, a GUID or a decimal
/// there. The connection keeps its statements, so that it asks once for each.
async fn bind(connection: &mut PgConnection, query: &SqlQuery) -> Result<PgArguments, QueryError> {
    let mut arguments = PgArguments::default();
    if query.params.is_empty() {
        return Ok(arguments);
    }
    let announced: Vec<PgTypeInfo> = query.params.iter().map(|value| PgTypeInfo::with_oid(Oid(announced(value)))).collect();
    let statement = connection.prepare_with(AssertSqlSafe(query.sql.clone()).into_sql_str(), &announced).await.map_err(QueryError::database)?;
    let types: &[PgTypeInfo] = match statement.parameters() {
        Some(Either::Left(types)) => types,
        _ => &announced,
    };
    if types.len() != query.params.len() {
        return Err(QueryError::database(format!("the statement has {} parameters and {} values", types.len(), query.params.len())));
    }
    for (value, ty) in query.params.iter().zip(types) {
        let number = ty.oid().map_or(oid::UNKNOWN, |oid| oid.0);
        arguments.add(Param { bytes: encode(value, number)?, ty: ty.clone() }).map_err(QueryError::database)?;
    }
    Ok(arguments)
}

fn row(row: &PgRow) -> Result<Vec<Value>, QueryError> {
    (0..row.len())
        .map(|column| {
            let raw = row.try_get_raw(column).map_err(QueryError::database)?;
            if raw.is_null() {
                return Ok(Value::Null);
            }
            let number = raw.type_info().oid().map_or(oid::UNKNOWN, |oid| oid.0);
            decode(raw.as_bytes().map_err(QueryError::database)?, number)
        })
        .collect()
}

/// Runs a query on `connection` and returns its rows as the server sends them.
fn stream_on(connection: &mut PgConnection, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send + '_ {
    async_stream::try_stream! {
        let arguments = bind(&mut *connection, &query).await?;
        let mut rows = sqlx::query_with(AssertSqlSafe(query.sql), arguments).fetch(&mut *connection);
        while let Some(found) = next_item(rows.as_mut()).await {
            yield row(&found.map_err(QueryError::database)?)?;
        }
    }
}

/// Runs a query on `connection` and returns its rows.
async fn fetch_on(connection: &mut PgConnection, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    let arguments = bind(&mut *connection, &query).await?;
    let rows = sqlx::query_with(AssertSqlSafe(query.sql), arguments).fetch_all(connection).await;
    rows.map_err(QueryError::database)?.iter().map(row).collect()
}

/// Runs SQL on `connection` and returns the number of rows it changed. Without parameters, it may be several
/// statements.
async fn execute_on(connection: &mut PgConnection, query: SqlQuery) -> Result<u64, QueryError> {
    let done = if query.params.is_empty() {
        sqlx::raw_sql(AssertSqlSafe(query.sql)).execute(connection).await
    } else {
        let arguments = bind(&mut *connection, &query).await?;
        sqlx::query_with(AssertSqlSafe(query.sql), arguments).execute(connection).await
    };
    Ok(done.map_err(QueryError::database)?.rows_affected())
}

impl AsyncExecutor for &PgPool {
    type Dialect = Postgres;

    fn dialect(&self) -> &Postgres {
        &Postgres
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        let mut connection = self.acquire().await.map_err(QueryError::database)?;
        fetch_on(&mut connection, query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        let mut connection = self.acquire().await.map_err(QueryError::database)?;
        execute_on(&mut connection, query).await
    }

    #[cfg(feature = "dbctx")]
    async fn create_tables(self, tables: Vec<TableSchema>) -> Result<bool, QueryError> {
        // The transaction needs one connection, which is closed when this is cancelled.
        let connection = super::SharedConnection::acquire(self).await?;
        (&connection).create_tables(tables).await
    }
}

impl AsyncExecutor for &mut PgConnection {
    type Dialect = Postgres;

    fn dialect(&self) -> &Postgres {
        &Postgres
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        fetch_on(self, query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        execute_on(self, query).await
    }
}

impl AsyncStreamExecutor for &PgPool {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        async_stream::try_stream! {
            let mut connection = self.acquire().await.map_err(QueryError::database)?;
            for await values in stream_on(&mut connection, query) {
                yield values?;
            }
        }
    }
}

impl AsyncStreamExecutor for &mut PgConnection {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        stream_on(self, query)
    }
}

#[cfg(feature = "dbctx")]
mod shared {
    use std::borrow::Cow;
    use std::time::Duration;

    use sqlx::postgres::{PgConnectOptions, PgConnection};
    use sqlx::{AssertSqlSafe, Connection as _};
    use tokio::sync::Mutex;

    use super::{execute_on, fetch_on, stream_on};
    use crate::query::async_connection::{AsyncDriver, Cleanup, DriverCell, Group, end_scope};
    use crate::query::row::read_rows;
    use crate::query::schema::{SchemaChange, plain, quote};
    use crate::query::shared::{COMMAND_TIMEOUT, Scope, Sealed};
    use crate::query::{BlockingConnection, Database, Migration, Postgres, QueryError, SharedConnection, SharedDriver, SqlQuery, TableSchema, Value};

    const TRANSACTION: Scope = Scope {
        begin: "BEGIN",
        commit: "COMMIT",
        rollback: &["ROLLBACK"],
    };

    /// Only one connection at a time changes the schema: two that create one table at once would fail. The number is
    /// this crate's own, and the lock goes with the transaction.
    const LOCK: &str = "SELECT pg_advisory_xact_lock(7813420951826402)";

    /// The tables, views and materialized views of the schema that the connection uses, without those of an
    /// extension.
    const RELATIONS: &str = "SELECT CASE c.relkind WHEN 'v' THEN 'VIEW' WHEN 'm' THEN 'MATERIALIZED VIEW' WHEN 'f' THEN 'FOREIGN TABLE' ELSE 'TABLE' END, c.relname::text \
         FROM pg_catalog.pg_class c WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition \
         AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e') ORDER BY c.relkind DESC, c.oid DESC";

    impl Sealed for PgConnection {}

    impl SharedDriver for PgConnection {
        const DATABASE: Database = Database::Postgres;

        type Cell = Mutex<DriverCell<PgConnection>>;

        fn into_cell(self) -> Self::Cell {
            Mutex::new(DriverCell::Owned(self))
        }

        fn abandon_transaction(shared: &SharedConnection<Self>) {
            shared.roll_back_later();
        }

        fn release(cell: &mut Self::Cell, dirty: bool) {
            cell.get_mut().release(dirty);
        }
    }

    impl AsyncDriver for PgConnection {
        type Dialect = Postgres;

        const ENDS_WHEN_DROPPED: bool = true;
        const MOST_PARAMETERS: usize = 65_535;
        const BEGIN: &'static str = TRANSACTION.begin;
        const BEGIN_DEFERRED: &'static str = "BEGIN ISOLATION LEVEL REPEATABLE READ";
        // After an error, the server answers `COMMIT` with a rollback and without an error of its own.
        const COMMIT: &'static str = "SELECT 1; COMMIT";

        fn dialect() -> &'static Postgres {
            &Postgres
        }

        async fn fetch_rows(&mut self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            fetch_on(self, query).await
        }

        async fn execute_query(&mut self, query: SqlQuery) -> Result<u64, QueryError> {
            execute_on(self, query).await
        }

        fn stream_rows(&mut self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
            stream_on(self, query)
        }

        async fn run(&mut self, sql: Cow<'static, str>) -> Result<(), QueryError> {
            sqlx::raw_sql(AssertSqlSafe(sql.into_owned())).execute(self).await.map(drop).map_err(QueryError::database)
        }

        fn scope(group: Group, in_transaction: bool) -> &'static Scope {
            match group {
                _ if !in_transaction => &TRANSACTION,
                Group::Save => &Scope::SAVE,
                Group::Batch => &Scope::BATCH,
            }
        }

        async fn has_transaction(&mut self, known: bool) -> Result<bool, QueryError> {
            Ok(known)
        }

        fn timeout_sql(timeout: Duration) -> String {
            format!("SET statement_timeout = {}", timeout.as_millis().min(i32::MAX as u128))
        }

        async fn change_schema(shared: &SharedConnection<Self>, connection: &mut Self, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
            let scope = if shared.is_transaction_open() { &Scope::SCHEMA } else { &TRANSACTION };
            let cleanup = Cleanup::new(shared, scope.rollback);
            connection.run(scope.begin.into()).await?;
            let changed = apply(connection, change).await;
            let changed = end_scope(connection, scope, changed).await;
            cleanup.disarm();
            // The server refuses a statement that it prepared for columns of other types.
            connection.clear_cached_statements().await.map_err(QueryError::database)?;
            changed
        }

        fn find_history() -> SqlQuery {
            Self::find_table(super::super::entity::HISTORY_TABLE)
        }

        fn read_history() -> SqlQuery {
            plain(r#"SELECT "id" FROM "__linqrs_migrations" ORDER BY "position""#)
        }

        fn find_table(name: &str) -> SqlQuery {
            SqlQuery {
                sql: "SELECT 1 FROM pg_catalog.pg_class WHERE relname = $1 AND relnamespace = current_schema()::regnamespace AND relkind IN ('r', 'p', 'v', 'm', 'f')".to_owned(),
                params: vec![Value::Text(name.to_owned())],
            }
        }
    }

    /// Makes `change` in the transaction that is open.
    async fn apply(connection: &mut PgConnection, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
        connection.run(LOCK.into()).await?;
        match change {
            SchemaChange::Create(tables) => create_missing(connection, tables).await,
            SchemaChange::Migrate(migration) => run_migration(connection, migration).await,
            SchemaChange::DropAll => drop_all(connection).await,
        }
    }

    async fn create_missing(connection: &mut PgConnection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        let mut missing = Vec::new();
        for table in tables {
            if connection.fetch_rows(PgConnection::find_table(table.name())).await?.is_empty() {
                missing.push(table.for_database(Database::Postgres));
            }
        }
        // Two tables may refer to each other, and a constraint needs the other table.
        for sql in missing.iter().flat_map(|table| table.statements()).chain(missing.iter().flat_map(|table| table.constraint_sql()).map(String::as_str)) {
            connection.run(sql.to_owned().into()).await?;
        }
        Ok(!missing.is_empty())
    }

    async fn run_migration(connection: &mut PgConnection, migration: &Migration) -> Result<bool, QueryError> {
        connection
            .run(r#"CREATE TABLE IF NOT EXISTS "__linqrs_migrations" ("id" text NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "position" bigint GENERATED ALWAYS AS IDENTITY, "applied_at" timestamp with time zone NOT NULL DEFAULT now())"#.into())
            .await?;
        let id = || vec![Value::Text(migration.id().to_owned())];
        if !connection.fetch_rows(SqlQuery { sql: r#"SELECT 1 FROM "__linqrs_migrations" WHERE "id" = $1"#.to_owned(), params: id() }).await?.is_empty() {
            return Ok(false);
        }
        connection.run(migration.sql().into()).await?;
        connection.execute_query(SqlQuery { sql: r#"INSERT INTO "__linqrs_migrations" ("id") VALUES ($1)"#.to_owned(), params: id() }).await?;
        Ok(true)
    }

    async fn drop_all(connection: &mut PgConnection) -> Result<bool, QueryError> {
        let relations: Vec<(String, String)> = read_rows(connection.fetch_rows(plain(RELATIONS)).await?)?;
        for (kind, name) in &relations {
            // One that depended on another one is gone with it.
            connection.run(format!("DROP {kind} IF EXISTS {} CASCADE", quote(name)).into()).await?;
        }
        Ok(!relations.is_empty())
    }

    impl BlockingConnection<PgConnection> {
        /// Connects to the PostgreSQL database at `url` for a blocking program. See
        /// [`connect_postgres`](SharedConnection::connect_postgres).
        ///
        /// ```ignore
        /// let conn = BlockingConnection::open_postgres("postgres://localhost/shop")?;
        /// ```
        pub fn open_postgres(url: &str) -> Result<Self, QueryError> {
            Self::connect(SharedConnection::connect_postgres(url))
        }
    }

    impl SharedConnection<PgConnection> {
        /// Connects to the PostgreSQL database at `url`, such as `postgres://user:password@localhost/shop`, and shares the
        /// connection, like `UseNpgsql(...)`. The database has to be there. A statement may take 30 seconds, as in Entity
        /// Framework, unless the URL sets a `statement_timeout`, as in `?options[statement_timeout]=5min`.
        ///
        /// ```ignore
        /// let conn = SharedConnection::connect_postgres("postgres://localhost/shop").await?;
        /// ```
        pub async fn connect_postgres(url: &str) -> Result<Self, QueryError> {
            let options: PgConnectOptions = url.parse().map_err(QueryError::database)?;
            let has_timeout = options.get_options().is_some_and(|options| options.contains("statement_timeout"));
            let mut connection = PgConnection::connect_with(&options).await.map_err(QueryError::database)?;
            if !has_timeout {
                connection.run(PgConnection::timeout_sql(COMMAND_TIMEOUT).into()).await?;
            }
            Ok(Self::new(connection))
        }
    }
}
