//! [`Executor`] for `rusqlite`, with the `db-sqlite` feature.

use rusqlite::types::{ToSqlOutput, Value as SqliteValue, ValueRef};
use rusqlite::{Connection, ToSql, Transaction};

use super::{Executor, QueryError, Sqlite, SqlQuery, Value};

impl Executor for Connection {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        fetch(self, query)
    }

    fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
        execute(self, query)
    }
}

impl Executor for Transaction<'_> {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        fetch(self, query)
    }

    fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
        execute(self, query)
    }
}

/// Runs a statement without rows and returns the number of rows it changed.
pub(crate) fn execute(connection: &Connection, query: &SqlQuery) -> Result<u64, QueryError> {
    let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
    let changed = statement.execute(rusqlite::params_from_iter(query.params.iter().map(Param))).map_err(QueryError::database)?;
    Ok(changed as u64)
}

fn fetch(connection: &Connection, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
    let width = statement.column_count();
    let params = rusqlite::params_from_iter(query.params.iter().map(Param));
    let mut rows = statement.query(params).map_err(QueryError::database)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().map_err(QueryError::database)? {
        let values = (0..width)
            .map(|column| row.get_ref(column).map_err(QueryError::database).and_then(value))
            .collect::<Result<Vec<_>, _>>()?;
        result.push(values);
    }
    Ok(result)
}

fn value(value: ValueRef<'_>) -> Result<Value, QueryError> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::Int(number),
        ValueRef::Real(number) => Value::Float(number),
        ValueRef::Text(bytes) => Value::Text(String::from_utf8(bytes.to_vec()).map_err(QueryError::database)?),
        ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
    })
}

/// A parameter bound without copying its text or bytes.
struct Param<'a>(&'a Value);

impl ToSql for Param<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self.0 {
            Value::Null => ToSqlOutput::Owned(SqliteValue::Null),
            Value::Bool(flag) => ToSqlOutput::Owned(SqliteValue::Integer(i64::from(*flag))),
            Value::Int(number) => ToSqlOutput::Owned(SqliteValue::Integer(*number)),
            Value::Float(number) => ToSqlOutput::Owned(SqliteValue::Real(*number)),
            Value::Text(text) => ToSqlOutput::Borrowed(ValueRef::Text(text.as_bytes())),
            Value::Blob(bytes) => ToSqlOutput::Borrowed(ValueRef::Blob(bytes)),
        })
    }
}

#[cfg(feature = "dbctx")]
mod shared {
    use std::path::Path;
    use std::sync::{Mutex, MutexGuard};

    use rusqlite::Connection;

    use super::{Param, execute, fetch};
    use crate::query::shared::Sealed;
    use crate::query::{Batch, Executor, QueryError, SharedConnection, SharedDriver, SharedTransaction, Sqlite, SqlQuery, Value};

    impl Sealed for Connection {}

    impl SharedDriver for Connection {
        type Cell = Mutex<Connection>;

        fn into_cell(self) -> Mutex<Connection> {
            Mutex::new(self)
        }

        fn abandon_transaction(shared: &SharedConnection<Self>) {
            // The rollback fails only when no transaction is open any more.
            let _ = shared.lock().execute_batch("ROLLBACK");
        }
    }

    impl SharedConnection<Connection> {
        /// Opens the SQLite database at `path` and shares the connection.
        ///
        /// ```ignore
        /// let conn = SharedConnection::open("app.db")?;
        /// let users: Table<User, _> = Table::from_source(conn.clone());
        /// ```
        pub fn open(path: impl AsRef<Path>) -> Result<Self, QueryError> {
            Connection::open(path).map(Self::new).map_err(QueryError::database)
        }

