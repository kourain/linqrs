//! One connection shared by every table of a database context, with its pending changes.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "_async")), allow(dead_code, unused_imports))]

#[cfg(feature = "_async")]
use std::borrow::Cow;
use std::fmt;
#[cfg(feature = "_async")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use super::interceptor::{Interceptor, Interceptors, Log};
use super::many_to_many::Between;
use super::tracker::{RowId, Tracker, TransactionEnd};
use super::{Added, Change, DataSource, EntityValues, Lookup, QueryError, Queryable, RawSql, Scalar, Snapshot, SqlRow, SqlRows, Unordered, Updated, Value};

mod sealed {
    pub trait Sealed {}
}

/// A driver connection that [`SharedConnection`] can share: `rusqlite::Connection` with the
/// `db-sqlite` feature, `sqlx::SqliteConnection` with `db-sqlite-async`.
pub trait SharedDriver: sealed::Sealed + Sized {
    #[doc(hidden)]
    const DATABASE: super::Database = super::Database::Sqlite;

    /// The lock that guards the connection.
    #[doc(hidden)]
    type Cell: Send + Sync;

    /// Puts the connection behind its lock.
    #[doc(hidden)]
    fn into_cell(self) -> Self::Cell;

    /// Ends a transaction that was dropped without `commit` or `rollback`.
    #[doc(hidden)]
    fn abandon_transaction(shared: &SharedConnection<Self>);

    /// Gives the connection up when the last clone is dropped. `dirty` is set when a
    /// transaction or savepoint may still be open on it.
    #[doc(hidden)]
    fn release(cell: &mut Self::Cell, dirty: bool) {
        let _ = (cell, dirty);
    }
}

pub(crate) use sealed::Sealed;

/// How long a statement waits for another connection that writes, on a connection that `open` or `connect` makes:
/// the default of Microsoft.Data.Sqlite. The drivers wait 5 seconds.
#[cfg_attr(not(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]
pub(crate) const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// The statements around a group of statements that are all written or none is.
#[doc(hidden)]
pub struct Scope {
    pub(crate) begin: &'static str,
    pub(crate) commit: &'static str,
    /// What undoes the group, also after a commit that failed.
    pub(crate) rollback: &'static [&'static str],
}

impl Scope {
    /// A transaction that takes the write lock when it begins, as Microsoft.Data.Sqlite begins
    /// one: it waits for another writer before it reads anything, instead of failing at its
    /// first write because the other writer changed what it read.
    #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
    pub(crate) const TRANSACTION: Scope = Scope {
        begin: "BEGIN IMMEDIATE",
        commit: "COMMIT",
        rollback: &["ROLLBACK"],
    };

    pub(crate) const SAVE: Scope = Scope {
        begin: "SAVEPOINT linqrs_save_changes",
        commit: "RELEASE SAVEPOINT linqrs_save_changes",
        rollback: &["ROLLBACK TO linqrs_save_changes", "RELEASE SAVEPOINT linqrs_save_changes"],
    };

    pub(crate) const BATCH: Scope = Scope {
        begin: "SAVEPOINT linqrs_batch",
        commit: "RELEASE SAVEPOINT linqrs_batch",
        rollback: &["ROLLBACK TO linqrs_batch", "RELEASE SAVEPOINT linqrs_batch"],
    };

    /// A change of the schema inside a transaction of the caller.
    #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async", feature = "db-postgres", feature = "db-sqlserver"))]
    pub(crate) const SCHEMA: Scope = Scope {
        begin: "SAVEPOINT linqrs_schema",
        commit: "RELEASE SAVEPOINT linqrs_schema",
        rollback: &["ROLLBACK TO linqrs_schema", "RELEASE SAVEPOINT linqrs_schema"],
    };
}

/// One database connection shared by every table of a context, like the connection of an
/// Entity Framework `DbContext`. Clones share the connection, its transaction and its
/// pending changes.
///
/// Queries on it run one at a time. A transaction started with `begin_transaction` covers
/// every query and `save_changes` on the connection until it ends, from any clone, as a
/// transaction of a `DbContext` does.
///
/// `add`, `update` and `remove` on a table queue a [`Change`]; `save_changes` or
/// `save_changes_async` writes the queued changes in one savepoint, so that they are all
/// written or none is.
///
/// An async operation that is cancelled, by a timeout or a closed request, leaves nothing
/// open: the next use of the connection rolls back what it started, and a connection taken
/// from a pool is closed instead of going back to the pool while a transaction may be open.
///
/// ```ignore
/// let conn = SharedConnection::connect("sqlite:app.db").await?;
/// let db = AppDb { user: Table::from_source(conn.clone()), order: Table::from_source(conn.clone()) };
/// db.user.add(&User { id: 0, name: "Eve".into(), age: 25, email: None });
/// db.user.remove(&old_user);
/// let written = conn.save_changes_async().await?;
/// ```
pub struct SharedConnection<C: SharedDriver> {
    inner: Arc<Inner<C>>,
}

