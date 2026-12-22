//! One connection shared by every table of a database context, with its pending changes.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
#[cfg(feature = "db-sqlite-async")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{Change, DataSource};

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
}

pub(crate) use sealed::Sealed;

/// One database connection shared by every table of a context, like the connection of an
/// Entity Framework `DbContext`. Clones share the connection, its transaction and its
/// pending changes.
///
/// Queries on it run one at a time. A transaction started with `begin` covers every query
/// and `save_changes` on the connection until it ends, from any clone, as a transaction of a
/// `DbContext` does.
///
/// `add`, `update` and `remove` on a table queue a [`Change`]; `save_changes` or
/// `save_changes_async` writes the queued changes in one savepoint, so that they are all
/// written or none is.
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
    changes: Mutex<Vec<Change>>,
    #[cfg(feature = "db-sqlite-async")]
    /// Set when an async transaction was dropped: the next use of the connection rolls it
    /// back, since `Drop` cannot wait for the database.
    rollback_pending: AtomicBool,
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
                changes: Mutex::new(Vec::new()),
                #[cfg(feature = "db-sqlite-async")]
                rollback_pending: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn cell(&self) -> &C::Cell {
        &self.inner.connection
    }

    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn set_rollback_pending(&self) {
        self.inner.rollback_pending.store(true, Ordering::SeqCst);
    }

    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn take_rollback_pending(&self) -> bool {
        self.inner.rollback_pending.swap(false, Ordering::SeqCst)
    }

    fn changes(&self) -> MutexGuard<'_, Vec<Change>> {
        self.inner.changes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Queues `change` for the next `save_changes`. Tables call it from `add`, `update` and
    /// `remove`.
    ///
    /// ```ignore
    /// conn.queue(Change::insert(&user));
    /// assert!(conn.has_changes());
    /// ```
    pub fn queue(&self, change: Change) {
        self.changes().push(change);
    }

    /// The changes waiting for `save_changes`, in the order they were queued.
    ///
    /// ```ignore
    /// for change in conn.pending_changes() {
    ///     println!("{}", change.to_sql(&Sqlite).sql);
    /// }
    /// ```
    pub fn pending_changes(&self) -> Vec<Change> {
        self.changes().clone()
    }

    /// Whether changes are waiting for `save_changes`, like `ChangeTracker.HasChanges()`.
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// assert!(conn.has_changes());
    /// ```
    pub fn has_changes(&self) -> bool {
        !self.changes().is_empty()
    }

    /// Drops the changes waiting for `save_changes`, like `ChangeTracker.Clear()`.
    ///
    /// ```ignore
    /// conn.discard_changes();
    /// assert!(!conn.has_changes());
    /// ```
    pub fn discard_changes(&self) {
        self.changes().clear();
    }

    /// Removes the first `count` changes, which `save_changes` wrote. Changes queued while
    /// it ran stay queued.
    pub(crate) fn mark_saved(&self, count: usize) {
        let mut changes = self.changes();
        let count = count.min(changes.len());
        changes.drain(..count);
    }
}

impl<C: SharedDriver> Clone for SharedConnection<C> {
    fn clone(&self) -> Self {
        SharedConnection { inner: Arc::clone(&self.inner) }
    }
}

impl<C: SharedDriver> fmt::Debug for SharedConnection<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedConnection").field("pending_changes", &self.changes().len()).finish_non_exhaustive()
    }
}

impl<C: SharedDriver> DataSource for SharedConnection<C> {
    type Target = Self;

    fn target(&self) -> &Self {
        self
    }
}

impl<C: SharedDriver> super::ChangeQueue for SharedConnection<C> {
    fn queue(&self, change: Change) {
        SharedConnection::queue(self, change);
    }
}

/// A transaction on a [`SharedConnection`], from `begin`. It covers every query and
/// `save_changes` on the connection until `commit` or `rollback`. Dropping it without either
/// rolls it back.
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

    /// Marks the transaction as ended by `commit` or `rollback`.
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
