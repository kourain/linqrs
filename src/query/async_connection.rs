//! A `SharedConnection` of `sqlx`, for every database: transactions, savepoints, `save_changes_async`, batches and
//! migrations. What differs between the databases is in their [`AsyncDriver`].

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::time::Duration;

use sqlx::Connection;
use sqlx::pool::{Pool, PoolConnection};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};

use super::change::next_number;
use super::dbctx::run_non_query;
use super::execute::rows;
use super::interceptor::{Interceptors, Running};
use super::row::read_rows;
use super::layout::Found;
use super::reverse;
use super::schema::{History, SchemaChange, check_schemas, plain};
use super::shared::{SavepointStatement, Scope, row_of};
use super::tracker::{Save, TransactionEnd};
use super::{
    AsyncContext, AsyncDatabase, AsyncExecutor, AsyncStreamExecutor, Batch, Dialect, EntityValues, FromRow, Migration, QueryError, RawSql, SharedConnection, SharedDriver, SharedTransaction, SqlQuery,
    TableSchema, Value,
};

/// The groups of statements that are all written or none is.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Save,
    Batch,
}

/// A connection that a pool may lend.
#[doc(hidden)]
pub trait Lent: Sized + Send + 'static {
    /// One of a pool, which goes back there when it is dropped.
    type Lease: DerefMut<Target = Self> + Send;

    /// Closes the connection instead, when it is dropped.
    fn close_on_drop(lease: &mut Self::Lease);
}

impl<C: Connection + 'static> Lent for C {
    type Lease = PoolConnection<C::Database>;

    fn close_on_drop(lease: &mut Self::Lease) {
        lease.close_on_drop();
    }
}

/// A connection to a database that a context can use.
#[doc(hidden)]
pub trait AsyncDriver: Lent + SharedDriver<Cell = Mutex<DriverCell<Self>>> {
    type Dialect: Dialect + Send + Sync + 'static;

    /// Whether a statement that was sent ends although its future is dropped, so that it must not run again. That
    /// of SQLite may never have begun.
    const ENDS_WHEN_DROPPED: bool;

