//! [`Executor`] for `rusqlite`, with the `db-sqlite` feature.

use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::types::{ToSqlOutput, Value as SqliteValue, ValueRef};
use rusqlite::{Connection, Statement, ToSql, Transaction};

#[cfg(feature = "dbctx")]
use super::TableSchema;
use super::sqlite_functions::{define_functions, is_one_write, needs_functions};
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

    #[cfg(feature = "dbctx")]
    fn create_tables(&self, tables: &[TableSchema]) -> Result<bool, QueryError> {
        shared::create_tables(self, tables)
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

    #[cfg(feature = "dbctx")]
    fn create_tables(&self, tables: &[TableSchema]) -> Result<bool, QueryError> {
        shared::create_tables(self, tables)
    }
}

/// Defines the functions the statement calls and SQLite lacks.
fn prepare_functions(connection: &Connection, query: &SqlQuery) -> Result<(), QueryError> {
    if needs_functions(&query.sql) {
        define_functions(connection, &query.sql).map_err(QueryError::database)?;
    }
    Ok(())
}

/// Runs SQL, which may be several statements, and returns the number of rows it changed.
fn execute(connection: &Connection, query: &SqlQuery) -> Result<u64, QueryError> {
    prepare_functions(connection, query)?;
    if is_one_write(&query.sql) {
        let mut statement = connection.prepare_cached(&query.sql).map_err(QueryError::database)?;
        run_to_end(&mut statement, &query.params)?;
        return Ok(connection.changes());
    }
    let mut statements = rusqlite::Batch::new(connection, &query.sql);
    let mut params = query.params.as_slice();
    let mut changed = 0;
    // SQLite compiles a statement when the ones before it have run, so it may use their tables.
    while let Some(mut statement) = statements.next().map_err(QueryError::database)? {
        let (own, rest) = params.split_at(statement.parameter_count().min(params.len()));
        params = rest;
        let before = connection.total_changes();
        run_to_end(&mut statement, own)?;
        if connection.total_changes() != before {
            changed += connection.changes();
        }
    }
    Ok(changed)
}