        /// Locks the connection for direct use, such as creating tables. Queries on the
        /// connection wait until the guard is dropped.
        ///
        /// ```ignore
        /// conn.lock().execute_batch("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)")?;
        /// ```
        pub fn lock(&self) -> MutexGuard<'_, Connection> {
            self.cell().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// Starts a transaction that covers every query and `save_changes` on the
        /// connection until it ends, like `Database.BeginTransaction()`.
        ///
        /// ```ignore
        /// let transaction = conn.begin()?;
        /// db.user.add(&user);
        /// conn.save_changes()?;
        /// transaction.commit()?;
        /// ```
        pub fn begin(&self) -> Result<SharedTransaction<Connection>, QueryError> {
            self.lock().execute_batch("BEGIN").map_err(QueryError::database)?;
            Ok(SharedTransaction::new(self.clone()))
        }

        /// Writes the pending changes in their order, all or none, and returns the number of
        /// rows they changed, like `SaveChanges`. When one fails, the changes written before
        /// it are rolled back and every change stays pending.
        ///
        /// ```ignore
        /// db.user.add(&user);
        /// db.order.remove(&order);
        /// let rows = conn.save_changes()?;
        /// ```
        pub fn save_changes(&self) -> Result<usize, QueryError> {
            let changes = self.pending_changes();
            if changes.is_empty() {
                return Ok(0);
            }
            let connection = self.lock();
            connection.execute_batch("SAVEPOINT linqrs_save_changes").map_err(QueryError::database)?;
            let written = changes.iter().try_fold(0, |written, change| {
                let query = change.to_sql(&Sqlite);
                let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
                let changed = statement.execute(rusqlite::params_from_iter(query.params.iter().map(Param))).map_err(QueryError::database)?;
                if changed == 0 && change.needs_row() {
                    return Err(QueryError::RowNotFound { sql: query.sql });
                }
                Ok(written + changed)
            });
            let end = if written.is_ok() {
                "RELEASE linqrs_save_changes"
            } else {
                "ROLLBACK TO linqrs_save_changes; RELEASE linqrs_save_changes"
            };
            connection.execute_batch(end).map_err(QueryError::database)?;
            let written = written?;
            self.mark_saved(changes.len());
            Ok(written)
        }
    }

    impl SharedConnection<Connection> {
        /// Runs several queries together and returns their results, in order. They run
        /// under one lock and in one savepoint, so they all see the same state of the
        /// database and no other query on the connection runs between them.
        ///
        /// ```ignore
        /// let (user, count, orders) = conn.batch((
        ///     query!(db.user.where_(|u| u.id == 1)).first(),
        ///     db.order.count(),
        ///     query!(db.order.where_(|o| o.user_id == 1)),
        /// ))?;
        /// ```
        pub fn batch<B: Batch>(&self, batch: B) -> Result<B::Output, QueryError> {
            let queries = batch.batch_queries(&Sqlite);
            let connection = self.lock();
            connection.execute_batch("SAVEPOINT linqrs_batch").map_err(QueryError::database)?;
            let results: Result<Vec<_>, _> = queries.iter().map(|query| fetch(&connection, query)).collect();
            connection.execute_batch("RELEASE linqrs_batch").map_err(QueryError::database)?;
            batch.batch_decode(results?)
        }
    }

    impl Executor for SharedConnection<Connection> {
        type Dialect = Sqlite;

        fn dialect(&self) -> &Sqlite {
            &Sqlite
        }

        fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            fetch(&self.lock(), query)
        }

        fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
            execute(&self.lock(), query)
        }
    }

    impl SharedTransaction<Connection> {
        /// Commits the transaction.
        ///
        /// ```ignore
        /// transaction.commit()?;
        /// ```
        pub fn commit(mut self) -> Result<(), QueryError> {
            self.finish();
            self.connection().lock().execute_batch("COMMIT").map_err(QueryError::database)
        }

        /// Rolls the transaction back, as dropping it does.
        ///
        /// ```ignore
        /// transaction.rollback()?;
        /// ```
        pub fn rollback(mut self) -> Result<(), QueryError> {
            self.finish();
            self.connection().lock().execute_batch("ROLLBACK").map_err(QueryError::database)
        }
    }
}
