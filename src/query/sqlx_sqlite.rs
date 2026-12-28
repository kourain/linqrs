//! [`AsyncExecutor`] for `sqlx`, with the `db-sqlite-async` feature.

use sqlx::sqlite::{SqliteArguments, SqliteRow};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, SqlitePool, TypeInfo, ValueRef};

#[cfg(feature = "dbctx")]
use super::TableSchema;
use super::sqlite_functions::{define_functions_async, is_one_write, total_changes};
use super::execute::next_item;
use super::{AsyncExecutor, AsyncStreamExecutor, QueryError, Sqlite, SqlQuery, Value};

impl AsyncExecutor for &SqlitePool {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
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

impl AsyncExecutor for &mut SqliteConnection {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        fetch_on(self, query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        execute_on(self, query).await
    }
}

/// Runs a query on `connection` and returns its rows as SQLite reads them.
fn stream_on(connection: &mut SqliteConnection, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send + '_ {
    async_stream::try_stream! {
        define_functions_async(&mut *connection, &query.sql).await?;
        let mut rows = statement(query).fetch(&mut *connection);
        while let Some(found) = next_item(rows.as_mut()).await {
            yield row(&found.map_err(QueryError::database)?)?;
        }
    }
}

impl AsyncStreamExecutor for &SqlitePool {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        async_stream::try_stream! {
            let mut connection = self.acquire().await.map_err(QueryError::database)?;
            for await values in stream_on(&mut connection, query) {
                yield values?;
            }
        }
    }
}

impl AsyncStreamExecutor for &mut SqliteConnection {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        stream_on(self, query)
    }
}

/// Runs a query on `connection` and returns its rows.
async fn fetch_on(connection: &mut SqliteConnection, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    define_functions_async(&mut *connection, &query.sql).await?;
    read(statement(query).fetch_all(connection).await)
}

/// Runs SQL, which may be several statements, on `connection` and returns the number of rows it
/// changed.
async fn execute_on(connection: &mut SqliteConnection, query: SqlQuery) -> Result<u64, QueryError> {
    define_functions_async(&mut *connection, &query.sql).await?;
    let before = if is_one_write(&query.sql) { None } else { Some(total_changes(connection).await?) };
    let changed = statement(query).execute(&mut *connection).await.map_err(QueryError::database)?.rows_affected();
    let Some(before) = before else {
        return Ok(changed);
    };
    // For a statement such as `CREATE TABLE`, the driver counts the rows of an earlier one again. The
    // difference counts those that a trigger or a foreign key changed. So the smaller number is
    // right, unless the SQL does both.
    Ok(changed.min(total_changes(connection).await?.wrapping_sub(before)))
}

/// The query with its parameters bound. The SQL text comes from the translator, which puts
/// every value in a parameter, or from the caller, who vouches for it with `sql!` or
/// `RawSql::trusted`, so it is safe to run.
fn statement(query: SqlQuery) -> sqlx::query::Query<'static, sqlx::Sqlite, SqliteArguments> {
    query.params.into_iter().fold(sqlx::query(AssertSqlSafe(query.sql)), |statement, param| match param {
        Value::Null => statement.bind(None::<i64>),
        Value::Bool(flag) => statement.bind(flag),
        Value::Int(number) => statement.bind(number),
        Value::Float(number) => statement.bind(number),
        Value::Text(text) => statement.bind(text),
        Value::Blob(bytes) => statement.bind(bytes),
    })
}

fn read(rows: Result<Vec<SqliteRow>, sqlx::Error>) -> Result<Vec<Vec<Value>>, QueryError> {
    rows.map_err(QueryError::database)?.iter().map(row).collect()
}

fn row(row: &SqliteRow) -> Result<Vec<Value>, QueryError> {
    (0..row.len()).map(|column| value(row, column).map_err(QueryError::database)).collect()
}

/// Reads a column by the storage class of its value, which SQLite chooses per row.
fn value(row: &SqliteRow, column: usize) -> Result<Value, sqlx::Error> {
    let raw = row.try_get_raw(column)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let storage = raw.type_info().name().to_owned();
    Ok(match storage.as_str() {
        "INTEGER" | "BOOLEAN" => Value::Int(row.try_get_unchecked(column)?),
        "REAL" => Value::Float(row.try_get_unchecked(column)?),
        "BLOB" => Value::Blob(row.try_get_unchecked(column)?),
        _ => Value::Text(row.try_get_unchecked(column)?),
    })
}

#[cfg(feature = "dbctx")]
mod shared {
    use std::borrow::Cow;
    use std::str::FromStr;
    use std::time::Duration;

    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::{AssertSqlSafe, Connection as _, SqliteConnection};
    use tokio::sync::Mutex;