struct Inner<C: SharedDriver> {
    connection: C::Cell,
    /// The pending changes and the rows the connection loaded and wrote. It is locked for a
    /// moment only, and never while waiting for the connection.
    tracker: Mutex<Tracker>,
    interceptors: Interceptors,
    /// Statements to run before the next use of the connection: the rollbacks of the
    /// transactions and savepoints of async operations that were cancelled, since `Drop`
    /// cannot wait for the database.
    #[cfg(feature = "_async")]
    deferred: Mutex<Vec<Cow<'static, str>>>,
    /// Whether a transaction from `begin_transaction_async` may be open.
    #[cfg(feature = "_async")]
    transaction_open: AtomicBool,
}

impl<C: SharedDriver> Drop for Inner<C> {
    fn drop(&mut self) {
        #[cfg(feature = "_async")]
        let dirty = self.transaction_open.load(Ordering::SeqCst) || !lock(&self.deferred).is_empty() || lock(&self.tracker).is_committing();
        #[cfg(not(feature = "_async"))]
        let dirty = false;
        C::release(&mut self.connection, dirty);
    }
}

impl<C: SharedDriver> SharedConnection<C> {
    /// Shares `connection` between the tables of a context: a `rusqlite::Connection` or a
    /// `sqlx::SqliteConnection`.
    ///
    /// ```ignore
    /// let conn = SharedConnection::new(rusqlite::Connection::open("app.db")?);
    /// let conn = SharedConnection::new(SqliteConnection::connect("sqlite:app.db").await?);
    /// ```
    pub fn new(connection: C) -> Self {
        Self::from_cell(connection.into_cell())
    }

