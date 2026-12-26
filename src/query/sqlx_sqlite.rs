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
    use std::ops::{Deref, DerefMut};
    use std::str::FromStr;

    use std::time::Duration;

    use sqlx::pool::PoolConnection;
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::{AssertSqlSafe, Connection as _, SqliteConnection, SqlitePool};
    use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};

    use super::{execute_on, fetch_on, stream_on};
    use crate::query::dbctx::run_non_query;
    use crate::query::execute::rows;
    use crate::query::row::read_rows;
    use crate::query::schema::{self, FOREIGN_KEY_CHECK, FOREIGN_KEYS, FOREIGN_KEYS_OFF, FOREIGN_KEYS_ON, NEW_DATABASE, SchemaChange, USE_WAL, WAL_TRIES, find_table, plain};
    use crate::query::change::next_number;
    use crate::query::interceptor::{Interceptors, Running};
    use crate::query::tracker::Save;
    use crate::query::shared::{COMMAND_TIMEOUT, SavepointStatement, Scope, Sealed, row_of};
    use crate::query::sqlite_functions::in_transaction;
    use crate::query::tracker::TransactionEnd;
    use crate::query::{AsyncContext, AsyncDatabase, AsyncExecutor, AsyncStreamExecutor, Batch, EntityValues, FromRow, Migration, QueryError, RawSql, SharedConnection, SharedDriver, SharedTransaction, SqlQuery, Sqlite, TableSchema, Value};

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
            shared.defer(["ROLLBACK".into()]);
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

    /// The same for a statement with a number in it.
    async fn run_text(connection: &mut SqliteConnection, sql: String) -> Result<(), QueryError> {
        sqlx::query(AssertSqlSafe(sql)).execute(connection).await.map(drop).map_err(QueryError::database)
    }

    /// Commits the group of statements of `scope` when `result` is `Ok`, and undoes it when it is
    /// not or when the commit fails, as it does for a deferred foreign key that is not satisfied.
    async fn end_scope<T>(connection: &mut SqliteConnection, scope: &Scope, mut result: Result<T, QueryError>) -> Result<T, QueryError> {
        if result.is_ok()
            && let Err(error) = run(connection, scope.commit).await
        {
            result = Err(error);
        }
        if result.is_err() {
            for statement in scope.rollback {
                let _ = run(connection, statement).await;
            }
        }
        result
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
                self.connection.defer(self.statements.iter().map(|statement| (*statement).into()));
            }
        }
    }

    /// The statement for a savepoint that ends an operation whose future is dropped before: it runs on the next
    /// use of the connection.
    struct Undo<'a> {
        connection: &'a SharedConnection<SqliteConnection>,
        number: u64,
        statement: Option<SavepointStatement>,
    }

    impl Undo<'_> {
        /// Records that `statement` has run, or will before anything else.
        fn record(&self, statement: Option<SavepointStatement>) {
            let mut tracker = self.connection.tracker();
            match statement {
                Some(SavepointStatement::RollBack) => tracker.rollback_to_savepoint(self.number),
                Some(SavepointStatement::Release) => tracker.release_savepoint(self.number),
                Some(SavepointStatement::Create) | None => {}
            }
        }
    }

    impl Drop for Undo<'_> {
        fn drop(&mut self) {
            if let Some(statement) = self.statement.take() {
                self.connection.defer([statement.sql(self.number).into()]);
                self.record(Some(statement));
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
            let mut options = SqliteConnectOptions::from_str(url).map_err(QueryError::database)?.busy_timeout(COMMAND_TIMEOUT);
            if !has_mode(url) {
                options = options.create_if_missing(true);
            }
            SqliteConnection::connect_with(&options).await.map(Self::new).map_err(QueryError::database)
        }

        /// How long a statement waits from now on while another connection writes, before it fails with "database
        /// is locked", like `SetCommandTimeout`. It is 30 seconds on a connection from [`connect`](Self::connect),
        /// as in Entity Framework, and what the pool or the options say on any other: 5 seconds by default. The time
        /// in which a statement runs does not count.
        ///
        /// ```ignore
        /// db.source().set_command_timeout_async(Duration::from_secs(5)).await?;
        /// ```
        pub async fn set_command_timeout_async(&self, timeout: Duration) -> Result<(), QueryError> {
            let milliseconds = timeout.as_millis().min(i32::MAX as u128);
            run_text(&mut *self.lock().await?, format!("PRAGMA busy_timeout = {milliseconds}")).await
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
            let mut cell = self.lock_cell().await;
            if self.tracker().is_committing() {
                // A save was cancelled while it committed. When it fails now, its changes wait
                // for the next save, which returns the error.
                let _ = self.commit_save(&mut cell, true).await;
            }
            Ok(MutexGuard::map(cell, |cell| &mut **cell))
        }

        /// Locks the connection, once what cancelled operations have started is undone, but without an end for
        /// a save that was cancelled while it committed.
        async fn lock_cell(&self) -> MutexGuard<'_, SqliteCell> {
            let mut cell = self.cell().lock().await;
            let deferred = self.deferred();
            if !deferred.is_empty() {
                for statement in &deferred {
                    // What a cancelled operation started may have ended already, and then
                    // there is nothing to undo: the error is expected.
                    let _ = run_text(&mut cell, statement.clone().into_owned()).await;
                }
                self.ran_deferred(deferred.len());
            }
            cell
        }

        /// Commits the save the tracker holds as committing, and records the outcome. When the
        /// commit fails, as it does for a deferred foreign key that is not satisfied, what the
        /// save wrote is rolled back. Cancelled before it ends, it runs again on the next use of
        /// the connection, with `again` set.
        async fn commit_save(&self, connection: &mut SqliteConnection, again: bool) -> Result<(), QueryError> {
            match run(connection, Scope::SAVE.commit).await {
                // The commit that was cancelled ended after all, and left no savepoint to commit.
                Err(error) if !(again && error.to_string().contains("no such savepoint")) => {
                    self.tracker().end_commit(false);
                    let cleanup = Cleanup::new(self, Scope::SAVE.rollback);
                    let failed = end_scope(connection, &Scope::SAVE, Err(error)).await;
                    cleanup.disarm();
                    failed
                }
                _ => {
                    self.tracker().end_commit(true);
                    Ok(())
                }
            }
        }

        /// Starts a transaction that covers every query and `save_changes_async` on the
        /// connection until it ends, like `Database.BeginTransactionAsync()`. It takes the write
        /// lock at once, as Microsoft.Data.Sqlite does, and waits for another writer to finish.
        ///
        /// ```ignore
        /// let transaction = conn.begin_transaction_async().await?;
        /// db.user.add(&user);
        /// conn.save_changes_async().await?;
        /// transaction.commit_async().await?;
        /// ```
        pub async fn begin_transaction_async(&self) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            self.begin(Scope::TRANSACTION.begin).await
        }

        /// Starts a transaction that takes the write lock only at its first write, like
        /// `BeginTransaction(deferred: true)` of Microsoft.Data.Sqlite. Use it to read several
        /// times from one state of the database, without blocking writers when the database has
        /// write-ahead logging. A write in it fails with "database is locked" when another
        /// connection wrote after its first read.
        ///
        /// ```ignore
        /// let snapshot = conn.begin_deferred_transaction_async().await?;
        /// let (users, orders) = (db.user.to_list_async().await?, db.order.to_list_async().await?);
        /// snapshot.commit_async().await?;
        /// ```
        pub async fn begin_deferred_transaction_async(&self) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            self.begin("BEGIN DEFERRED").await
        }

        async fn begin(&self, begin: &'static str) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            let mut connection = self.lock().await?;
            if in_transaction(&mut connection).await? {
                return Err(QueryError::database("cannot start a transaction within a transaction"));
            }
            // The transaction exists before `BEGIN` runs, so that cancelling here rolls back.
            let mut transaction = SharedTransaction::new(self.clone());
            self.set_transaction_open(true);
            if let Err(error) = run(&mut connection, begin).await {
                // No transaction started, so there is nothing to roll back.
                transaction.finish(TransactionEnd::RolledBack);
                self.set_transaction_open(false);
                return Err(error);
            }
            Ok(transaction)
        }

        /// Writes the pending changes, all or none, and returns the number of rows they changed,
        /// like `SaveChangesAsync`. When one fails, the changes written before it are rolled back
        /// and every change stays pending. When the save is cancelled, they stay pending too,
        /// unless the next use of the connection finds that the database had committed them.
        ///
        /// The changes are written in the order in which they were queued, except where the foreign
        /// keys and unique indexes of the entities need another one, as in Entity Framework: a row
        /// comes after those that it refers to and goes before them, and it takes a unique value
        /// after another row gave it up.
        ///
        /// ```ignore
        /// db.user.add(&user);
        /// db.order.remove(&order);
        /// let rows = conn.save_changes_async().await?;
        /// ```
        pub async fn save_changes_async(&self) -> Result<usize, QueryError> {
            let mut connection = self.lock().await?;
            let mut save = self.tracker().start_save()?;
            if save.len() == 0 {
                return Ok(0);
            }
            if let Err(error) = self.interceptors().saving(save.changes_mut()) {
                self.tracker().fail_save(save, None);
                let refused = Err(error);
                self.interceptors().saved(&refused);
                return refused;
            }
            let written = self.write_save(&mut connection, save).await;
            drop(connection);
            self.interceptors().saved(&written);
            written
        }

        async fn write_save(&self, connection: &mut SqliteConnection, mut save: Save) -> Result<usize, QueryError> {
            // Cancelled while it writes, the save is rolled back and its changes stay queued.
            let cleanup = Cleanup::new(self, Scope::SAVE.rollback);
            run(connection, Scope::SAVE.begin).await?;
            let mut written = 0;
            let mut failure = None;
            for position in 0..save.len() {
                let change = match save.change(position) {
                    Ok(change) => change,
                    Err(error) => {
                        failure = Some((error, None));
                        break;
                    }
                };
                let (query, needs_row) = (change.to_sql(&Sqlite), change.needs_row());
                let returns = change.returns();
                let running = match self.interceptors().start(&query) {
                    Ok(running) => running,
                    Err(error) => {
                        failure = Some((error, None));
                        break;
                    }
                };
                let query = Running::command(&running, &query).clone();
                let result = if returns {
                    Running::end(running, fetch_on(connection, query).await).and_then(|mut rows| {
                        let count = rows.len();
                        if count > 0 {
                            save.record(position, rows.swap_remove(0))?;
                        }
                        Ok(count)
                    })
                } else {
                    Running::end(running, execute_on(connection, query).await).map(rows)
                };
                match result {
                    Ok(0) if needs_row => {
                        failure = Some((save.not_found(position), Some(position)));
                        break;
                    }
                    Ok(changed) => written += changed,
                    Err(error) => {
                        failure = Some((error, None));
                        break;
                    }
                }
            }
            if let Some((error, conflict)) = failure {
                let failed = end_scope(connection, &Scope::SAVE, Err(error)).await;
                cleanup.disarm();
                self.tracker().fail_save(save, conflict);
                return failed;
            }
            cleanup.disarm();
            self.tracker().start_commit(save);
            self.commit_save(connection, false).await?;
            Ok(written)
        }

        /// Runs SQL written by hand and returns the number of rows it changed, like
        /// `ExecuteSqlAsync`. See `DbContext::execute_sql`.
        ///
        /// ```ignore
        /// let closed = conn.execute_sql_async(sql!("UPDATE orders SET closed = 1 WHERE total < {}", 5)).await?;
        /// ```
        pub fn execute_sql_async(&self, sql: RawSql) -> impl Future<Output = Result<usize, QueryError>> + use<> {
            run_non_query(self.clone(), sql.to_sql(&Sqlite))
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
            let cleanup = Cleanup::new(self, Scope::BATCH.rollback);
            run(&mut connection, Scope::BATCH.begin).await?;
            let results = fetch_each(self.interceptors(), &mut connection, queries).await;
            let results = end_scope(&mut connection, &Scope::BATCH, results).await;
            cleanup.disarm();
            drop(connection);
            let results = results?;
            let output = batch.batch_decode(results)?;
            self.tracker().load(batch.batch_snapshots(&output));
            Ok(output)
        }
    }

    /// Runs `queries` one after the other and returns the rows of each.
    async fn fetch_each(interceptors: &Interceptors, connection: &mut SqliteConnection, queries: Vec<SqlQuery>) -> Result<Vec<Vec<Vec<Value>>>, QueryError> {
        let mut results = Vec::with_capacity(queries.len());
        for query in queries {
            let running = interceptors.start(&query)?;
            let query = Running::command(&running, &query).clone();
            results.push(Running::end(running, fetch_on(connection, query).await)?);
        }
        Ok(results)
    }

    /// The ids of the applied migrations, in the order they were applied: none before the first
    /// one, which creates the history.
    async fn applied(connection: &mut SqliteConnection) -> Result<Vec<String>, QueryError> {
        if fetch_on(connection, schema::find_history()).await?.is_empty() {
            return Ok(Vec::new());
        }
        read_rows(fetch_on(connection, schema::read_history()).await?)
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
        if !matches!(change, SchemaChange::DropAll) {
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
            SchemaChange::Migrate(migration) => run_migration(connection, migration, unchecked).await,
            SchemaChange::DropAll => drop_all(connection).await,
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
    async fn run_migration(connection: &mut SqliteConnection, migration: &Migration, unchecked: bool) -> Result<bool, QueryError> {
        execute_on(connection, schema::create_history()).await?;
        if !fetch_on(connection, migration.find_record()).await?.is_empty() {
            return Ok(false);
        }
        // The check fails for a foreign key that refers to no key, which the script may correct.
        let broken = if unchecked { fetch_on(connection, plain(FOREIGN_KEY_CHECK)).await.unwrap_or_default() } else { Vec::new() };
        sqlx::raw_sql(migration.sql()).execute(&mut *connection).await.map_err(QueryError::database)?;
        if unchecked {
            schema::check_references(broken, &fetch_on(connection, plain(FOREIGN_KEY_CHECK)).await?)?;
        }
        execute_on(connection, migration.record()).await?;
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

    impl AsyncDatabase for SharedConnection<SqliteConnection> {
        async fn delete_async(&self) -> Result<bool, QueryError> {
            let mut connection = self.lock().await?;
            change_schema(self, &mut connection, &SchemaChange::DropAll).await
        }
    }

    impl AsyncDatabase for SqlitePool {
        async fn delete_async(&self) -> Result<bool, QueryError> {
            // The transaction needs one connection, which is closed when this is cancelled.
            SharedConnection::acquire(self).await?.delete_async().await
        }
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
            applied(&mut connection).await
        }

        /// Applies the migrations that were not applied yet, in their order, and returns their
        /// ids, like `Database.MigrateAsync()`. Each runs in its own transaction with the record
        /// of it in `__linqrs_migrations`: one that fails or is cancelled is rolled back, the
        /// ones before it stay applied, and the error is [`QueryError::Migration`]. Several
        /// processes can migrate at once: each migration runs in one of them while the others
        /// wait. In a transaction of yours, the migrations are part of it. The first migration of
        /// a new database turns on write-ahead logging before it runs, as `ensure_created_async`
        /// does.
        ///
        /// ```ignore
        /// let ran = conn.migrate_async(MIGRATIONS).await?;
        /// ```
        pub async fn migrate_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            let mut connection = self.lock().await?;
            let applied = applied(&mut connection).await?;
            let mut ran = Vec::new();
            for migration in migrations.iter().filter(|migration| !applied.iter().any(|id| id == migration.id())) {
                if change_schema(self, &mut connection, &SchemaChange::Migrate(migration)).await.map_err(|source| migration.failed(source))? {
                    ran.push(migration.id());
                }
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

        async fn reload_async<E: EntityValues + FromRow>(&self, entity: &mut E) -> Result<bool, QueryError> {
            // The connection stays locked, so that no save writes the row before it is tracked.
            let mut connection = self.lock().await?;
            let values = self.tracker().values_of(entity).values;
            let loaded = row_of(&values).execute_on_async(&mut *connection).await?;
            Ok(self.tracker().reload(entity, loaded))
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
                let running = self.interceptors().start(&query)?;
                let query = Running::command(&running, &query).clone();
                let mut connection = self.lock().await?;
                let mut failure = None;
                for await values in stream_on(&mut connection, query) {
                    match values {
                        Ok(values) => yield values,
                        Err(error) => failure = Some(error),
                    }
                }
                Running::end(running, failure.map_or(Ok(()), Err))?;
            }
        }
    }

    impl AsyncExecutor for &SharedConnection<SqliteConnection> {
        type Dialect = Sqlite;

        fn dialect(&self) -> &Sqlite {
            &Sqlite
        }

        async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            let running = self.interceptors().start(&query)?;
            let query = Running::command(&running, &query).clone();
            let rows = fetch_on(&mut *self.lock().await?, query).await;
            Running::end(running, rows)
        }

        async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
            let running = self.interceptors().start(&query)?;
            let query = Running::command(&running, &query).clone();
            let changed = execute_on(&mut *self.lock().await?, query).await;
            Running::end(running, changed)
        }

        async fn create_tables(self, tables: Vec<TableSchema>) -> Result<bool, QueryError> {
            let mut connection = self.lock().await?;
            for table in &tables {
                // With every table there, it writes nothing, so that it does not wait for a writer.
                if fetch_on(&mut connection, find_table(table.name())).await?.is_empty() {
                    return change_schema(self, &mut connection, &SchemaChange::Create(&tables)).await;
                }
            }
            Ok(false)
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

        /// Creates a savepoint, to which [`rollback_to_savepoint_async`](Self::rollback_to_savepoint_async)
        /// returns, like `CreateSavepointAsync`. Another one with the same name hides it until that is
        /// released. Cancelled, it creates none.
        ///
        /// ```ignore
        /// transaction.create_savepoint_async("before_orders").await?;
        /// if import_orders(&db).await.is_err() {
        ///     transaction.rollback_to_savepoint_async("before_orders").await?;
        /// }
        /// transaction.commit_async().await?;
        /// ```
        pub async fn create_savepoint_async(&self, name: &str) -> Result<(), QueryError> {
            let shared = self.connection();
            let mut connection = shared.lock().await?;
            let number = next_number();
            let mut undo = Undo { connection: shared, number, statement: Some(SavepointStatement::Release) };
            let created = run_text(&mut connection, SavepointStatement::Create.sql(number)).await;
            undo.statement = None;
            created?;
            shared.tracker().create_savepoint(name, number);
            Ok(())
        }

        /// Takes back what was written since the savepoint was created, like `RollbackToSavepointAsync`. The
        /// savepoint stays, and those that were created after it are gone. The context knows the rows as it
        /// did then, so `update` writes an entity again whose save was taken back. In Entity Framework it is
        /// `Unchanged` and stays unsaved. Changes that wait for `save_changes_async` go on waiting.
        ///
        /// Cancelled while it waits for another operation on the connection, it does nothing. Cancelled later,
        /// it is done on the next use of the connection.
        ///
        /// ```ignore
        /// transaction.rollback_to_savepoint_async("before_orders").await?;
        /// ```
        pub async fn rollback_to_savepoint_async(&self, name: &str) -> Result<(), QueryError> {
            let shared = self.connection();
            let mut connection = shared.lock_cell().await;
            let number = self.savepoint(name)?;
            // Whether a cancelled save was committed no longer matters: it began after the savepoint.
            shared.tracker().end_commit(false);
            self.end_savepoint(&mut connection, number, SavepointStatement::RollBack).await
        }

        /// Forgets the savepoint and those that were created after it, like `ReleaseSavepointAsync`. What was
        /// written since stays a part of the transaction. Cancelled, it is like
        /// [`rollback_to_savepoint_async`](Self::rollback_to_savepoint_async).
        ///
        /// ```ignore
        /// transaction.release_savepoint_async("before_orders").await?;
        /// ```
        pub async fn release_savepoint_async(&self, name: &str) -> Result<(), QueryError> {
            let mut connection = self.connection().lock().await?;
            let number = self.savepoint(name)?;
            self.end_savepoint(&mut connection, number, SavepointStatement::Release).await
        }

        /// Runs `statement` for a savepoint, and records it. Once it may have run, it cannot be cancelled any
        /// more: then it runs again on the next use of the connection, where a second time does nothing.
        async fn end_savepoint(&self, connection: &mut SqliteConnection, number: u64, statement: SavepointStatement) -> Result<(), QueryError> {
            let sql = statement.sql(number);
            let mut undo = Undo { connection: self.connection(), number, statement: Some(statement) };
            let ended = run_text(connection, sql).await;
            let statement = undo.statement.take();
            ended?;
            undo.record(statement);
            Ok(())
        }

        /// Runs `COMMIT` or `ROLLBACK`. Only success ends the transaction: otherwise dropping
        /// it rolls it back.
        async fn end(&mut self, statement: &'static str, end: TransactionEnd) -> Result<(), QueryError> {
            let shared = self.connection().clone();
            if end == TransactionEnd::RolledBack {
                // Whether a cancelled save was committed no longer matters.
                shared.tracker().end_commit(false);
            }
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