    use super::{execute_on, fetch_on, stream_on};
    use crate::query::async_connection::{AsyncDriver, Cleanup, DriverCell, Group, end_scope};
    use crate::query::layout::Found;
    use crate::query::row::read_rows;
    use crate::query::schema::{self, FOREIGN_KEY_CHECK, FOREIGN_KEYS, FOREIGN_KEYS_OFF, FOREIGN_KEYS_ON, NEW_DATABASE, SchemaChange, Step, USE_WAL, WAL_TRIES, find_table, plain};
    use crate::query::shared::{COMMAND_TIMEOUT, Scope, Sealed};
    use crate::query::sqlite_functions::in_transaction;
    use crate::query::{Database, QueryError, SharedConnection, SharedDriver, SqlQuery, Sqlite, TableSchema, Value};

    impl Sealed for SqliteConnection {}

    impl SharedDriver for SqliteConnection {
        type Cell = Mutex<DriverCell<SqliteConnection>>;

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

    impl AsyncDriver for SqliteConnection {
        type Dialect = Sqlite;

        const ENDS_WHEN_DROPPED: bool = false;
        const BEGIN: &'static str = Scope::TRANSACTION.begin;
        const BEGIN_DEFERRED: &'static str = "BEGIN DEFERRED";

        fn dialect() -> &'static Sqlite {
            &Sqlite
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
            run(self, sql).await
        }

        fn scope(group: Group, _: bool) -> &'static Scope {
            // A savepoint outside of a transaction begins one.
            match group {
                Group::Save => &Scope::SAVE,
                Group::Batch => &Scope::BATCH,
            }
        }

        async fn has_transaction(&mut self, _: bool) -> Result<bool, QueryError> {
            in_transaction(self).await
        }

        fn timeout_sql(timeout: Duration) -> String {
            format!("PRAGMA busy_timeout = {}", timeout.as_millis().min(i32::MAX as u128))
        }

        fn is_released(error: &QueryError) -> bool {
            error.to_string().contains("no such savepoint")
        }

        async fn change_schema(shared: &SharedConnection<Self>, connection: &mut Self, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
            change_schema(shared, connection, change).await
        }

        fn find_history() -> SqlQuery {
            schema::find_history()
        }


        fn find_table(name: &str) -> SqlQuery {
            find_table(name)
        }

