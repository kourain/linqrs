//! [`AsyncExecutor`] for `sqlx`, with the `db-sqlite-async` feature.

use sqlx::sqlite::{SqliteArguments, SqliteRow};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, SqlitePool, TypeInfo, ValueRef};

use super::sqlite_functions::{define_math_async, needs_math};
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
        if needs_math(&query.sql) {
            define_math_async(&mut *connection).await?;
        }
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
    if needs_math(&query.sql) {
        define_math_async(&mut *connection).await?;
    }
    read(statement(query).fetch_all(connection).await)
}

/// Runs a statement without rows on `connection` and returns the number of rows it changed.
async fn execute_on(connection: &mut SqliteConnection, query: SqlQuery) -> Result<u64, QueryError> {
    if needs_math(&query.sql) {
        define_math_async(&mut *connection).await?;
    }
    statement(query).execute(connection).await.map(|done| done.rows_affected()).map_err(QueryError::database)
}

/// The query with its parameters bound. The SQL text comes from the translator, which puts
/// every value in a parameter, so it is safe to run.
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
    use std::ops::{Deref, DerefMut};
    use std::str::FromStr;
    use std::sync::Arc;

    use sqlx::pool::PoolConnection;
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::{Connection as _, SqliteConnection, SqlitePool};
    use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};

    use super::{execute_on, fetch_on, stream_on};
    use crate::query::execute::rows;
    use crate::query::schema::{APPLIED, HISTORY, RECORD};
    use crate::query::shared::Sealed;
    use crate::query::tracker::TransactionEnd;
    use crate::query::{AsyncContext, AsyncExecutor, AsyncStreamExecutor, Batch, Migration, QueryError, SharedConnection, SharedDriver, SharedTransaction, Sqlite, SqlQuery, Value};

    /// A connection of its own, or one borrowed from a pool and given back when the last
    /// clone of the [`SharedConnection`] is dropped.
    #[doc(hidden)]
    pub enum SqliteCell {
        Owned(SqliteConnection),
        Pooled(PoolConnection<sqlx::Sqlite>),
    }

    impl Deref for SqliteCell {
        type Target = SqliteConnection;

        fn deref(&self) -> &SqliteConnection {
            match self {
                SqliteCell::Owned(connection) => connection,
                SqliteCell::Pooled(connection) => connection,
            }
        }
    }

    impl DerefMut for SqliteCell {
        fn deref_mut(&mut self) -> &mut SqliteConnection {
            match self {
                SqliteCell::Owned(connection) => connection,
                SqliteCell::Pooled(connection) => connection,
            }
        }
    }

    impl Sealed for SqliteConnection {}

    impl SharedDriver for SqliteConnection {
        type Cell = Mutex<SqliteCell>;

        fn into_cell(self) -> Mutex<SqliteCell> {
            Mutex::new(SqliteCell::Owned(self))
        }

        fn abandon_transaction(shared: &SharedConnection<Self>) {
            // `Drop` cannot wait for the database: the next use of the connection rolls back.
            shared.defer(&["ROLLBACK"]);
            shared.set_transaction_open(false);
        }

        fn release(cell: &mut Mutex<SqliteCell>, dirty: bool) {
            // A pooled connection that may still be in a transaction must not go back to the
            // pool, where the next user would write into that transaction.
            if dirty && let SqliteCell::Pooled(connection) = cell.get_mut() {
                connection.close_on_drop();
            }
        }
    }

    async fn run(connection: &mut SqliteConnection, sql: &'static str) -> Result<(), QueryError> {
        sqlx::query(sql).execute(connection).await.map(drop).map_err(QueryError::database)
    }

    /// Statements that undo an operation when its future is dropped before it ends: they run
    /// on the next use of the connection.
    struct Cleanup<'a> {
        connection: &'a SharedConnection<SqliteConnection>,
        statements: &'static [&'static str],
    }

    impl<'a> Cleanup<'a> {
        fn new(connection: &'a SharedConnection<SqliteConnection>, statements: &'static [&'static str]) -> Self {
            Cleanup { connection, statements }
        }

        /// The operation ended: nothing is left to undo.
        fn disarm(mut self) {
            self.statements = &[];
        }
    }

    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if !self.statements.is_empty() {
                self.connection.defer(self.statements);
            }
        }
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
            let mut options = SqliteConnectOptions::from_str(url).map_err(QueryError::database)?;
            if !has_mode(url) {
                options = options.create_if_missing(true);
            }
            SqliteConnection::connect_with(&options).await.map(Self::new).map_err(QueryError::database)
        }

        /// Takes a connection from `pool` and shares it, like a `DbContext` scoped to one
        /// request. The connection goes back to the pool when the last clone is dropped, or
        /// is closed when a transaction may still be open on it.
        ///
        /// ```ignore
        /// let conn = SharedConnection::acquire(&pool).await?;
        /// let db = AppDb::new(conn);
        /// ```
        pub async fn acquire(pool: &SqlitePool) -> Result<Self, QueryError> {
            let connection = pool.acquire().await.map_err(QueryError::database)?;
            Ok(Self::from_cell(Mutex::new(SqliteCell::Pooled(connection))))
        }

        /// Locks the connection for direct use, such as creating tables. Queries on the
        /// connection wait until the guard is dropped, so do not run one while holding it.
        ///
        /// ```ignore
        /// sqlx::raw_sql("CREATE TABLE users (id INTEGER PRIMARY KEY)").execute(&mut *conn.lock().await?).await?;
        /// ```
        pub async fn lock(&self) -> Result<MappedMutexGuard<'_, SqliteConnection>, QueryError> {
            let mut cell = self.cell().lock().await;
            let deferred = self.deferred();
            if !deferred.is_empty() {
                for statement in &deferred {
                    // What a cancelled operation started may have ended already, and then
                    // there is nothing to undo: the error is expected.
                    let _ = run(&mut cell, statement).await;
                }
                self.ran_deferred(deferred.len());
            }
            Ok(MutexGuard::map(cell, |cell| &mut **cell))
        }

        /// Starts a transaction that covers every query and `save_changes_async` on the
        /// connection until it ends, like `Database.BeginTransactionAsync()`.
        ///
        /// ```ignore
        /// let transaction = conn.begin_transaction_async().await?;
        /// db.user.add(&user);
        /// conn.save_changes_async().await?;
        /// transaction.commit_async().await?;
        /// ```
        pub async fn begin_transaction_async(&self) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            let mut connection = self.lock().await?;
            if self.is_transaction_open() {
                return Err(QueryError::database("cannot start a transaction within a transaction"));
            }
            // The transaction exists before `BEGIN` runs, so that cancelling here rolls back.
            let mut transaction = SharedTransaction::new(self.clone());
            self.set_transaction_open(true);
            if let Err(error) = run(&mut connection, "BEGIN").await {
                // No transaction started, so there is nothing to roll back.
                transaction.finish(TransactionEnd::RolledBack);
                self.set_transaction_open(false);
                return Err(error);
            }
            Ok(transaction)
        }

        /// Writes the pending changes in their order, all or none, and returns the number of
        /// rows they changed, like `SaveChangesAsync`. When one fails, the changes written
        /// before it are rolled back and every change stays pending.
        ///
        /// ```ignore
        /// db.user.add(&user);
        /// db.order.remove(&order);
        /// let rows = conn.save_changes_async().await?;
        /// ```
        pub async fn save_changes_async(&self) -> Result<usize, QueryError> {
            let mut connection = self.lock().await?;
            let mut save = self.tracker().start_save();
            if save.changes.is_empty() {
                return Ok(0);
            }
            // Cancelled while it writes, the save is rolled back and its changes stay queued.
            let cleanup = Cleanup::new(self, &["ROLLBACK TO linqrs_save_changes", "RELEASE linqrs_save_changes"]);
            run(&mut connection, "SAVEPOINT linqrs_save_changes").await?;
            let mut written = 0;
            let mut failure = None;
            // The keys the database generated reach their `Added` only once the save commits.
            let mut keys = Vec::new();
            for (position, change) in save.changes.iter().enumerate() {
                let query = change.to_sql(&Sqlite);
                let result = match change.returning_slot() {
                    Some(slot) => fetch_on(&mut connection, query).await.map(|rows| {
                        if let Some(Value::Int(key)) = rows.first().and_then(|row| row.first()) {
                            keys.push((Arc::clone(slot), *key));
                        }
                        rows.len() as u64
                    }),
                    None => execute_on(&mut connection, query).await,
                };
                match result {
                    Ok(0) if change.needs_row() => {
                        failure = Some((QueryError::RowNotFound { sql: change.to_sql(&Sqlite).sql }, Some(position)));
                        break;
                    }
                    Ok(changed) => written += rows(changed),
                    Err(error) => {
                        failure = Some((error, None));
                        break;
                    }
                }
            }
            if let Some((error, conflict)) = failure {
                run(&mut connection, "ROLLBACK TO linqrs_save_changes").await?;
                run(&mut connection, "RELEASE linqrs_save_changes").await?;
                cleanup.disarm();
                self.tracker().fail_save(save, conflict);
                return Err(error);
            }
            // The changes leave the queue before the release, which commits them. Cancelled
            // during the release, the save is completed on the next use of the connection,
            // so a change is never written twice.
            cleanup.disarm();
            self.tracker().take_changes(&mut save);
            let cleanup = Cleanup::new(self, &["RELEASE linqrs_save_changes", "ROLLBACK TO linqrs_save_changes", "RELEASE linqrs_save_changes"]);
            if let Err(error) = run(&mut connection, "RELEASE linqrs_save_changes").await {
                // A deferred constraint failed: undo the save and queue its changes again.
                let _ = run(&mut connection, "ROLLBACK TO linqrs_save_changes").await;
                let _ = run(&mut connection, "RELEASE linqrs_save_changes").await;
                self.tracker().restore_changes(save);
                cleanup.disarm();
                return Err(error);
            }
            cleanup.disarm();
            for (slot, key) in keys {
                let _ = slot.set(key);
            }
            self.tracker().finish_save(save);
            Ok(written)
        }

        /// Runs several queries together and returns their results, in order. They run
        /// under one lock and in one savepoint, so they all see the same state of the
        /// database and no other query on the connection runs between them.
        ///
        /// ```ignore
        /// let (user, count, orders) = conn.batch_async((
        ///     query!(db.user.where_(|u| u.id == 1)).first(),
        ///     db.order.count(),
        ///     query!(db.order.where_(|o| o.user_id == 1)),
        /// )).await?;
        /// ```
        pub async fn batch_async<B: Batch>(&self, batch: B) -> Result<B::Output, QueryError> {
            let queries = batch.batch_queries(&Sqlite);
            let mut connection = self.lock().await?;
            let cleanup = Cleanup::new(self, &["RELEASE linqrs_batch"]);
            run(&mut connection, "SAVEPOINT linqrs_batch").await?;
            let mut results = Vec::with_capacity(queries.len());
            let mut failure = None;
            for query in queries {
                match fetch_on(&mut connection, query).await {
                    Ok(rows) => results.push(rows),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            run(&mut connection, "RELEASE linqrs_batch").await?;
            cleanup.disarm();
            drop(connection);
            if let Some(error) = failure {
                return Err(error);
            }
            let output = batch.batch_decode(results)?;
            self.tracker().load(batch.batch_snapshots(&output));
            Ok(output)
        }
    }

    async fn applied(connection: &mut SqliteConnection) -> Result<Vec<String>, QueryError> {
        sqlx::query_scalar(APPLIED).fetch_all(connection).await.map_err(QueryError::database)
    }

    impl SharedConnection<SqliteConnection> {
        /// The ids of the migrations `migrate_async` applied, in the order it applied them, like
        /// `GetAppliedMigrationsAsync()`.
        ///
        /// ```ignore
        /// let applied = conn.applied_migrations_async().await?;
        /// ```
        pub async fn applied_migrations_async(&self) -> Result<Vec<String>, QueryError> {
            let mut connection = self.lock().await?;
            run(&mut connection, HISTORY).await?;
            applied(&mut connection).await
        }

        /// Applies the migrations that were not applied yet, in their order, and returns their
        /// ids, like `Database.MigrateAsync()`. Each runs in its own savepoint with the record
        /// of it in `__linqrs_migrations`: one that fails or is cancelled is rolled back, the
        /// ones before it stay applied, and the error is [`QueryError::Migration`].
        ///
        /// ```ignore
        /// let ran = conn.migrate_async(MIGRATIONS).await?;
        /// ```
        pub async fn migrate_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            let mut connection = self.lock().await?;
            run(&mut connection, HISTORY).await?;
            let applied = applied(&mut connection).await?;
            let mut ran = Vec::new();
            for migration in migrations.iter().filter(|migration| !applied.iter().any(|id| id == migration.id())) {
                let failed = |source| QueryError::Migration {
                    id: migration.id().to_owned(),
                    source: Box::new(source),
                };
                let cleanup = Cleanup::new(self, &["ROLLBACK TO linqrs_migration", "RELEASE linqrs_migration"]);
                run(&mut connection, "SAVEPOINT linqrs_migration").await?;
                let mut result = sqlx::raw_sql(migration.sql()).execute(&mut *connection).await.map(drop).map_err(QueryError::database);
                if result.is_ok() {
                    result = sqlx::query(RECORD).bind(migration.id()).execute(&mut *connection).await.map(drop).map_err(QueryError::database);
                }
                if result.is_ok() {
                    result = run(&mut connection, "RELEASE linqrs_migration").await;
                }
                if let Err(error) = result {
                    // Nothing of the migration stays, as if it never ran.
                    let _ = run(&mut connection, "ROLLBACK TO linqrs_migration").await;
                    let _ = run(&mut connection, "RELEASE linqrs_migration").await;
                    cleanup.disarm();
                    return Err(failed(error));
                }
                cleanup.disarm();
                ran.push(migration.id());
            }
            Ok(ran)
        }
    }

    impl AsyncContext for SharedConnection<SqliteConnection> {
        type Transaction = SharedTransaction<SqliteConnection>;

        async fn save_async(&self) -> Result<usize, QueryError> {
            self.save_changes_async().await
        }

        async fn begin_async(&self) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            self.begin_transaction_async().await
        }

        async fn migrate_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            SharedConnection::migrate_async(self, migrations).await
        }

        async fn applied_async(&self) -> Result<Vec<String>, QueryError> {
            self.applied_migrations_async().await
        }
    }

    /// The stream holds the connection until it ends or is dropped: other queries on it wait.
    impl AsyncStreamExecutor for &SharedConnection<SqliteConnection> {
        fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
            async_stream::try_stream! {
                let mut connection = self.lock().await?;
                for await values in stream_on(&mut connection, query) {
                    yield values?;
                }
            }
        }
    }

    impl AsyncExecutor for &SharedConnection<SqliteConnection> {
        type Dialect = Sqlite;

        fn dialect(&self) -> &Sqlite {
            &Sqlite
        }

        async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            let mut connection = self.lock().await?;
            fetch_on(&mut connection, query).await
        }

        async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
            let mut connection = self.lock().await?;
            execute_on(&mut connection, query).await
        }
    }

    impl SharedTransaction<SqliteConnection> {
        /// Commits the transaction, like `CommitAsync`. When the commit fails or is
        /// cancelled, the transaction is rolled back.
        ///
        /// ```ignore
        /// transaction.commit_async().await?;
        /// ```
        pub async fn commit_async(mut self) -> Result<(), QueryError> {
            self.end("COMMIT", TransactionEnd::Committed).await
        }

        /// Rolls the transaction back, like `RollbackAsync`. Dropping it rolls it back too,
        /// on the next use of the connection.
        ///
        /// ```ignore
        /// transaction.rollback_async().await?;
        /// ```
        pub async fn rollback_async(mut self) -> Result<(), QueryError> {
            self.end("ROLLBACK", TransactionEnd::RolledBack).await
        }

        /// Runs `COMMIT` or `ROLLBACK`. Only success ends the transaction: otherwise dropping
        /// it rolls it back.
        async fn end(&mut self, statement: &'static str, end: TransactionEnd) -> Result<(), QueryError> {
            let shared = self.connection().clone();
            let mut connection = shared.lock().await?;
            // Cancelled while it commits, the transaction may have been committed or not.
            self.set_committing(end == TransactionEnd::Committed);
            let ended = run(&mut connection, statement).await;
            self.set_committing(false);
            drop(connection);
            ended?;
            shared.set_transaction_open(false);
            self.finish(end);
            Ok(())
        }
    }
}
