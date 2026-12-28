//! A connection of `sqlx` for blocking programs: each operation runs its async form on a runtime of its own.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::{Builder, Runtime};

use super::async_connection::AsyncDriver;
use super::execute::next_item;
use super::many_to_many::Between;
use super::{
    Added, AsyncContext, AsyncDatabase, AsyncExecutor, AsyncStreamExecutor, Batch, BlockingContext, BlockingDatabase, Change, ChangeQueue, DataSource, EntityValues, Executor, FromRow, Lookup, Migration, QueryError, RawSql,
    SharedConnection, SharedTransaction, Snapshot, SqlQuery, TableSchema, Updated, Value,
};

/// One database connection shared by every table of a blocking context, for a database whose driver is async, such as
/// PostgreSQL. It has the methods of a [`SharedConnection`] without `_async`: `save_changes`, `begin_transaction`, `batch`
/// and so on. The others, such as `add_interceptor` and `pending_changes`, are those of the `SharedConnection` in it.
///
/// Do not use it in async code: a runtime cannot wait for another one, which panics. That has `SharedConnection`.
///
/// ```ignore
/// let db = AppDb::new(BlockingConnection::open_postgres("postgres://localhost/shop")?);
/// db.user.add(&User { id: 0, name: "Eve".into(), age: 25, email: None });
/// db.save_changes()?;
/// ```
pub struct BlockingConnection<C: AsyncDriver> {
    // It goes before the runtime, which its connection needs.
    connection: SharedConnection<C>,
    runtime: Arc<Runtime>,
}

impl<C: AsyncDriver> Clone for BlockingConnection<C> {
    fn clone(&self) -> Self {
        BlockingConnection { connection: self.connection.clone(), runtime: Arc::clone(&self.runtime) }
    }
}

impl<C: AsyncDriver> fmt::Debug for BlockingConnection<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BlockingConnection").field(&self.connection).finish()
    }
}

impl<C: AsyncDriver> Deref for BlockingConnection<C> {
    type Target = SharedConnection<C>;

    fn deref(&self) -> &SharedConnection<C> {
        &self.connection
    }
}

impl<C: AsyncDriver> BlockingConnection<C> {
    /// Connects with `connect` on a new runtime.
    pub(crate) fn connect(connect: impl Future<Output = Result<SharedConnection<C>, QueryError>>) -> Result<Self, QueryError> {
        let runtime = Builder::new_current_thread().enable_all().build().map_err(QueryError::database)?;
        let connection = runtime.block_on(connect)?;
        Ok(BlockingConnection { connection, runtime: Arc::new(runtime) })
    }

    fn wait<T>(&self, operation: impl Future<Output = T>) -> T {
        self.runtime.block_on(operation)
    }

    /// Writes the pending changes, all or none, and returns the number of rows they changed, like `SaveChanges`. See
    /// [`save_changes_async`](SharedConnection::save_changes_async).
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// let rows = conn.save_changes()?;
    /// ```
    pub fn save_changes(&self) -> Result<usize, QueryError> {
        self.wait(self.connection.save_changes_async())
    }

    /// Runs SQL written by hand and returns the number of rows it changed, like `ExecuteSql`.
    ///
    /// ```ignore
    /// let closed = conn.execute_sql(sql!("UPDATE orders SET closed = true WHERE total < {}", 5))?;
    /// ```
    pub fn execute_sql(&self, sql: RawSql) -> Result<usize, QueryError> {
        self.wait(self.connection.execute_sql_async(sql))
    }

    /// Writes the entities for the tables of the database, like `dotnet ef dbcontext scaffold`. See
    /// [`scaffold_async`](SharedConnection::scaffold_async).
    ///
    /// ```ignore
    /// std::fs::write("src/model.rs", conn.scaffold("ShopDb", &[])?)?;
    /// ```
    pub fn scaffold(&self, context: &str, tables: &[&str]) -> Result<String, QueryError> {
        self.wait(self.connection.scaffold_async(context, tables))
    }

    /// The same for all tables of some `schemas`, and for some `tables` of others. See
    /// [`scaffold_schemas_async`](SharedConnection::scaffold_schemas_async).
    ///
    /// ```ignore
    /// std::fs::write("src/model.rs", conn.scaffold_schemas("ShopDb", &["sales"], &["hr.people"])?)?;
    /// ```
    pub fn scaffold_schemas(&self, context: &str, schemas: &[&str], tables: &[&str]) -> Result<String, QueryError> {
        self.wait(self.connection.scaffold_schemas_async(context, schemas, tables))
    }

    /// Runs several queries together and returns their results, in order. See
    /// [`batch_async`](SharedConnection::batch_async).
    ///
    /// ```ignore
    /// let (users, orders) = conn.batch((db.user.count(), db.order.count()))?;
    /// ```
    pub fn batch<B: Batch>(&self, batch: B) -> Result<B::Output, QueryError> {
        self.wait(self.connection.batch_async(batch))
    }

