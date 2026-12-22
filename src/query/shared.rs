//! One connection shared by every table of a database context, with its pending changes.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
#[cfg(feature = "db-sqlite-async")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use std::collections::HashMap;

use super::value::ValueKey;
use super::{Change, DataSource, Snapshot, Value};

mod sealed {
    pub trait Sealed {}
}

/// A driver connection that [`SharedConnection`] can share: `rusqlite::Connection` with the
/// `db-sqlite` feature, `sqlx::SqliteConnection` with `db-sqlite-async`.
pub trait SharedDriver: sealed::Sealed + Sized {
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
    pending: Mutex<Pending>,
    /// The original values of the entities the connection loaded or saved, by table and key,
    /// like the change tracker of a `DbContext`.
    tracked: Mutex<HashMap<(&'static str, ValueKey), Vec<Value>>>,
    /// Statements to run before the next use of the connection: the rollbacks of the
    /// transactions and savepoints of async operations that were cancelled, since `Drop`
    /// cannot wait for the database.
    #[cfg(feature = "db-sqlite-async")]
    deferred: Mutex<Vec<&'static str>>,
    /// Whether a transaction from `begin_transaction_async` may be open.
    #[cfg(feature = "db-sqlite-async")]
    transaction_open: AtomicBool,
}

/// The changes waiting for `save_changes`. `generation` changes when they are discarded, so
/// that a save that ran meanwhile does not remove changes queued after the discard.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    generation: u64,
}

/// The changes a save is about to write, and the queue they came from.
pub(crate) struct Queued {
    pub(crate) changes: Vec<Change>,
    generation: u64,
}

impl<C: SharedDriver> Drop for Inner<C> {
    fn drop(&mut self) {
        #[cfg(feature = "db-sqlite-async")]
        let dirty = self.transaction_open.load(Ordering::SeqCst) || !self.deferred.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner()).is_empty();
        #[cfg(not(feature = "db-sqlite-async"))]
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
                pending: Mutex::new(Pending::default()),
                tracked: Mutex::new(HashMap::new()),
                #[cfg(feature = "db-sqlite-async")]
                deferred: Mutex::new(Vec::new()),
                #[cfg(feature = "db-sqlite-async")]
                transaction_open: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn cell(&self) -> &C::Cell {
        &self.inner.connection
    }

    /// Runs `statements` before the next use of the connection.
    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn defer(&self, statements: &[&'static str]) {
        lock(&self.inner.deferred).extend_from_slice(statements);
    }

    /// The statements waiting to run before the next use of the connection.
    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn deferred(&self) -> Vec<&'static str> {
        lock(&self.inner.deferred).clone()
    }

    /// Removes the first `count` deferred statements, which have run.
    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn ran_deferred(&self, count: usize) {
        let mut deferred = lock(&self.inner.deferred);
        let count = count.min(deferred.len());
        deferred.drain(..count);
    }

    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn set_transaction_open(&self, open: bool) {
        self.inner.transaction_open.store(open, Ordering::SeqCst);
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        lock(&self.inner.pending)
    }

    /// Queues `change` for the next `save_changes`. Tables call it from `add`, `update` and
    /// `remove`.
    ///
    /// ```ignore
    /// conn.queue(Change::insert(&user));
    /// assert!(conn.has_changes());
    /// ```
    pub fn queue(&self, change: Change) {
        self.pending().changes.push(change);
    }

    /// The changes waiting for `save_changes`, in the order they were queued.
    ///
    /// ```ignore
    /// for change in conn.pending_changes() {
    ///     println!("{}", change.to_sql(&Sqlite).sql);
    /// }
    /// ```
    pub fn pending_changes(&self) -> Vec<Change> {
        self.pending().changes.clone()
    }

    /// Whether changes are waiting for `save_changes`, like `ChangeTracker.HasChanges()`.
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// assert!(conn.has_changes());
    /// ```
    pub fn has_changes(&self) -> bool {
        !self.pending().changes.is_empty()
    }

    /// Drops the changes waiting for `save_changes`, like `ChangeTracker.Clear()`.
    ///
    /// ```ignore
    /// conn.discard_changes();
    /// assert!(!conn.has_changes());
    /// ```
    pub fn discard_changes(&self) {
        let mut pending = self.pending();
        pending.changes.clear();
        pending.generation += 1;
        drop(pending);
        lock(&self.inner.tracked).clear();
    }