    /// What begins another transaction when `error` has ended the one of the caller, so that what is written after it is
    /// rolled back with it, and [`COMMIT`](Self::COMMIT) fails.
    fn restart(error: &QueryError) -> Option<&'static str> {
        let _ = error;
        None
    }

    /// Commits a transaction of the caller.
    const COMMIT: &'static str = "COMMIT";

    /// Begins a transaction, and one that takes no lock before it writes.
    const BEGIN: &'static str;
    const BEGIN_DEFERRED: &'static str;

    fn dialect() -> &'static Self::Dialect;

    /// Runs a query and returns its rows.
    fn fetch_rows(&mut self, query: SqlQuery) -> impl Future<Output = Result<Vec<Vec<Value>>, QueryError>> + Send;

    /// Runs a statement and returns the number of rows it changed.
    fn execute_query(&mut self, query: SqlQuery) -> impl Future<Output = Result<u64, QueryError>> + Send;

    /// How many parameters a statement can have that adds several rows, or 0 for a database that gains nothing by it.
    const MOST_PARAMETERS: usize = 0;

    /// The difference between two keys that one statement has generated without `RETURNING`.
    fn key_step(&mut self) -> impl Future<Output = Result<i64, QueryError>> + Send {
        async { Ok(1) }
    }

    /// Runs a change without `RETURNING`, and returns the number of rows and the last key that it generated.
    fn execute_insert(&mut self, query: SqlQuery) -> impl Future<Output = Result<(u64, i64), QueryError>> + Send {
        async { self.execute_query(query).await.map(|rows| (rows, 0)) }
    }

    fn stream_rows(&mut self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send;

    /// Runs a statement without parameters or rows, such as `COMMIT`, that is sent at once.
    fn run(&mut self, sql: Cow<'static, str>) -> impl Future<Output = Result<(), QueryError>> + Send;

    /// The statements around a group, in a transaction of the caller or not.
    fn scope(group: Group, in_transaction: bool) -> &'static Scope;

    /// Whether a transaction is open: `known` says so of those that the connection has begun.
    fn has_transaction(&mut self, known: bool) -> impl Future<Output = Result<bool, QueryError>> + Send;

    /// How long a statement may take or wait.
    fn timeout_sql(timeout: Duration) -> String;

    /// Sets that.
    fn set_timeout(&mut self, timeout: Duration) -> impl Future<Output = Result<(), QueryError>> + Send {
        self.run(Self::timeout_sql(timeout).into())
    }

    /// Whether `error` says that there is no savepoint to release.
    fn is_released(error: &QueryError) -> bool {
        let _ = error;
        false
    }

    /// Changes the schema, all or nothing, and returns whether there was anything to change.
    fn change_schema(shared: &SharedConnection<Self>, connection: &mut Self, change: &SchemaChange<'_>) -> impl Future<Output = Result<bool, QueryError>> + Send;

    /// Finds the history of the migrations: a row, or none before the first one.
    fn find_history() -> SqlQuery;


    /// Finds the table or view `name`: a row, or none.
    fn find_table(name: &str) -> SqlQuery;

    /// The tables and views of the database.
    fn read_tables(&mut self) -> impl Future<Output = Result<Vec<Found>, QueryError>> + Send {
        async {
            let mut rows = [Vec::new(), Vec::new(), Vec::new()];
            for (rows, sql) in rows.iter_mut().zip(reverse::queries(Self::DATABASE)) {
                *rows = self.fetch_rows(plain(sql)).await?;
            }
            Ok(reverse::read(Self::DATABASE, rows))
        }
    }
}

/// A connection of its own, or one borrowed from a pool and given back when the last
/// clone of the [`SharedConnection`] is dropped.
#[doc(hidden)]
pub enum DriverCell<C: Lent> {
    Owned(C),
    Pooled(C::Lease),
}

impl<C: Lent> Deref for DriverCell<C> {
    type Target = C;

    fn deref(&self) -> &C {
        match self {
            DriverCell::Owned(connection) => connection,
            DriverCell::Pooled(connection) => connection,
        }
    }
}

impl<C: Lent> DerefMut for DriverCell<C> {
    fn deref_mut(&mut self) -> &mut C {
        match self {
            DriverCell::Owned(connection) => connection,
            DriverCell::Pooled(connection) => connection,
        }
    }
}

impl<C: Lent> DriverCell<C> {
    /// Gives the connection up. A pooled one that may still be in a transaction must not go back to the pool, where
    /// the next user would write into that transaction.
    pub(crate) fn release(&mut self, dirty: bool) {
        if dirty && let DriverCell::Pooled(connection) = self {
            C::close_on_drop(connection);
        }
    }
}

/// A connection of any driver as an executor.
struct On<'a, C>(&'a mut C);

impl<C: AsyncDriver> AsyncExecutor for On<'_, C> {
    type Dialect = C::Dialect;

    fn dialect(&self) -> &C::Dialect {
        C::dialect()
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.0.fetch_rows(query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        self.0.execute_query(query).await
    }
}

/// Commits the group of statements of `scope` when `result` is `Ok`, and undoes it when it is
/// not or when the commit fails, as it does for a deferred foreign key that is not satisfied.
pub(crate) async fn end_scope<C: AsyncDriver, T>(connection: &mut C, scope: &Scope, mut result: Result<T, QueryError>) -> Result<T, QueryError> {
    if result.is_ok()
        && let Err(error) = connection.run(scope.commit.into()).await
    {
        result = Err(error);
    }
    if result.is_err() {
        for statement in scope.rollback {
            let _ = connection.run((*statement).into()).await;
        }
    }
    result
}

/// Statements that undo an operation when its future is dropped before it ends: they run
/// on the next use of the connection.
pub(crate) struct Cleanup<'a, C: SharedDriver> {
    connection: &'a SharedConnection<C>,
    statements: &'static [&'static str],
}

impl<'a, C: SharedDriver> Cleanup<'a, C> {
    pub(crate) fn new(connection: &'a SharedConnection<C>, statements: &'static [&'static str]) -> Self {
        Cleanup { connection, statements }
    }

    /// The operation ended: nothing is left to undo.
    pub(crate) fn disarm(mut self) {
        self.statements = &[];
    }
}

impl<C: SharedDriver> Drop for Cleanup<'_, C> {
    fn drop(&mut self) {
        if !self.statements.is_empty() {
            self.connection.defer(self.statements.iter().map(|statement| (*statement).into()));
        }
    }
}

/// The statement for a savepoint that ends an operation whose future is dropped before: it runs on the next
/// use of the connection.
struct Undo<'a, C: AsyncDriver> {
    connection: &'a SharedConnection<C>,
    number: u64,
    statement: Option<SavepointStatement>,
}