/// Runs `statement` until it is done, which one with rows, such as those of `RETURNING`, is after the
/// last of them.
fn run_to_end(statement: &mut Statement<'_>, params: &[Value]) -> Result<(), QueryError> {
    let mut rows = statement.query(rusqlite::params_from_iter(params.iter().map(Param))).map_err(QueryError::database)?;
    while rows.next().map_err(QueryError::database)?.is_some() {}
    Ok(())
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
    use std::sync::{Mutex, MutexGuard};
    use std::time::Duration;

    use rusqlite::{Connection, ErrorCode, Transaction};

    use super::{each_row, execute, fetch};
    use crate::query::schema::{self, FOREIGN_KEY_CHECK, FOREIGN_KEYS, FOREIGN_KEYS_OFF, FOREIGN_KEYS_ON, History, NEW_DATABASE, SchemaChange, Step, USE_WAL, WAL_TRIES, find_table, plain};
    use crate::query::execute::rows;
    use crate::query::row::read_rows;
    use crate::query::change::next_number;
    use crate::query::interceptor::Running;
    use crate::query::shared::{COMMAND_TIMEOUT, SavepointStatement, Scope, Sealed, row_of};
    use crate::query::tracker::TransactionEnd;
    use crate::query::{Database, Batch, BlockingContext, BlockingDatabase, EntityValues, Executor, FromRow, Migration, QueryError, RawSql, SharedConnection, SharedDriver, SharedTransaction, SqlQuery, Sqlite, TableSchema, Value};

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

    /// Runs statements without parameters or rows.
    fn run(connection: &Connection, sql: &str) -> Result<(), QueryError> {
        connection.execute_batch(sql).map_err(QueryError::database)
    }

    /// Runs `group` in `scope`: what it wrote is kept when it succeeds, and undone when it or the
    /// commit fails, as a commit does for a deferred foreign key that is not satisfied, so that
    /// no transaction stays open.
    fn scoped<T>(connection: &Connection, scope: &Scope, group: impl FnOnce() -> Result<T, QueryError>) -> Result<T, QueryError> {
        run(connection, scope.begin)?;
        let result = group().and_then(|value| run(connection, scope.commit).map(|()| value));
        if result.is_err() {
            for statement in scope.rollback {
                let _ = run(connection, statement);
            }
        }
        result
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
            let connection = Connection::open(path).map_err(QueryError::database)?;
            connection.busy_timeout(COMMAND_TIMEOUT).map_err(QueryError::database)?;
            Ok(Self::new(connection))
        }

        /// How long a statement waits from now on while another connection writes, before it fails with "database
        /// is locked", like `SetCommandTimeout`. It is 30 seconds on a connection from [`open`](Self::open), as in
        /// Entity Framework, and what the driver has chosen on any other: 5 seconds. The time in which a
        /// statement runs does not count.
        ///
        /// ```ignore
        /// db.source().set_command_timeout(Duration::from_secs(5))?;
        /// ```
        pub fn set_command_timeout(&self, timeout: Duration) -> Result<(), QueryError> {
            self.lock().busy_timeout(timeout).map_err(QueryError::database)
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
        /// connection until it ends, like `Database.BeginTransaction()`. It takes the write
        /// lock at once, as Microsoft.Data.Sqlite does, and waits for another writer to finish.
        ///
        /// ```ignore
        /// let transaction = conn.begin_transaction()?;
        /// db.user.add(&user);
        /// conn.save_changes()?;
        /// transaction.commit()?;
        /// ```
        pub fn begin_transaction(&self) -> Result<SharedTransaction<Connection>, QueryError> {
            self.begin(Scope::TRANSACTION.begin)
        }

        /// Starts a transaction that takes the write lock only at its first write, like
        /// `BeginTransaction(deferred: true)` of Microsoft.Data.Sqlite. Use it to read several
        /// times from one state of the database, without blocking writers when the database has
        /// write-ahead logging. A write in it fails with "database is locked" when another
        /// connection wrote after its first read.
        ///
        /// ```ignore
        /// let snapshot = conn.begin_deferred_transaction()?;
        /// let (users, orders) = (db.user.to_list()?, db.order.to_list()?);
        /// snapshot.commit()?;
        /// ```
        pub fn begin_deferred_transaction(&self) -> Result<SharedTransaction<Connection>, QueryError> {
            self.begin("BEGIN DEFERRED")
        }

        fn begin(&self, begin: &str) -> Result<SharedTransaction<Connection>, QueryError> {
            let connection = self.lock();
            run(&connection, begin)?;
            Ok(SharedTransaction::new(self.clone()))
        }

        /// Writes the pending changes, all or none, and returns the number of rows they changed,
        /// like `SaveChanges`. When one fails, the changes written before it are rolled back and
        /// every change stays pending.
        ///
        /// The changes are written in the order in which they were queued, except where the foreign
        /// keys and unique indexes of the entities need another one, as in Entity Framework: a row
        /// comes after those that it refers to and goes before them, and it takes a unique value
        /// after another row gave it up.
        ///
        /// ```ignore
        /// db.user.add(&user);
        /// db.order.remove(&order);
        /// let rows = conn.save_changes()?;
        /// ```
        pub fn save_changes(&self) -> Result<usize, QueryError> {
            let connection = self.lock();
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
            let mut conflict = None;
            let written = scoped(&connection, &Scope::SAVE, || {
                (0..save.len()).try_fold(0, |written, position| {
                    let change = save.change(position)?;
                    let (query, needs_row) = (change.to_sql(&Sqlite), change.needs_row());
                    let returns = change.returns();
                    let running = self.interceptors().start(&query)?;
                    let query = Running::command(&running, &query).clone();
                    let changed = if returns {
                        let mut rows = Running::end(running, fetch(&connection, &query))?;
                        let count = rows.len();
                        if count > 0 {
                            save.record(position, rows.swap_remove(0))?;
                        }
                        count
                    } else {
                        rows(Running::end(running, execute(&connection, &query))?)
                    };
                    if changed == 0 && needs_row {
                        conflict = Some(position);
                        return Err(save.not_found(position));
                    }
                    Ok(written + changed)
                })
            });
            match &written {
                Ok(_) => self.tracker().finish_save(save),
                Err(_) => self.tracker().fail_save(save, conflict),
            }
            drop(connection);
            self.interceptors().saved(&written);
            written
        }

        /// Runs SQL written by hand and returns the number of rows it changed, like `ExecuteSql`. See
        /// `DbContext::execute_sql`.
        ///
        /// ```ignore
        /// let closed = conn.execute_sql(sql!("UPDATE orders SET closed = 1 WHERE total < {}", 5))?;
        /// ```
        pub fn execute_sql(&self, sql: RawSql) -> Result<usize, QueryError> {
            sql.execute_on(self)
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
            let run = |query: &SqlQuery| {
                let running = self.interceptors().start(query)?;
                let rows = fetch(&connection, Running::command(&running, query));
                Running::end(running, rows)
            };
            let results = scoped(&connection, &Scope::BATCH, || queries.iter().map(run).collect())?;
            let output = batch.batch_decode(results)?;
            self.tracker().load(batch.batch_snapshots(&output));
            Ok(output)
        }
    }

    /// The applied migrations: none before the first one, which creates the history.
    fn history(connection: &Connection) -> Result<History, QueryError> {
        if fetch(connection, &schema::find_history())?.is_empty() {
            return Ok(History::default());
        }
        let lacks_checksums = fetch(connection, &Database::Sqlite.find_checksums())?.is_empty();
        let rows = read_rows(fetch(connection, &Database::Sqlite.read_history(!lacks_checksums))?)?;
        Ok(History { rows, lacks_checksums })
    }

    /// Records the checksums of applied `migrations` in the transaction that is open.
    fn record_checksums(connection: &Connection, migrations: &[&Migration]) -> Result<bool, QueryError> {
        // Another program may have added the column meanwhile.
        if fetch(connection, &Database::Sqlite.find_checksums())?.is_empty() {
            run(connection, Database::Sqlite.add_checksums())?;
        }
        for migration in migrations {
            execute(connection, &Database::Sqlite.record_checksum(migration))?;
        }
        Ok(true)
    }

    /// Whether a statement failed because another connection holds a lock.
    fn is_busy(error: &QueryError) -> bool {
        let QueryError::Database(error) = error else {
            return false;
        };
        error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code) == Some(ErrorCode::DatabaseBusy)
    }

    /// Turns on write-ahead logging in a new database, as Entity Framework does in one that it
    /// creates, so that a writer and the readers do not wait for each other. SQLite cannot do it
    /// in a transaction.
    fn use_wal(connection: &Connection) -> Result<(), QueryError> {
        let mut tries = 0;
        while connection.is_autocommit() && !fetch(connection, &plain(NEW_DATABASE))?.is_empty() {
            tries += 1;
            match fetch(connection, &plain(USE_WAL)) {
                // The transaction waits until no other connection uses the database.
                Err(error) if tries < WAL_TRIES && is_busy(&error) => run(connection, "BEGIN EXCLUSIVE; ROLLBACK")?,
                changed => return changed.map(drop),
            }
        }
        Ok(())
    }

    /// Changes the schema in a transaction, or in a savepoint of the one that is open, and
    /// returns whether there was anything to change. The first table and the first migration create
    /// the database.
    fn change_schema(connection: &Connection, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
        if !matches!(change, SchemaChange::DropAll(_)) {
            use_wal(connection)?;
        }
        let nested = !connection.is_autocommit();
        let unchecked = change.turns_foreign_keys_off(nested) && fetch(connection, &plain(FOREIGN_KEYS))? == [[Value::Int(1)]];
        if unchecked && nested {
            return Err(schema::foreign_keys_in_transaction());
        }
        if unchecked {
            run(connection, FOREIGN_KEYS_OFF)?;
        }
        let changed = scoped(connection, if nested { &Scope::SCHEMA } else { &Scope::TRANSACTION }, || match change {
            SchemaChange::Create(tables) => create_missing(connection, tables),
            SchemaChange::Migrate(step) => run_migration(connection, *step, unchecked),
            SchemaChange::Checksums(migrations) => record_checksums(connection, migrations),
            SchemaChange::DropAll(_) => drop_all(connection),
        });
        if unchecked {
            run(connection, FOREIGN_KEYS_ON)?;
        }
        changed
    }

    /// Creates those of `tables` that do not exist, all or none, and returns whether there was one.
    pub(super) fn create_tables(connection: &Connection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        schema::check_schemas(tables, Database::Sqlite)?;
        for table in tables {
            // With every table there, it writes nothing, so that it does not wait for a writer.
            if fetch(connection, &find_table(table.name()))?.is_empty() {
                return change_schema(connection, &SchemaChange::Create(tables));
            }
        }
        Ok(false)
    }

    /// Creates those of `tables` that do not exist in the transaction that is open, and returns
    /// whether there was one: another process may have created them meanwhile.
    fn create_missing(connection: &Connection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        let mut created = false;
        for table in tables {
            if fetch(connection, &find_table(table.name()))?.is_empty() {
                table.statements().into_iter().try_for_each(|sql| run(connection, sql))?;
                created = true;
            }
        }
        Ok(created)
    }

    /// Runs `migration` in the transaction that is open, and returns whether it did: another
    /// process may have applied it since the history was read.
    fn run_migration(connection: &Connection, step: Step<'_>, unchecked: bool) -> Result<bool, QueryError> {
        execute(connection, &schema::create_history())?;
        if fetch(connection, &step.find_record(Database::Sqlite))?.is_empty() == step.is_back {
            return Ok(false);
        }
        // The check fails for a foreign key that refers to no key, which the script may correct.
        let broken = if unchecked { fetch(connection, &plain(FOREIGN_KEY_CHECK)).unwrap_or_default() } else { Vec::new() };
        run(connection, step.sql())?;
        if unchecked {
            schema::check_references(broken, &fetch(connection, &plain(FOREIGN_KEY_CHECK))?)?;
        }
        execute(connection, &step.record(Database::Sqlite))?;
        Ok(true)
    }

    /// Drops every table and view in the transaction that is open, and returns whether there was
    /// one.
    fn drop_all(connection: &Connection) -> Result<bool, QueryError> {
        let tables = read_rows(fetch(connection, &plain(schema::TABLES))?)?;
        run(connection, &schema::drop_script(&tables))?;
        Ok(!tables.is_empty())
    }

    impl BlockingDatabase for Connection {
        fn delete_blocking(&self, schemas: &[String]) -> Result<bool, QueryError> {
            change_schema(self, &SchemaChange::DropAll(schemas))
        }
    }

    impl BlockingDatabase for Transaction<'_> {
        fn delete_blocking(&self, schemas: &[String]) -> Result<bool, QueryError> {
            change_schema(self, &SchemaChange::DropAll(schemas))
        }
    }

    impl BlockingDatabase for SharedConnection<Connection> {
        fn delete_blocking(&self, schemas: &[String]) -> Result<bool, QueryError> {
            self.lock().delete_blocking(schemas)
        }
    }

    impl SharedConnection<Connection> {
        /// Writes the entities for the tables and views of the database, or for some `tables` of it, with a context named
        /// `context`, like `dotnet ef dbcontext scaffold`. SQLite does not tell a `bool` or a date from a number or a text
        /// unless the type of the column has such a name, so read the program and change the types that you know better.
        ///
        /// ```ignore
        /// std::fs::write("src/model.rs", conn.scaffold("ShopDb", &[])?)?;
        /// ```
        pub fn scaffold(&self, context: &str, tables: &[&str]) -> Result<String, QueryError> {
            let found = super::super::model_diff::found(&self.lock()).map_err(QueryError::database)?;
            super::super::reverse::program(&found, super::super::Database::Sqlite, context, &[], tables)
        }

        /// The ids of the migrations `migrate` applied, in the order it applied them, like
        /// `GetAppliedMigrations()`.
        ///
        /// ```ignore
        /// let applied = conn.applied_migrations()?;
        /// ```
        pub fn applied_migrations(&self) -> Result<Vec<String>, QueryError> {
            Ok(history(&self.lock())?.ids())
        }

        /// Records that the database is right although the SQL of applied migrations was changed since, and returns their
        /// ids. Without it, [`migrate`](Self::migrate) refuses them with [`QueryError::MigrationsChanged`]. It runs none of
        /// them.
        ///
        /// ```ignore
        /// let accepted = conn.accept_changed_migrations(MIGRATIONS)?;
        /// ```
        pub fn accept_changed_migrations(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            let connection = self.lock();
            let (changed, _) = history(&connection)?.changed(migrations);
            if !changed.is_empty() {
                change_schema(&connection, &SchemaChange::Checksums(&changed))?;
            }
            Ok(changed.iter().map(|migration| migration.id()).collect())
        }

        /// Runs what leads to `target`, or to the last one of `migrations`.
        fn migrate_along(&self, migrations: &[Migration], target: Option<&str>) -> Result<Vec<&'static str>, QueryError> {
            let connection = self.lock();
            let history = history(&connection)?;
            let (steps, unknown) = history.steps(migrations, target)?;
            if history.lacks_checksums || !unknown.is_empty() {
                change_schema(&connection, &SchemaChange::Checksums(&unknown))?;
            }
            let mut ran = Vec::new();
            for step in steps {
                if change_schema(&connection, &SchemaChange::Migrate(step)).map_err(|source| step.migration.failed(source))? {
                    ran.push(step.migration.id());
                }
            }
            Ok(ran)
        }

        /// Applies the migrations that were not applied yet, in their order, and returns their
        /// ids, like `Database.Migrate()`. Each runs in its own transaction with the record of
        /// it in `__linqrs_migrations`: one that fails is rolled back, the ones before it stay
        /// applied, and the error is [`QueryError::Migration`]. Several processes can migrate
        /// at once: each migration runs in one of them while the others wait. In a transaction
        /// of yours, the migrations are part of it. The first migration of a new database turns
        /// on write-ahead logging before it runs, as `ensure_created` does.
        ///
        /// ```ignore
        /// let ran = conn.migrate(MIGRATIONS)?;
        /// ```
        pub fn migrate(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            self.migrate_along(migrations, None)
        }

        /// Takes the database to the migration named `target`, like `Migrator.Migrate("AddStars")`, and returns the ids of
        /// those that it ran, in this order: the applied ones after it are taken back, the last one first, and then those up
        /// to it are applied. `"0"` takes all of them back. Each needs its script [`down`](Migration::down), or nothing
        /// happens. What a migration has deleted does not come back.
        ///
        /// ```ignore
        /// conn.migrate_to(MIGRATIONS, "20240301_create_users")?;
        /// ```
        pub fn migrate_to(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError> {
            self.migrate_along(migrations, Some(target))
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

        fn reload_blocking<E: EntityValues + FromRow>(&self, entity: &mut E) -> Result<bool, QueryError> {
            // The connection stays locked, so that no save writes the row before it is tracked.
            let connection = self.lock();
            let values = self.tracker().values_of(entity).values;
            let loaded = row_of(&values).execute_on(&*connection)?;
            Ok(self.tracker().reload(entity, loaded))
        }

        fn migrate_blocking(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            self.migrate(migrations)
        }

        fn migrate_to_blocking(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError> {
            self.migrate_to(migrations, target)
        }

        fn accept_blocking(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
            self.accept_changed_migrations(migrations)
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
            let running = self.interceptors().start(query)?;
            let rows = fetch(&self.lock(), Running::command(&running, query));
            Running::end(running, rows)
        }

        fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
            let running = self.interceptors().start(query)?;
            let changed = execute(&self.lock(), Running::command(&running, query));
            Running::end(running, changed)
        }

        fn fetch_each(&self, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
            let running = self.interceptors().start(query)?;
            let read = each_row(&self.lock(), Running::command(&running, query), each);
            Running::end(running, read)
        }

        fn create_tables(&self, tables: &[TableSchema]) -> Result<bool, QueryError> {
            create_tables(&self.lock(), tables)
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

        /// Creates a savepoint, to which [`rollback_to_savepoint`](Self::rollback_to_savepoint) returns, like
        /// `CreateSavepoint`. Another one with the same name hides it until that is released.
        ///
        /// ```ignore
        /// transaction.create_savepoint("before_orders")?;
        /// if import_orders(&db).is_err() {
        ///     transaction.rollback_to_savepoint("before_orders")?;
        /// }
        /// transaction.commit()?;
        /// ```
        pub fn create_savepoint(&self, name: &str) -> Result<(), QueryError> {
            let connection = self.connection().lock();
            let number = next_number();
            run(&connection, &SavepointStatement::Create.sql(number))?;
            self.connection().tracker().create_savepoint(name, number);
            Ok(())
        }

        /// Takes back what was written since the savepoint was created, like `RollbackToSavepoint`. The
        /// savepoint stays, and those that were created after it are gone. The context knows the rows as it
        /// did then, so `update` writes an entity again whose save was taken back. In Entity Framework it is
        /// `Unchanged` and stays unsaved. Changes that wait for `save_changes` go on waiting.
        ///
        /// ```ignore
        /// transaction.rollback_to_savepoint("before_orders")?;
        /// ```
        pub fn rollback_to_savepoint(&self, name: &str) -> Result<(), QueryError> {
            let connection = self.connection().lock();
            let number = self.savepoint(name)?;
            run(&connection, &SavepointStatement::RollBack.sql(number))?;
            self.connection().tracker().rollback_to_savepoint(number);
            Ok(())
        }

        /// Forgets the savepoint and those that were created after it, like `ReleaseSavepoint`. What was
        /// written since stays a part of the transaction.
        ///
        /// ```ignore
        /// transaction.release_savepoint("before_orders")?;
        /// ```
        pub fn release_savepoint(&self, name: &str) -> Result<(), QueryError> {
            let connection = self.connection().lock();
            let number = self.savepoint(name)?;
            run(&connection, &SavepointStatement::Release.sql(number))?;
            self.connection().tracker().release_savepoint(number);
            Ok(())
        }
    }
}