        async fn read_tables(&mut self) -> Result<Vec<Found>, QueryError> {
            // The same tables in memory, where the blocking driver reads them.
            let rows: Vec<String> = read_rows(self.fetch_rows(plain("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND type IN ('table', 'view', 'index') AND name NOT GLOB 'sqlite_*' ORDER BY rowid")).await?)?;
            let connection = rusqlite::Connection::open_in_memory().map_err(QueryError::database)?;
            rows.iter().try_for_each(|sql| connection.execute_batch(sql)).map_err(QueryError::database)?;
            crate::query::model_diff::found(&connection).map_err(QueryError::database)
        }
    }

    async fn run(connection: &mut SqliteConnection, sql: impl Into<Cow<'static, str>>) -> Result<(), QueryError> {
        sqlx::query(AssertSqlSafe(sql.into().into_owned())).execute(connection).await.map(drop).map_err(QueryError::database)
    }

    /// Whether the query string of a SQLite URL sets `mode`.
    fn has_mode(url: &str) -> bool {
        url.split_once('?').is_some_and(|(_, query)| query.split('&').any(|pair| pair.split('=').next() == Some("mode")))
    }

    impl SharedConnection<SqliteConnection> {
        /// Opens the SQLite database at `url`, such as `sqlite:app.db`, and shares the
        /// connection. A missing database is created, as `open` and Entity Framework do,
        /// unless the URL sets `mode`, such as `mode=ro` or `mode=rw`.
        ///
        /// ```ignore
        /// let conn = SharedConnection::connect("sqlite:app.db").await?;
        /// ```
        pub async fn connect(url: &str) -> Result<Self, QueryError> {
            let mut options = SqliteConnectOptions::from_str(url).map_err(QueryError::database)?.busy_timeout(COMMAND_TIMEOUT);
            if !has_mode(url) {
                options = options.create_if_missing(true);
            }
            SqliteConnection::connect_with(&options).await.map(Self::new).map_err(QueryError::database)
        }
    }

    /// Whether a statement failed because another connection holds a lock. The driver reports
    /// the extended code, whose low byte is `SQLITE_BUSY`.
    fn is_busy(error: &QueryError) -> bool {
        let QueryError::Database(error) = error else {
            return false;
        };
        let code = error.downcast_ref::<sqlx::Error>().and_then(sqlx::Error::as_database_error).and_then(|error| error.code());
        code.and_then(|code| code.parse::<i32>().ok()).is_some_and(|code| code & 0xFF == 5)
    }

    /// Waits until no other connection uses the database.
    async fn wait_for_others(shared: &SharedConnection<SqliteConnection>, connection: &mut SqliteConnection) -> Result<(), QueryError> {
        let cleanup = Cleanup::new(shared, &["ROLLBACK"]);
        let mut waited = run(connection, "BEGIN EXCLUSIVE").await;
        if waited.is_ok() {
            waited = run(connection, "ROLLBACK").await;
        }
        cleanup.disarm();
        waited
    }

    /// Turns on write-ahead logging in a new database, as Entity Framework does in one that it
    /// creates, so that a writer and the readers do not wait for each other. SQLite cannot do it
    /// in a transaction.
    async fn use_wal(shared: &SharedConnection<SqliteConnection>, connection: &mut SqliteConnection) -> Result<(), QueryError> {
        let mut tries = 0;
        while !in_transaction(connection).await? && !fetch_on(connection, plain(NEW_DATABASE)).await?.is_empty() {
            tries += 1;
            match run(connection, USE_WAL).await {
                Err(error) if tries < WAL_TRIES && is_busy(&error) => wait_for_others(shared, connection).await?,
                changed => return changed,
            }
        }
        Ok(())
    }

    /// Changes the schema in a transaction, or in a savepoint of the one that is open, and
    /// returns whether there was anything to change. The first table and the first migration create
    /// the database.
    async fn change_schema(shared: &SharedConnection<SqliteConnection>, connection: &mut SqliteConnection, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
        if !matches!(change, SchemaChange::DropAll(_)) {
            use_wal(shared, connection).await?;
        }
        let nested = in_transaction(connection).await?;
        let unchecked = change.turns_foreign_keys_off(nested) && fetch_on(connection, plain(FOREIGN_KEYS)).await? == [[Value::Int(1)]];
        if unchecked && nested {
            return Err(schema::foreign_keys_in_transaction());
        }
        let scope = if nested { &Scope::SCHEMA } else { &Scope::TRANSACTION };
        // Cancelled, the change is rolled back and foreign keys are enforced again.
        let cleanup = Cleanup::new(shared, if unchecked { &["ROLLBACK", FOREIGN_KEYS_ON] } else { scope.rollback });
        if unchecked {
            run(connection, FOREIGN_KEYS_OFF).await?;
        }
        run(connection, scope.begin).await?;
        let changed = match change {
            SchemaChange::Create(tables) => create_missing(connection, tables).await,
            SchemaChange::Migrate(step) => run_migration(connection, *step, unchecked).await,
            SchemaChange::Checksums(migrations) => crate::query::async_connection::record_checksums(connection, migrations).await,
            SchemaChange::DropAll(_) => drop_all(connection).await,
        };
        let changed = end_scope(connection, scope, changed).await;
        if unchecked {
            run(connection, FOREIGN_KEYS_ON).await?;
        }
        cleanup.disarm();
        changed
    }

    /// Creates those of `tables` that do not exist in the transaction that is open, and returns
    /// whether there was one: another process may have created them meanwhile.
    async fn create_missing(connection: &mut SqliteConnection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        let mut created = false;
        for table in tables {
            if fetch_on(connection, find_table(table.name())).await?.is_empty() {
                for sql in table.statements() {
                    // The names are quoted, and the entity vouches for its filters.
                    sqlx::raw_sql(AssertSqlSafe(sql.to_owned())).execute(&mut *connection).await.map_err(QueryError::database)?;
                }
                created = true;
            }
        }
        Ok(created)
    }

    /// Runs `migration` in the transaction that is open, and returns whether it did: another
    /// process may have applied it since the history was read.
    async fn run_migration(connection: &mut SqliteConnection, step: Step<'_>, unchecked: bool) -> Result<bool, QueryError> {
        execute_on(connection, schema::create_history()).await?;
        if fetch_on(connection, step.find_record(Database::Sqlite)).await?.is_empty() == step.is_back {
            return Ok(false);
        }
        // The check fails for a foreign key that refers to no key, which the script may correct.
        let broken = if unchecked { fetch_on(connection, plain(FOREIGN_KEY_CHECK)).await.unwrap_or_default() } else { Vec::new() };
        sqlx::raw_sql(step.sql()).execute(&mut *connection).await.map_err(QueryError::database)?;
        if unchecked {
            schema::check_references(broken, &fetch_on(connection, plain(FOREIGN_KEY_CHECK)).await?)?;
        }
        execute_on(connection, step.record(Database::Sqlite)).await?;
        Ok(true)
    }

    /// Drops every table and view in the transaction that is open, and returns whether there was
    /// one.
    async fn drop_all(connection: &mut SqliteConnection) -> Result<bool, QueryError> {
        let tables = read_rows(fetch_on(connection, plain(schema::TABLES)).await?)?;
        // The names are quoted.
        let script = AssertSqlSafe(schema::drop_script(&tables));
        sqlx::raw_sql(script).execute(connection).await.map_err(QueryError::database)?;
        Ok(!tables.is_empty())
    }

}
