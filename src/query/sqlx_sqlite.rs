//! [`AsyncExecutor`] for `sqlx`, with the `db-sqlite-async` feature.

use sqlx::sqlite::{SqliteArguments, SqliteRow};
use sqlx::{AssertSqlSafe, Row, SqliteConnection, SqlitePool, TypeInfo, ValueRef};

use super::{AsyncExecutor, QueryError, Sqlite, SqlQuery, Value};

impl AsyncExecutor for &SqlitePool {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        read(statement(query).fetch_all(self).await)
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        statement(query).execute(self).await.map(|done| done.rows_affected()).map_err(QueryError::database)
    }
}

impl AsyncExecutor for &mut SqliteConnection {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        read(statement(query).fetch_all(self).await)
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        statement(query).execute(self).await.map(|done| done.rows_affected()).map_err(QueryError::database)
    }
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

    use sqlx::pool::PoolConnection;
    use sqlx::{Connection as _, SqliteConnection, SqlitePool};
    use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};

    use super::{read, statement};
    use crate::query::shared::Sealed;
    use crate::query::{AsyncExecutor, Batch, QueryError, SharedConnection, SharedDriver, SharedTransaction, Sqlite, SqlQuery, Value};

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
            shared.set_rollback_pending();
            // A pooled connection may never be used again, so it must not go back to the
            // pool with the transaction open.
            if let Ok(mut cell) = shared.cell().try_lock()
                && let SqliteCell::Pooled(connection) = &mut *cell
            {
                connection.close_on_drop();
            }
        }
    }

    async fn run(connection: &mut SqliteConnection, sql: &'static str) -> Result<(), QueryError> {
        sqlx::query(sql).execute(connection).await.map(drop).map_err(QueryError::database)
    }

    impl SharedConnection<SqliteConnection> {
        /// Opens the SQLite database at `url`, such as `sqlite:app.db`, and shares the
        /// connection.
        ///
        /// ```ignore
        /// let conn = SharedConnection::connect("sqlite:app.db").await?;
        /// ```
        pub async fn connect(url: &str) -> Result<Self, QueryError> {
            SqliteConnection::connect(url).await.map(Self::new).map_err(QueryError::database)
        }

        /// Takes a connection from `pool` and shares it, like a `DbContext` scoped to one
        /// request. The connection goes back to the pool when the last clone is dropped.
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
        /// connection wait until the guard is dropped.
        ///
        /// ```ignore
        /// sqlx::raw_sql("CREATE TABLE users (id INTEGER PRIMARY KEY)").execute(&mut *conn.lock().await?).await?;
        /// ```
        pub async fn lock(&self) -> Result<MappedMutexGuard<'_, SqliteConnection>, QueryError> {
            let mut cell = self.cell().lock().await;
            if self.take_rollback_pending() {
                // A dropped transaction may already have ended, and then there is nothing to
                // roll back.
                let _ = run(&mut cell, "ROLLBACK").await;
            }
            Ok(MutexGuard::map(cell, |cell| &mut **cell))
        }

        /// Starts a transaction that covers every query and `save_changes_async` on the
        /// connection until it ends, like `Database.BeginTransactionAsync()`.
        ///
        /// ```ignore
        /// let transaction = conn.begin().await?;
        /// db.user.add(&user);
        /// conn.save_changes_async().await?;
        /// transaction.commit().await?;
        /// ```
        pub async fn begin(&self) -> Result<SharedTransaction<SqliteConnection>, QueryError> {
            run(&mut *self.lock().await?, "BEGIN").await?;
            Ok(SharedTransaction::new(self.clone()))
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
            let changes = self.pending_changes();
            if changes.is_empty() {
                return Ok(0);
            }
            let mut connection = self.lock().await?;
            run(&mut connection, "SAVEPOINT linqrs_save_changes").await?;
            let mut written = Ok(0);
            for change in &changes {
                let query = change.to_sql(&Sqlite);
                let sql = query.sql.clone();
                let result = statement(query).execute(&mut *connection).await.map_err(QueryError::database);
                written = match (result, written) {
                    (Ok(result), _) if result.rows_affected() == 0 && change.needs_row() => Err(QueryError::RowNotFound { sql }),
                    (Ok(result), Ok(total)) => Ok(total + result.rows_affected() as usize),
                    (Err(error), _) => Err(error),
                    (_, Err(error)) => Err(error),
                };
                if written.is_err() {
                    break;
                }
            }
            if written.is_err() {
                run(&mut connection, "ROLLBACK TO linqrs_save_changes").await?;
            }
            run(&mut connection, "RELEASE linqrs_save_changes").await?;
            let written = written?;
            self.mark_saved(changes.len());
            Ok(written)
        }
    }

    impl SharedConnection<SqliteConnection> {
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
            run(&mut connection, "SAVEPOINT linqrs_batch").await?;
            let mut results = Vec::with_capacity(queries.len());
            let mut failure = None;
            for query in queries {
                match read(statement(query).fetch_all(&mut *connection).await) {
                    Ok(rows) => results.push(rows),
                    Err(error) => {
                        failure = Some(error);
                        break;
                    }
                }
            }
            run(&mut connection, "RELEASE linqrs_batch").await?;
            drop(connection);
            match failure {
                Some(error) => Err(error),
                None => batch.batch_decode(results),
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
            read(statement(query).fetch_all(&mut *connection).await)
        }


        async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
            let mut connection = self.lock().await?;
            statement(query).execute(&mut *connection).await.map(|done| done.rows_affected()).map_err(QueryError::database)
        }
    }

    impl SharedTransaction<SqliteConnection> {
        /// Commits the transaction, like `CommitAsync`.
        ///
        /// ```ignore
        /// transaction.commit().await?;
        /// ```
        pub async fn commit(mut self) -> Result<(), QueryError> {
            self.finish();
            run(&mut *self.connection().lock().await?, "COMMIT").await
        }

        /// Rolls the transaction back, like `RollbackAsync`. Dropping it rolls it back too,
        /// on the next use of the connection.
        ///
        /// ```ignore
        /// transaction.rollback().await?;
        /// ```
        pub async fn rollback(mut self) -> Result<(), QueryError> {
            self.finish();
            run(&mut *self.connection().lock().await?, "ROLLBACK").await
        }
    }
}