    /// Starts a transaction, like `BeginTransaction`. See
    /// [`begin_transaction_async`](SharedConnection::begin_transaction_async).
    ///
    /// ```ignore
    /// let transaction = conn.begin_transaction()?;
    /// conn.save_changes()?;
    /// transaction.commit()?;
    /// ```
    pub fn begin_transaction(&self) -> Result<BlockingTransaction<C>, QueryError> {
        let transaction = self.wait(self.connection.begin_transaction_async())?;
        Ok(BlockingTransaction { transaction: Some(transaction), connection: self.clone() })
    }

    /// Starts a transaction for several queries that read one state of the database. See
    /// [`begin_deferred_transaction_async`](SharedConnection::begin_deferred_transaction_async).
    ///
    /// ```ignore
    /// let snapshot = conn.begin_deferred_transaction()?;
    /// ```
    pub fn begin_deferred_transaction(&self) -> Result<BlockingTransaction<C>, QueryError> {
        let transaction = self.wait(self.connection.begin_deferred_transaction_async())?;
        Ok(BlockingTransaction { transaction: Some(transaction), connection: self.clone() })
    }

    /// Records that the database is right although the SQL of applied migrations was changed since. See
    /// [`accept_changed_migrations_async`](SharedConnection::accept_changed_migrations_async).
    ///
    /// ```ignore
    /// let accepted = conn.accept_changed_migrations(MIGRATIONS)?;
    /// ```
    pub fn accept_changed_migrations(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
        self.wait(self.connection.accept_changed_migrations_async(migrations))
    }

    /// The ids of the applied migrations, like `GetAppliedMigrations()`.
    ///
    /// ```ignore
    /// let applied = conn.applied_migrations()?;
    /// ```
    pub fn applied_migrations(&self) -> Result<Vec<String>, QueryError> {
        self.wait(self.connection.applied_migrations_async())
    }

    /// Applies the migrations that were not applied yet, like `Migrate()`. See
    /// [`migrate_async`](SharedConnection::migrate_async).
    ///
    /// ```ignore
    /// let ran = conn.migrate(MIGRATIONS)?;
    /// ```
    pub fn migrate(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
        self.wait(self.connection.migrate_async(migrations))
    }

    /// Takes the database to the migration named `target`, like `Migrator.Migrate("AddStars")`. See
    /// [`migrate_to_async`](SharedConnection::migrate_to_async).
    ///
    /// ```ignore
    /// conn.migrate_to(MIGRATIONS, "20240301_create_users")?;
    /// ```
    pub fn migrate_to(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError> {
        self.wait(self.connection.migrate_to_async(migrations, target))
    }

    /// How long a statement may take, like `SetCommandTimeout`. See
    /// [`set_command_timeout_async`](SharedConnection::set_command_timeout_async).
    ///
    /// ```ignore
    /// conn.set_command_timeout(Duration::from_secs(5))?;
    /// ```
    pub fn set_command_timeout(&self, timeout: Duration) -> Result<(), QueryError> {
        self.wait(self.connection.set_command_timeout_async(timeout))
    }
}

/// A transaction on a [`BlockingConnection`]. Dropping it without `commit` rolls it back at once.
#[must_use = "a transaction is rolled back when it is dropped without `commit`"]
pub struct BlockingTransaction<C: AsyncDriver> {
    /// `None` once it has ended.
    transaction: Option<SharedTransaction<C>>,
    connection: BlockingConnection<C>,
}

impl<C: AsyncDriver> fmt::Debug for BlockingTransaction<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BlockingTransaction").field(&self.transaction).finish()
    }
}

impl<C: AsyncDriver> Drop for BlockingTransaction<C> {
    fn drop(&mut self) {
        if self.transaction.take().is_some() {
            // The next use of the connection rolls back.
            let _ = self.connection.wait(async { self.connection.connection.lock().await.map(drop) });
        }
    }
}

impl<C: AsyncDriver> BlockingTransaction<C> {
    fn open(&self) -> &SharedTransaction<C> {
        self.transaction.as_ref().expect("only `commit` and `rollback` take it")
    }

    /// Commits the transaction, like `Commit`. When that fails, the transaction is rolled back.
    ///
    /// ```ignore
    /// transaction.commit()?;
    /// ```
    pub fn commit(mut self) -> Result<(), QueryError> {
        let transaction = self.transaction.take().expect("it has not ended");
        self.connection.wait(transaction.commit_async())
    }

    /// Rolls the transaction back, like `Rollback`.
    ///
    /// ```ignore
    /// transaction.rollback()?;
    /// ```
    pub fn rollback(mut self) -> Result<(), QueryError> {
        let transaction = self.transaction.take().expect("it has not ended");
        self.connection.wait(transaction.rollback_async())
    }