    /// The number of entities the connection tracks: those it loaded without `as_no_tracking`
    /// and those it saved, like the entries of `ChangeTracker`.
    ///
    /// ```ignore
    /// let user = db.user.find(1).execute()?;
    /// assert_eq!(conn.tracked_count(), 1);
    /// ```
    pub fn tracked_count(&self) -> usize {
        lock(&self.inner.tracked).len()
    }

    /// Records the values of loaded entities as their original values. An entity tracked
    /// already keeps the values it was first loaded or last saved with, as Entity Framework
    /// keeps a tracked entity when a query returns it again, so that its concurrency tokens
    /// are still checked against them.
    pub(crate) fn track_snapshots(&self, snapshots: Vec<Snapshot>) {
        let mut tracked = lock(&self.inner.tracked);
        for snapshot in snapshots {
            tracked.entry((snapshot.table, ValueKey(snapshot.key))).or_insert(snapshot.values);
        }
    }

    /// The original values of the entity of `table` with `key`, when the connection tracks it.
    pub(crate) fn original_values(&self, table: &'static str, key: &[Value]) -> Option<Vec<Value>> {
        lock(&self.inner.tracked).get(&(table, ValueKey(key.to_vec()))).cloned()
    }

    /// Brings the tracked values up to date with changes that were saved: an insert or update
    /// tracks what it wrote, with the key or row version the database gave it, and a delete
    /// stops tracking the row.
    pub(crate) fn track_saved(&self, changes: &[Change]) {
        let mut tracked = lock(&self.inner.tracked);
        for change in changes {
            match change.after_save() {
                Some(super::change::AfterSave::Track(snapshot)) => {
                    tracked.insert((snapshot.table, ValueKey(snapshot.key)), snapshot.values);
                }
                Some(super::change::AfterSave::Forget { table, key }) => {
                    tracked.remove(&(table, ValueKey(key)));
                }
                None => {}
            }
        }
    }

    /// The changes to write. A save takes it while it holds the connection, so that two
    /// saves never write the same change.
    pub(crate) fn snapshot(&self) -> Queued {
        let pending = self.pending();
        Queued {
            changes: pending.changes.clone(),
            generation: pending.generation,
        }
    }

    /// Removes the changes of `snapshot` from the queue, once they are written. Changes
    /// queued meanwhile stay queued.
    pub(crate) fn take_saved(&self, snapshot: &Queued) {
        let mut pending = self.pending();
        if pending.generation == snapshot.generation {
            let count = snapshot.changes.len().min(pending.changes.len());
            pending.changes.drain(..count);
        }
    }

    /// Puts the changes of `snapshot` back in front of the queue, when writing them failed
    /// after [`take_saved`](Self::take_saved).
    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn restore(&self, snapshot: &Queued) {
        let mut pending = self.pending();
        if pending.generation == snapshot.generation {
            pending.changes.splice(0..0, snapshot.changes.iter().cloned());
        }
    }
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
        f.debug_struct("SharedConnection").field("pending_changes", &self.pending().changes.len()).finish_non_exhaustive()
    }
}

impl<C: SharedDriver> DataSource for SharedConnection<C> {
    type Target = Self;

    fn target(&self) -> &Self {
        self
    }

    fn track(&self, snapshots: Vec<Snapshot>) {
        self.track_snapshots(snapshots);
    }
}

impl<C: SharedDriver> super::ChangeQueue for SharedConnection<C> {
    fn queue(&self, change: Change) {
        SharedConnection::queue(self, change);
    }

    fn original(&self, table: &'static str, key: &[Value]) -> Option<Vec<Value>> {
        self.original_values(table, key)
    }
}

/// A transaction on a [`SharedConnection`], from `begin_transaction`. It covers every query
/// and `save_changes` on the connection until `commit` or `rollback`. Dropping it without
/// either rolls it back, and so does a `commit` that fails, as disposing an uncommitted
/// `IDbContextTransaction` does.
#[must_use = "a transaction is rolled back when it is dropped without `commit`"]
pub struct SharedTransaction<C: SharedDriver> {
    connection: SharedConnection<C>,
    finished: bool,
}

impl<C: SharedDriver> SharedTransaction<C> {
    pub(crate) fn new(connection: SharedConnection<C>) -> Self {
        SharedTransaction { connection, finished: false }
    }

    /// The connection the transaction runs on.
    pub(crate) fn connection(&self) -> &SharedConnection<C> {
        &self.connection
    }

    /// Marks the transaction as ended, so that dropping it rolls nothing back.
    pub(crate) fn finish(&mut self) {
        self.finished = true;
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
            C::abandon_transaction(&self.connection);
        }
    }
}