impl<C: AsyncDriver> Undo<'_, C> {
    /// Whether the context knows the savepoint, which it does not while that is created.
    fn is_known(&self) -> bool {
        self.connection.tracker().has_savepoint(self.number)
    }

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

impl<C: AsyncDriver> Drop for Undo<'_, C> {
    fn drop(&mut self) {
        if let Some(statement) = self.statement.take() {
            // One that ends all the same must not run twice, but what it has created goes.
            if !C::ENDS_WHEN_DROPPED || matches!(statement, SavepointStatement::Release) && !self.is_known() {
                self.connection.defer([statement.sql(self.number).into()]);
            }
            self.record(Some(statement));
        }
    }
}

impl<C: AsyncDriver> SharedConnection<C> {
    /// How long a statement waits from now on while another connection writes, before it fails, like
    /// `SetCommandTimeout`. On SQLite it is 30 seconds on a connection from `connect`, as in Entity Framework, and what
    /// the pool or the options say on any other: 5 seconds by default. The time in which a statement runs does not count
    /// there. On PostgreSQL it is the longest time for a statement as a whole, 30 seconds on a connection from `connect_postgres`.
    ///
    /// ```ignore
    /// db.source().set_command_timeout_async(Duration::from_secs(5)).await?;
    /// ```
    pub async fn set_command_timeout_async(&self, timeout: Duration) -> Result<(), QueryError> {
        self.lock().await?.set_timeout(timeout).await
    }

    /// Takes a connection from `pool` and shares it, like a `DbContext` scoped to one
    /// request. The connection goes back to the pool when the last clone is dropped, or
    /// is closed when a transaction may still be open on it.
    ///
    /// ```ignore
    /// let conn = SharedConnection::acquire(&pool).await?;
    /// let db = AppDb::new(conn);
    /// ```
    pub async fn acquire<DB: sqlx::Database<Connection = C>>(pool: &Pool<DB>) -> Result<Self, QueryError>
    where
        C: Connection<Database = DB> + Lent<Lease = PoolConnection<DB>>,
    {
        let connection = pool.acquire().await.map_err(QueryError::database)?;
        Ok(Self::from_cell(Mutex::new(DriverCell::Pooled(connection))))
    }