    /// Creates a savepoint, like `CreateSavepoint`. See
    /// [`create_savepoint_async`](SharedTransaction::create_savepoint_async).
    ///
    /// ```ignore
    /// transaction.create_savepoint("before_orders")?;
    /// ```
    pub fn create_savepoint(&self, name: &str) -> Result<(), QueryError> {
        self.connection.wait(self.open().create_savepoint_async(name))
    }

    /// Takes back what was written since the savepoint was created, like `RollbackToSavepoint`. See
    /// [`rollback_to_savepoint_async`](SharedTransaction::rollback_to_savepoint_async).
    ///
    /// ```ignore
    /// transaction.rollback_to_savepoint("before_orders")?;
    /// ```
    pub fn rollback_to_savepoint(&self, name: &str) -> Result<(), QueryError> {
        self.connection.wait(self.open().rollback_to_savepoint_async(name))
    }

    /// Forgets the savepoint and those that were created after it, like `ReleaseSavepoint`.
    ///
    /// ```ignore
    /// transaction.release_savepoint("before_orders")?;
    /// ```
    pub fn release_savepoint(&self, name: &str) -> Result<(), QueryError> {
        self.connection.wait(self.open().release_savepoint_async(name))
    }
}

impl<C: AsyncDriver> DataSource for BlockingConnection<C> {
    type Target = Self;

    const DATABASE: super::Database = C::DATABASE;

    fn target(&self) -> &Self {
        self
    }

    fn track(&self, snapshots: Vec<Snapshot>) {
        self.connection.track(snapshots);
    }

    fn look_up<E: EntityValues>(&self, entity: &E, position: usize, is_whole: bool) -> Lookup {
        self.connection.look_up(entity, position, is_whole)
    }

    fn leaving<T: EntityValues>(&self, rows: &[Vec<Value>], columns: &[usize]) -> Vec<bool> {
        self.connection.leaving::<T>(rows, columns)
    }

    fn leaving_between(&self, between: &Between, rows: &[Vec<Value>]) -> Vec<bool> {
        self.connection.leaving_between(between, rows)
    }

    fn track_loaded<E: EntityValues>(&self, entity: &E, lookup: Lookup) {
        self.connection.track_loaded(entity, lookup);
    }
}

impl<C: AsyncDriver> ChangeQueue for BlockingConnection<C> {
    fn queue(&self, change: Change) {
        self.connection.queue(change);
    }

    fn queue_insert<E: EntityValues>(&self, entity: &E) -> Added<E> {
        self.connection.queue_insert(entity)
    }

    fn queue_update<E: EntityValues>(&self, entity: &E) -> Updated<E> {
        self.connection.queue_update(entity)
    }

    fn queue_remove<E: EntityValues>(&self, entity: &E) {
        self.connection.queue_remove(entity);
    }

    fn forget<E: EntityValues>(&self, entity: &E) {
        self.connection.forget(entity);
    }
}

impl<C: AsyncDriver> Executor for BlockingConnection<C> {
    type Dialect = C::Dialect;

    fn dialect(&self) -> &C::Dialect {
        C::dialect()
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.wait(AsyncExecutor::fetch(&self.connection, query.clone()))
    }

    fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
        self.wait(AsyncExecutor::execute_non_query(&self.connection, query.clone()))
    }

    fn fetch_each(&self, query: &SqlQuery, each: &mut dyn FnMut(Vec<Value>) -> Result<(), QueryError>) -> Result<(), QueryError> {
        let mut rows = std::pin::pin!((&self.connection).fetch_stream(query.clone()));
        while let Some(row) = self.wait(next_item(rows.as_mut())) {
            each(row?)?;
        }
        Ok(())
    }

    fn create_tables(&self, tables: &[TableSchema]) -> Result<bool, QueryError> {
        self.wait(AsyncExecutor::create_tables(&self.connection, tables.to_vec()))
    }
}

impl<C: AsyncDriver> BlockingDatabase for BlockingConnection<C> {
    fn delete_blocking(&self, schemas: &[String]) -> Result<bool, QueryError> {
        self.wait(self.connection.delete_async(schemas))
    }
}

impl<C: AsyncDriver> BlockingContext for BlockingConnection<C> {
    type Transaction = BlockingTransaction<C>;

    fn save_blocking(&self) -> Result<usize, QueryError> {
        self.save_changes()
    }

    fn begin_blocking(&self) -> Result<BlockingTransaction<C>, QueryError> {
        self.begin_transaction()
    }

    fn reload_blocking<E: EntityValues + FromRow>(&self, entity: &mut E) -> Result<bool, QueryError> {
        self.wait(AsyncContext::reload_async(&self.connection, entity))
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