    pub(crate) fn from_cell(connection: C::Cell) -> Self {
        SharedConnection {
            inner: Arc::new(Inner {
                connection,
                tracker: Mutex::new(Tracker::default()),
                interceptors: Interceptors::default(),
                #[cfg(feature = "_async")]
                deferred: Mutex::new(Vec::new()),
                #[cfg(feature = "_async")]
                transaction_open: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn cell(&self) -> &C::Cell {
        &self.inner.connection
    }

    /// Runs `statements` before the next use of the connection.
    #[cfg(feature = "_async")]
    pub(crate) fn defer(&self, statements: impl IntoIterator<Item = Cow<'static, str>>) {
        lock(&self.inner.deferred).extend(statements);
    }

    /// The statements waiting to run before the next use of the connection.
    #[cfg(feature = "_async")]
    pub(crate) fn deferred(&self) -> Vec<Cow<'static, str>> {
        lock(&self.inner.deferred).clone()
    }

    /// Removes the first `count` deferred statements, which have run.
    #[cfg(feature = "_async")]
    pub(crate) fn ran_deferred(&self, count: usize) {
        let mut deferred = lock(&self.inner.deferred);
        let count = count.min(deferred.len());
        deferred.drain(..count);
    }

    /// Rolls the open transaction back on the next use of the connection, since `Drop` cannot wait for the
    /// database.
    #[cfg(feature = "_async")]
    pub(crate) fn roll_back_later(&self) {
        self.defer(["ROLLBACK".into()]);
        self.set_transaction_open(false);
    }

    #[cfg(feature = "_async")]
    pub(crate) fn set_transaction_open(&self, open: bool) {
        self.inner.transaction_open.store(open, Ordering::SeqCst);
    }

    /// Whether a transaction from `begin_transaction_async` is open.
    #[cfg(feature = "_async")]
    pub(crate) fn is_transaction_open(&self) -> bool {
        self.inner.transaction_open.load(Ordering::SeqCst)
    }

    pub(crate) fn tracker(&self) -> MutexGuard<'_, Tracker> {
        lock(&self.inner.tracker)
    }

    pub(crate) fn interceptors(&self) -> &Interceptors {
        &self.inner.interceptors
    }

    /// Lets `interceptor` see every query, statement and save on the connection from now on, like
    /// `AddInterceptors`, after those that were added before. It does not see what begins and ends
    /// transactions and savepoints, nor what creates tables and runs migrations.
    ///
    /// ```ignore
    /// db.source().add_interceptor(Audit);
    /// ```
    pub fn add_interceptor(&self, interceptor: impl Interceptor + 'static) {
        self.interceptors().add(Arc::new(interceptor));
    }

    /// Calls `write` with a line for each statement on the connection, like `LogTo`: how long it took, its SQL,
    /// and a `?` for each parameter, whose values may be secret.
    ///
    /// ```ignore
    /// db.source().log_to(|line| println!("{line}"));
    /// // Executed (0 ms) [?] SELECT "id", "name" FROM "users" WHERE "id" = ?
    /// ```
    pub fn log_to(&self, write: impl Fn(&str) + Send + Sync + 'static) {
        self.add_interceptor(Log { write, with_values: false });
    }

    /// The same with the values of the parameters, like `EnableSensitiveDataLogging`.
    ///
    /// ```ignore
    /// db.source().log_to_with_values(|line| eprintln!("{line}"));
    /// // Executed (0 ms) [Int(1)] SELECT "id", "name" FROM "users" WHERE "id" = ?
    /// ```
    pub fn log_to_with_values(&self, write: impl Fn(&str) + Send + Sync + 'static) {
        self.add_interceptor(Log { write, with_values: true });
    }

    /// A query of the rows that SQL written by hand returns, like `Database.SqlQuery<T>`. See
    /// `DbContext::sql_query`.
    ///
    /// ```ignore
    /// let largest: Option<f64> = conn.sql_query(sql!("SELECT max(total) FROM orders")).single().execute()?;
    /// ```
    pub fn sql_query<T: SqlRow>(&self, sql: RawSql) -> Queryable<SqlRows<T>, T, Unordered, Self> {
        sql.query().with_source(self.clone())
    }

    /// Queues a `change` of your own for the next `save_changes`. The tables queue those of `add`,
    /// `update` and `remove`.
    ///
    /// ```ignore
    /// conn.queue(Change::insert(&user));
    /// assert!(conn.has_changes());
    /// ```
    pub fn queue(&self, change: Change) {
        self.tracker().queue(change);
    }

    /// The changes waiting for `save_changes`, in the order they were queued. The save may write
    /// them in another one, where foreign keys and unique indexes need it.
    ///
    /// ```ignore
    /// for change in conn.pending_changes() {
    ///     println!("{}", change.to_sql(&Sqlite).sql);
    /// }
    /// ```
    pub fn pending_changes(&self) -> Vec<Change> {
        self.tracker().changes().to_vec()
    }

    /// Whether changes are waiting for `save_changes`, like `ChangeTracker.HasChanges()`.
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// assert!(conn.has_changes());
    /// ```
    pub fn has_changes(&self) -> bool {
        !self.tracker().changes().is_empty()
    }

    /// Drops the changes waiting for `save_changes` and forgets the tracked entities and the
    /// temporary keys, like `ChangeTracker.Clear()`.
    ///
    /// ```ignore
    /// conn.discard_changes();
    /// assert!(!conn.has_changes());
    /// ```
    pub fn discard_changes(&self) {
        self.tracker().clear();
    }

    /// The number of entities the connection tracks: those it loaded without `as_no_tracking`
    /// and those it saved, like the entries of `ChangeTracker`.
    ///
    /// ```ignore
    /// let user = db.user.find(1).execute()?;
    /// assert_eq!(conn.tracked_count(), 1);
    /// ```
    pub fn tracked_count(&self) -> usize {
        self.tracker().len()
    }
}

/// The query that loads an entity with `values` again, by its key.
pub(crate) fn row_of<E: EntityValues>(values: &[Value]) -> Scalar<Option<E>, ()> {
    E::query().with_key(E::KEY.iter().map(|&position| values[position].clone()).collect())
}

/// Locks `mutex`, also after a panic in another thread: the data it guards stays valid.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl<C: SharedDriver> Clone for SharedConnection<C> {
    fn clone(&self) -> Self {
        SharedConnection { inner: Arc::clone(&self.inner) }
    }
}

impl<C: SharedDriver> fmt::Debug for SharedConnection<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedConnection").field("pending_changes", &self.tracker().changes().len()).finish_non_exhaustive()
    }
}

impl<C: SharedDriver> DataSource for SharedConnection<C> {
    type Target = Self;

    const DATABASE: super::Database = C::DATABASE;

    fn target(&self) -> &Self {
        self
    }

    fn track(&self, snapshots: Vec<Snapshot>) {
        self.tracker().load(snapshots);
    }

