//! [`Executor`] for `rusqlite`, with the `db-sqlite` feature.

use rusqlite::types::{ToSqlOutput, Value as SqliteValue, ValueRef};
use rusqlite::{Connection, ToSql, Transaction};

use super::sqlite_functions::{define_math, needs_math};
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

    fn fetch_each(&self, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
        each_row(self, query, each)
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

    fn fetch_each(&self, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
        each_row(self, query, each)
    }
}

/// Defines the math functions the statement calls, which the bundled SQLite lacks.
fn prepare_functions(connection: &Connection, query: &SqlQuery) -> Result<(), QueryError> {
    if needs_math(&query.sql) {
        define_math(connection).map_err(QueryError::database)?;
    }
    Ok(())
}

/// Runs a statement without rows and returns the number of rows it changed.
fn execute(connection: &Connection, query: &SqlQuery) -> Result<u64, QueryError> {
    prepare_functions(connection, query)?;
    let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
    let changed = statement.execute(rusqlite::params_from_iter(query.params.iter().map(Param))).map_err(QueryError::database)?;
    Ok(changed as u64)
}

fn fetch(connection: &Connection, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    let mut result = Vec::new();
    each_row(connection, query, &mut |values| {
        result.push(values);
        Ok(())
    })?;
    Ok(result)
}