    /// Locks the connection for direct use, such as creating tables. Queries on the
    /// connection wait until the guard is dropped, so do not run one while holding it.
    ///
    /// ```ignore
    /// sqlx::raw_sql("CREATE TABLE users (id INTEGER PRIMARY KEY)").execute(&mut *conn.lock().await?).await?;
    /// ```
    pub async fn lock(&self) -> Result<MappedMutexGuard<'_, C>, QueryError> {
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
    async fn lock_cell(&self) -> MutexGuard<'_, DriverCell<C>> {
        let mut cell = self.cell().lock().await;
        let deferred = self.deferred();
        if !deferred.is_empty() {
            for statement in &deferred {
                // What a cancelled operation started may have ended already, and then
                // there is nothing to undo: the error is expected.
                let _ = cell.run(statement.clone()).await;
            }
            self.ran_deferred(deferred.len());
        }
        cell
    }

    /// Commits the save the tracker holds as committing, and records the outcome. When the
    /// commit fails, as it does for a deferred foreign key that is not satisfied, what the
    /// save wrote is rolled back. Cancelled before it ends, it runs again on the next use of
    /// the connection, with `again` set.
    async fn commit_save(&self, connection: &mut C, again: bool) -> Result<(), QueryError> {
        if again && C::ENDS_WHEN_DROPPED {
            self.tracker().end_commit(true);
            return Ok(());
        }
        let scope = C::scope(Group::Save, self.is_transaction_open());
        match connection.run(scope.commit.into()).await {
            // The commit that was cancelled ended after all, and left no savepoint to commit.
            Err(error) if !(again && C::is_released(&error)) => {
                self.tracker().end_commit(false);
                let cleanup = Cleanup::new(self, scope.rollback);
                let failed = end_scope(connection, scope, Err(error)).await;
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
    pub async fn begin_transaction_async(&self) -> Result<SharedTransaction<C>, QueryError> {
        self.begin(C::BEGIN).await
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
    pub async fn begin_deferred_transaction_async(&self) -> Result<SharedTransaction<C>, QueryError> {
        self.begin(C::BEGIN_DEFERRED).await
    }

    /// Sees to it that nothing is written outside of a transaction which an error has ended.
    fn guard<T>(&self, result: Result<T, QueryError>) -> Result<T, QueryError> {
        if let Err(error) = &result
            && self.is_transaction_open()
            && let Some(begin) = C::restart(error)
        {
            self.defer([begin.into()]);
        }
        result
    }

    async fn begin(&self, begin: &'static str) -> Result<SharedTransaction<C>, QueryError> {
        let mut connection = self.lock().await?;
        if connection.has_transaction(self.is_transaction_open()).await? {
            return Err(QueryError::database("cannot start a transaction within a transaction"));
        }
        // The transaction exists before `BEGIN` runs, so that cancelling here rolls back.
        let mut transaction = SharedTransaction::new(self.clone());
        self.set_transaction_open(true);
        if let Err(error) = connection.run(begin.into()).await {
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

    async fn write_save(&self, connection: &mut C, mut save: Save) -> Result<usize, QueryError> {
        // Cancelled while it writes, the save is rolled back and its changes stay queued.
        let scope = C::scope(Group::Save, self.is_transaction_open());
        let cleanup = Cleanup::new(self, scope.rollback);
        connection.run(scope.begin.into()).await?;
        let mut written = 0;
        let mut failure = None;
        let mut next = 0;
        while next < save.len() {
            let position = next;
            match self.write_inserts(connection, &mut save, position).await {
                Ok(0) => next += 1,
                Ok(count) => {
                    written += count;
                    next += count;
                    continue;
                }
                Err(error) => {
                    failure = Some((error, None));
                    break;
                }
            }
            let change = match save.change(position) {
                Ok(change) => change,
                Err(error) => {
                    failure = Some((error, None));
                    break;
                }
            };
            let (query, needs_row) = (change.to_sql(C::dialect()), change.needs_row());
            let returns = change.returns();
            let running = match self.interceptors().start(&query) {
                Ok(running) => running,
                Err(error) => {
                    failure = Some((error, None));
                    break;
                }
            };
            let query = Running::command(&running, &query).clone();
            let result = if returns && !C::dialect().supports_returning() {
                match Running::end(running, connection.execute_insert(query).await) {
                    Ok((0, _)) => Ok(0),
                    Ok((count, key)) => {
                        let mut row: Vec<Value> = change.known_number(key).into_iter().collect();
                        let made = match change.select_made(C::dialect(), key) {
                            Some(query) => match self.interceptors().start(&query) {
                                Ok(running) => {
                                    let query = Running::command(&running, &query).clone();
                                    Running::end(running, connection.fetch_rows(query).await).map(|mut rows| rows.pop().unwrap_or_default())
                                }
                                Err(error) => Err(error),
                            },
                            None => Ok(Vec::new()),
                        };
                        made.and_then(|made| {
                            row.extend(made);
                            save.record(position, row)?;
                            Ok(rows(count))
                        })
                    }
                    Err(error) => Err(error),
                }
            } else if returns {
                Running::end(running, connection.fetch_rows(query).await).and_then(|mut rows| {
                    let count = rows.len();
                    if count > 0 {
                        save.record(position, rows.swap_remove(0))?;
                    }
                    Ok(count)
                })
            } else {
                Running::end(running, connection.execute_query(query).await).map(rows)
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
            let failed = self.guard(end_scope(connection, scope, Err(error)).await);
            cleanup.disarm();
            self.tracker().fail_save(save, conflict);
            return failed;
        }
        cleanup.disarm();
        self.tracker().start_commit(save);
        self.commit_save(connection, false).await?;
        Ok(written)
    }

    /// Writes the rows that are added from `position` on with one statement, as Entity Framework sends them together, and
    /// returns how many, or 0 when the next change has to be written alone.
    async fn write_inserts(&self, connection: &mut C, save: &mut Save, position: usize) -> Result<usize, QueryError> {
        // Few sizes, so that the prepared statements are used again.
        const SIZES: [usize; 3] = [512, 64, 8];
        if C::MOST_PARAMETERS == 0 {
            return Ok(0);
        }
        let Some((columns, is_made)) = save.change(position).ok().filter(|change| change.is_insert()).map(|change| (change.width(), change.is_made())) else {
            return Ok(0);
        };
        let has_returning = C::dialect().supports_returning();
        if columns == 0 || is_made && !has_returning {
            return Ok(0);
        }
        let ready = save.insertable(position, SIZES[0].min(C::MOST_PARAMETERS / columns));
        let Some(count) = SIZES.into_iter().find(|size| *size <= ready) else {
            return Ok(0);
        };
        let returns = save.change(position)?.returns();
        let query = save.insert_all(position, count, C::dialect());
        let running = self.interceptors().start(&query)?;
        let query = Running::command(&running, &query).clone();
        if returns && has_returning {
            let mut rows = Running::end(running, connection.fetch_rows(query).await)?;
            if C::dialect().returns_before_rows() {
                // They come in any order, with their positions at the end.
                rows.sort_by_key(|row| if let Some(Value::Int(position)) = row.last() { *position } else { i64::MAX });
                rows.iter_mut().for_each(|row| drop(row.pop()));
            }
            if rows.len() != count {
                return Err(QueryError::database(format!("{count} rows were added and {} were returned", rows.len())));
            }
            for (index, row) in rows.into_iter().enumerate() {
                save.record(position + index, row)?;
            }
            return Ok(count);
        }
        let (_, first) = Running::end(running, connection.execute_insert(query).await)?;
        if returns {
            // The server gives the keys of one statement one after the other.
            let step = connection.key_step().await?;
            for index in 0..count {
                let row = save.change(position + index)?.known_number(first + index as i64 * step).into_iter().collect();
                save.record(position + index, row)?;
            }
        }
        Ok(count)
    }

    /// Writes the entities for the tables and views of the database, or for some `tables` of it, with a context named
    /// `context`, like `dotnet ef dbcontext scaffold`. The program that is returned has their keys, foreign keys,
    /// navigations, indexes, defaults, computed columns and checks. Read it, change it where you know better, such as an
    /// `i32` that is an enum, and keep it: from then on, migrations change the database.
    ///
    /// ```ignore
    /// std::fs::write("src/model.rs", conn.scaffold_async("ShopDb", &[]).await?)?;
    /// ```
    pub async fn scaffold_async(&self, context: &str, tables: &[&str]) -> Result<String, QueryError> {
        self.scaffold_schemas_async(context, &[], tables).await
    }

    /// The same for all tables of some `schemas`, and for some `tables` of others, like `--schema` and `--table`. A table is
    /// given by its name, or as `sales.orders`. SQLite and MySQL have no schemas in a database.
    ///
    /// ```ignore
    /// std::fs::write("src/model.rs", conn.scaffold_schemas_async("ShopDb", &["sales"], &["hr.people"]).await?)?;
    /// ```
    pub async fn scaffold_schemas_async(&self, context: &str, schemas: &[&str], tables: &[&str]) -> Result<String, QueryError> {
        let found = self.lock().await?.read_tables().await?;
        reverse::program(&found, C::DATABASE, context, schemas, tables)
    }

    /// Runs SQL written by hand and returns the number of rows it changed, like
    /// `ExecuteSqlAsync`. See `DbContext::execute_sql`.
    ///
    /// ```ignore
    /// let closed = conn.execute_sql_async(sql!("UPDATE orders SET closed = 1 WHERE total < {}", 5)).await?;
    /// ```
    pub fn execute_sql_async(&self, sql: RawSql) -> impl Future<Output = Result<usize, QueryError>> + use<C> {
        run_non_query(self.clone(), sql.to_sql(C::dialect()))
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
        let queries = batch.batch_queries(C::dialect());
        let mut connection = self.lock().await?;
        let scope = C::scope(Group::Batch, self.is_transaction_open());
        let cleanup = Cleanup::new(self, scope.rollback);
        connection.run(scope.begin.into()).await?;
        let results = fetch_each(self.interceptors(), &mut *connection, queries).await;
        let results = self.guard(end_scope(&mut *connection, scope, results).await);
        cleanup.disarm();
        drop(connection);
        let results = results?;
        let output = batch.batch_decode(results)?;
        self.tracker().load(batch.batch_snapshots(&output));
        Ok(output)
    }
}

/// Runs `queries` one after the other and returns the rows of each.
async fn fetch_each<C: AsyncDriver>(interceptors: &Interceptors, connection: &mut C, queries: Vec<SqlQuery>) -> Result<Vec<Vec<Vec<Value>>>, QueryError> {
    let mut results = Vec::with_capacity(queries.len());
    for query in queries {
        let running = interceptors.start(&query)?;
        let query = Running::command(&running, &query).clone();
        results.push(Running::end(running, connection.fetch_rows(query).await)?);
    }
    Ok(results)
}

/// The applied migrations: none before the first one, which creates the history.
async fn history<C: AsyncDriver>(connection: &mut C) -> Result<History, QueryError> {
    if connection.fetch_rows(C::find_history()).await?.is_empty() {
        return Ok(History::default());
    }
    let lacks_checksums = connection.fetch_rows(C::DATABASE.find_checksums()).await?.is_empty();
    let rows = read_rows(connection.fetch_rows(C::DATABASE.read_history(!lacks_checksums)).await?)?;
    Ok(History { rows, lacks_checksums })
}

/// Records the checksums of applied `migrations` in the transaction that is open.
pub(super) async fn record_checksums<C: AsyncDriver>(connection: &mut C, migrations: &[&Migration]) -> Result<bool, QueryError> {
    // Another program may have added the column meanwhile.
    if connection.fetch_rows(C::DATABASE.find_checksums()).await?.is_empty() {
        connection.run(C::DATABASE.add_checksums().into()).await?;
    }
    for migration in migrations {
        connection.execute_query(C::DATABASE.record_checksum(migration)).await?;
    }
    Ok(true)
}

impl<C: AsyncDriver> AsyncDatabase for SharedConnection<C> {
    async fn delete_async(&self, schemas: &[String]) -> Result<bool, QueryError> {
        let mut connection = self.lock().await?;
        C::change_schema(self, &mut connection, &SchemaChange::DropAll(schemas)).await
    }
}

impl<DB: sqlx::Database> AsyncDatabase for Pool<DB>
where
    DB::Connection: AsyncDriver + Connection<Database = DB> + Lent<Lease = PoolConnection<DB>>,
{
    async fn delete_async(&self, schemas: &[String]) -> Result<bool, QueryError> {
        // The transaction needs one connection, which is closed when this is cancelled.
        SharedConnection::acquire(self).await?.delete_async(schemas).await
    }
}

impl<C: AsyncDriver> SharedConnection<C> {
    /// The ids of the migrations `migrate_async` applied, in the order it applied them, like
    /// `GetAppliedMigrationsAsync()`.
    ///
    /// ```ignore
    /// let applied = conn.applied_migrations_async().await?;
    /// ```
    pub async fn applied_migrations_async(&self) -> Result<Vec<String>, QueryError> {
        let mut connection = self.lock().await?;
        Ok(history(&mut *connection).await?.ids())
    }

    /// Records that the database is right although the SQL of applied migrations was changed since, and returns their ids.
    /// Without it, [`migrate_async`](Self::migrate_async) refuses them with [`QueryError::MigrationsChanged`]. It runs none
    /// of them.
    ///
    /// ```ignore
    /// let accepted = conn.accept_changed_migrations_async(MIGRATIONS).await?;
    /// ```
    pub async fn accept_changed_migrations_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
        let mut connection = self.lock().await?;
        let (changed, _) = history(&mut *connection).await?.changed(migrations);
        if !changed.is_empty() {
            C::change_schema(self, &mut connection, &SchemaChange::Checksums(&changed)).await?;
        }
        Ok(changed.iter().map(|migration| migration.id()).collect())
    }

    /// Runs what leads to `target`, or to the last one of `migrations`.
    async fn migrate_along(&self, migrations: &[Migration], target: Option<&str>) -> Result<Vec<&'static str>, QueryError> {
        let mut connection = self.lock().await?;
        let history = history(&mut *connection).await?;
        let (steps, unknown) = history.steps(migrations, target)?;
        if history.lacks_checksums || !unknown.is_empty() {
            C::change_schema(self, &mut connection, &SchemaChange::Checksums(&unknown)).await?;
        }
        let mut ran = Vec::new();
        for step in steps {
            if C::change_schema(self, &mut connection, &SchemaChange::Migrate(step)).await.map_err(|source| step.migration.failed(source))? {
                ran.push(step.migration.id());
            }
        }
        Ok(ran)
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
        self.migrate_along(migrations, None).await
    }

    /// Takes the database to the migration named `target`, like `Migrator.MigrateAsync("AddStars")`, and returns the ids of
    /// those that it ran, in this order: the applied ones after it are taken back, the last one first, and then those up to
    /// it are applied. `"0"` takes all of them back. Each needs its script [`down`](Migration::down), or nothing happens.
    /// What a migration has deleted does not come back.
    ///
    /// ```ignore
    /// conn.migrate_to_async(MIGRATIONS, "20240301_create_users").await?;
    /// ```
    pub async fn migrate_to_async(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError> {
        self.migrate_along(migrations, Some(target)).await
    }
}

impl<C: AsyncDriver> AsyncContext for SharedConnection<C> {
    type Transaction = SharedTransaction<C>;

    async fn save_async(&self) -> Result<usize, QueryError> {
        self.save_changes_async().await
    }

    async fn begin_async(&self) -> Result<SharedTransaction<C>, QueryError> {
        self.begin_transaction_async().await
    }

    async fn reload_async<E: EntityValues + FromRow>(&self, entity: &mut E) -> Result<bool, QueryError> {
        // The connection stays locked, so that no save writes the row before it is tracked.
        let mut connection = self.lock().await?;
        let values = self.tracker().values_of(entity).values;
        let loaded = row_of(&values).execute_on_async(On(&mut *connection)).await?;
        Ok(self.tracker().reload(entity, loaded))
    }

    async fn migrate_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
        SharedConnection::migrate_async(self, migrations).await
    }

    async fn migrate_to_async(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError> {
        SharedConnection::migrate_to_async(self, migrations, target).await
    }

    async fn accept_async(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError> {
        self.accept_changed_migrations_async(migrations).await
    }

    async fn applied_async(&self) -> Result<Vec<String>, QueryError> {
        self.applied_migrations_async().await
    }
}

/// The stream holds the connection until it ends or is dropped: other queries on it wait.
impl<C: AsyncDriver> AsyncStreamExecutor for &SharedConnection<C> {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        async_stream::try_stream! {
            let running = self.interceptors().start(&query)?;
            let query = Running::command(&running, &query).clone();
            let mut connection = self.lock().await?;
            let mut failure = None;
            for await values in connection.stream_rows(query) {
                match values {
                    Ok(values) => yield values,
                    Err(error) => failure = Some(error),
                }
            }
            Running::end(running, failure.map_or(Ok(()), Err))?;
        }
    }
}

impl<C: AsyncDriver> AsyncExecutor for &SharedConnection<C> {
    type Dialect = C::Dialect;

    fn dialect(&self) -> &C::Dialect {
        C::dialect()
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        let running = self.interceptors().start(&query)?;
        let query = Running::command(&running, &query).clone();
        let rows = self.lock().await?.fetch_rows(query).await;
        Running::end(running, self.guard(rows))
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        let running = self.interceptors().start(&query)?;
        let query = Running::command(&running, &query).clone();
        let changed = self.lock().await?.execute_query(query).await;
        Running::end(running, self.guard(changed))
    }

    async fn create_tables(self, tables: Vec<TableSchema>) -> Result<bool, QueryError> {
        check_schemas(&tables, C::DATABASE)?;
        let mut connection = self.lock().await?;
        for table in &tables {
            // With every table there, it writes nothing, so that it does not wait for a writer.
            if connection.fetch_rows(C::find_table(table.name())).await?.is_empty() {
                return C::change_schema(self, &mut connection, &SchemaChange::Create(&tables)).await;
            }
        }
        Ok(false)
    }
}

impl<C: AsyncDriver> SharedTransaction<C> {
    /// Commits the transaction, like `CommitAsync`. When the commit fails or is
    /// cancelled, the transaction is rolled back.
    ///
    /// ```ignore
    /// transaction.commit_async().await?;
    /// ```
    pub async fn commit_async(mut self) -> Result<(), QueryError> {
        self.end(C::COMMIT, TransactionEnd::Committed).await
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
        let created = connection.run(SavepointStatement::Create.sql(number).into()).await;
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
    async fn end_savepoint(&self, connection: &mut C, number: u64, statement: SavepointStatement) -> Result<(), QueryError> {
        let sql = statement.sql(number);
        let mut undo = Undo { connection: self.connection(), number, statement: Some(statement) };
        let ended = connection.run(sql.into()).await;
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
        let ended = connection.run(statement.into()).await;
        self.set_committing(false);
        drop(connection);
        ended?;
        shared.set_transaction_open(false);
        self.finish(end);
        Ok(())
    }
}