    fn look_up<E: EntityValues>(&self, entity: &E, position: usize, is_whole: bool) -> Lookup {
        self.tracker().look_up(entity, position, is_whole)
    }

    fn leaving<T: EntityValues>(&self, rows: &[Vec<Value>], columns: &[usize]) -> Vec<bool> {
        let tracker = self.tracker();
        rows.iter().map(|values| tracker.is_leaving::<T>(values, columns)).collect()
    }

    fn leaving_between(&self, between: &Between, rows: &[Vec<Value>]) -> Vec<bool> {
        let tracker = self.tracker();
        let row = |values: &[Value]| RowId::new(between.table, between.columns, &[0, 1], values);
        rows.iter().map(|values| tracker.is_row_leaving(row(values), values, between.own_position())).collect()
    }

    fn track_loaded<E: EntityValues>(&self, entity: &E, lookup: Lookup) {
        self.tracker().load_more(entity, lookup);
    }
}

impl<C: SharedDriver> super::ChangeQueue for SharedConnection<C> {
    fn queue(&self, change: Change) {
        SharedConnection::queue(self, change);
    }

    fn queue_insert<E: EntityValues>(&self, entity: &E) -> Added<E> {
        self.tracker().add(entity)
    }

    fn queue_update<E: EntityValues>(&self, entity: &E) -> Updated<E> {
        self.tracker().update(entity)
    }

    fn queue_remove<E: EntityValues>(&self, entity: &E) {
        self.tracker().remove(entity);
    }

    fn forget<E: EntityValues>(&self, entity: &E) {
        self.tracker().detach(entity);
    }
}

/// A transaction on a [`SharedConnection`], from `begin_transaction`. It covers every query
/// and `save_changes` on the connection until `commit` or `rollback`. Dropping it without
/// either rolls it back, and so does a `commit` that fails, as disposing an uncommitted
/// `IDbContextTransaction` does. A savepoint in it takes back only a part.
#[must_use = "a transaction is rolled back when it is dropped without `commit`"]
pub struct SharedTransaction<C: SharedDriver> {
    connection: SharedConnection<C>,
    finished: bool,
    /// Whether a commit was started that has neither succeeded nor failed yet.
    committing: bool,
}

impl<C: SharedDriver> SharedTransaction<C> {
    /// The transaction that `BEGIN` starts on `connection`.
    pub(crate) fn new(connection: SharedConnection<C>) -> Self {
        connection.tracker().begin_transaction();
        SharedTransaction {
            connection,
            finished: false,
            committing: false,
        }
    }

    /// The connection the transaction runs on.
    pub(crate) fn connection(&self) -> &SharedConnection<C> {
        &self.connection
    }

    /// The number of the savepoint that `create_savepoint` has named `name`.
    pub(crate) fn savepoint(&self, name: &str) -> Result<u64, QueryError> {
        let number = self.connection.tracker().savepoint(name);
        number.ok_or_else(|| QueryError::database(format!("no such savepoint: {name}")))
    }

    /// Marks whether a commit is running. While it is, dropping the transaction leaves unknown
    /// what the database kept.
    #[cfg(feature = "_async")]
    pub(crate) fn set_committing(&mut self, committing: bool) {
        self.committing = committing;
    }

    /// Marks the transaction as ended by the database, so that dropping it rolls nothing back.
    pub(crate) fn finish(&mut self, end: TransactionEnd) {
        self.finished = true;
        self.connection.tracker().end_transaction(end);
    }
}

/// The statements for the savepoint with this number. Its name in the database is one of its own, so that a
/// statement which comes too late, after an operation was cancelled, is about no other one.
pub(crate) enum SavepointStatement {
    Create,
    RollBack,
    Release,
}

impl SavepointStatement {
    pub(crate) fn sql(&self, number: u64) -> String {
        let statement = match self {
            SavepointStatement::Create => "SAVEPOINT",
            SavepointStatement::RollBack => "ROLLBACK TO",
            SavepointStatement::Release => "RELEASE SAVEPOINT",
        };
        format!("{statement} linqrs_savepoint_{number}")
    }
}

impl<C: SharedDriver> fmt::Debug for SharedTransaction<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedTransaction").field("finished", &self.finished).finish_non_exhaustive()
    }
}

impl<C: SharedDriver> Drop for SharedTransaction<C> {
    fn drop(&mut self) {
        if !self.finished {
            let end = if self.committing { TransactionEnd::Unknown } else { TransactionEnd::RolledBack };
            C::abandon_transaction(&self.connection);
            self.finish(end);
        }
    }
}