/// Runs a query and calls `each` with every row as SQLite reads it.
fn each_row(connection: &Connection, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
    prepare_functions(connection, query)?;
    let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
    let width = statement.column_count();
    let params = rusqlite::params_from_iter(query.params.iter().map(Param));
    let mut rows = statement.query(params).map_err(QueryError::database)?;
    while let Some(row) = rows.next().map_err(QueryError::database)? {
        let values = (0..width)
            .map(|column| row.get_ref(column).map_err(QueryError::database).and_then(value))
            .collect::<Result<Vec<_>, _>>()?;
        each(values)?;
    }
    Ok(())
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
    use std::sync::{Arc, Mutex, MutexGuard};

    use rusqlite::Connection;

    use super::{each_row, execute, fetch};
    use crate::query::schema::{APPLIED, HISTORY, RECORD};
    use crate::query::shared::Sealed;
    use crate::query::tracker::TransactionEnd;
    use crate::query::{Batch, BlockingContext, Migration, Executor, QueryError, SharedConnection, SharedDriver, SharedTransaction, Sqlite, SqlQuery, Value};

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

    /// Ends the savepoint `name`, keeping what it wrote when `keep` is set. When the release
    /// fails, as it does for a deferred foreign key that is not satisfied, the savepoint is
    /// rolled back instead, so that no transaction stays open.
    fn end_savepoint(connection: &Connection, name: &str, keep: bool) -> Result<(), QueryError> {
        if keep {
            match connection.execute_batch(&format!("RELEASE {name}")) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let _ = connection.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
                    return Err(QueryError::database(error));
                }
            }
        }
        connection.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}")).map_err(QueryError::database)
    }

    impl SharedConnection<Connection> {
        /// Opens the SQLite database at `path`, creating it when it is missing, and shares
        /// the connection.
        ///
        /// ```ignore
        /// let conn = SharedConnection::open("app.db")?;
        /// let users: Table<User, _> = Table::from_source(conn.clone());
        /// ```
        pub fn open(path: impl AsRef<Path>) -> Result<Self, QueryError> {
            Connection::open(path).map(Self::new).map_err(QueryError::database)
        }

        /// Locks the connection for direct use, such as creating tables. Queries on the
        /// connection wait until the guard is dropped, so do not run one while holding it.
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
        /// let transaction = conn.begin_transaction()?;
        /// db.user.add(&user);
        /// conn.save_changes()?;
        /// transaction.commit()?;
        /// ```
        pub fn begin_transaction(&self) -> Result<SharedTransaction<Connection>, QueryError> {
            let connection = self.lock();
            connection.execute_batch("BEGIN").map_err(QueryError::database)?;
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
            let connection = self.lock();
            let mut save = self.tracker().start_save();
            if save.changes.is_empty() {
                return Ok(0);
            }
            connection.execute_batch("SAVEPOINT linqrs_save_changes").map_err(QueryError::database)?;
            // The keys the database generated reach their `Added` only once the save commits.
            let mut keys = Vec::new();
            let mut conflict = None;
            let written = save.changes.iter().enumerate().try_fold(0, |written, (position, change)| {
                let query = change.to_sql(&Sqlite);
                let changed = match change.returning_slot() {
                    Some(slot) => {
                        let rows = fetch(&connection, &query)?;
                        if let Some(Value::Int(key)) = rows.first().and_then(|row| row.first()) {
                            keys.push((Arc::clone(slot), *key));
                        }
                        rows.len()
                    }
                    None => execute(&connection, &query)? as usize,
                };
                if changed == 0 && change.needs_row() {
                    conflict = Some(position);
                    return Err(QueryError::RowNotFound { sql: query.sql });
                }
                Ok(written + changed)
            });
            let ended = end_savepoint(&connection, "linqrs_save_changes", written.is_ok());
            match written.and_then(|written| ended.map(|()| written)) {
                Ok(written) => {
                    let mut tracker = self.tracker();
                    tracker.take_changes(&mut save);
                    for (slot, key) in keys {
                        let _ = slot.set(key);
                    }
                    tracker.finish_save(save);
                    Ok(written)
                }
                Err(error) => {
                    self.tracker().fail_save(save, conflict);
                    Err(error)
                }
            }
        }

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
            end_savepoint(&connection, "linqrs_batch", true)?;
            let output = batch.batch_decode(results?)?;
            self.tracker().load(batch.batch_snapshots(&output));
            Ok(output)
        }
    }

    /// The ids of the applied migrations, in the order they were applied.
    fn applied(connection: &Connection) -> Result<Vec<String>, QueryError> {
        let mut statement = connection.prepare(APPLIED).map_err(QueryError::database)?;
        let ids = statement.query_map([], |row| row.get(0)).map_err(QueryError::database)?;
        ids.collect::<Result<_, _>>().map_err(QueryError::database)
    }

    impl SharedConnection<Connection> {
        /// The ids of the migrations `migrate` applied, in the order it applied them, like
        /// `GetAppliedMigrations()`.
        ///
        /// ```ignore
        /// let applied = conn.applied_migrations()?;
        /// ```
        pub fn applied_migrations(&self) -> Result<Vec<String>, QueryError> {
            let connection = self.lock();
            connection.execute_batch(HISTORY).map_err(QueryError::database)?;
            applied(&connection)
        }

        /// Applies the migrations that were not applied yet, in their order, and returns their
        /// ids, like `Database.Migrate()`. Each runs in its own savepoint with the record of it
        /// in `__linqrs_migrations`: one that fails is rolled back, the ones before it stay
        /// applied, and the error is [`QueryError::Migration`].
        ///
        /// ```ignore
        /// let ran = conn.migrate(MIGRATIONS)?;
        /// ```
        pub fn migrate(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            let connection = self.lock();
            connection.execute_batch(HISTORY).map_err(QueryError::database)?;
            let applied = applied(&connection)?;
            let mut ran = Vec::new();
            for migration in migrations.iter().filter(|migration| !applied.iter().any(|id| id == migration.id())) {
                let failed = |source| QueryError::Migration {
                    id: migration.id().to_owned(),
                    source: Box::new(source),
                };
                connection.execute_batch("SAVEPOINT linqrs_migration").map_err(QueryError::database)?;
                let result = connection
                    .execute_batch(migration.sql())
                    .and_then(|()| connection.execute(RECORD, [migration.id()]).map(drop))
                    .map_err(QueryError::database);
                end_savepoint(&connection, "linqrs_migration", result.is_ok()).map_err(failed)?;
                result.map_err(failed)?;
                ran.push(migration.id());
            }
            Ok(ran)
        }
    }

    impl BlockingContext for SharedConnection<Connection> {
        type Transaction = SharedTransaction<Connection>;

        fn save_blocking(&self) -> Result<usize, QueryError> {
            self.save_changes()
        }

        fn begin_blocking(&self) -> Result<SharedTransaction<Connection>, QueryError> {
            self.begin_transaction()
        }

        fn migrate_blocking(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            self.migrate(migrations)
        }

        fn applied_blocking(&self) -> Result<Vec<String>, QueryError> {
            self.applied_migrations()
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

        fn fetch_each(&self, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
            each_row(&self.lock(), query, each)
        }
    }

    impl SharedTransaction<Connection> {
        /// Commits the transaction, like `Commit`. When the commit fails, the transaction
        /// is rolled back.
        ///
        /// ```ignore
        /// transaction.commit()?;
        /// ```
        pub fn commit(mut self) -> Result<(), QueryError> {
            // The lock is released before `self` drops, which rolls back after a failed commit.
            let committed = self.connection().lock().execute_batch("COMMIT");
            committed.map_err(QueryError::database)?;
            self.finish(TransactionEnd::Committed);
            Ok(())
        }

        /// Rolls the transaction back, like `Rollback`, as dropping it does.
        ///
        /// ```ignore
        /// transaction.rollback()?;
        /// ```
        pub fn rollback(mut self) -> Result<(), QueryError> {
            let rolled_back = self.connection().lock().execute_batch("ROLLBACK");
            rolled_back.map_err(QueryError::database)?;
            self.finish(TransactionEnd::RolledBack);
            Ok(())
        }
    }
}
