//! What a program sees of the statements and saves of a connection, like the interceptors and `LogTo` of
//! Entity Framework.

// Only the database drivers run statements.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use super::{Change, QueryError, SqlQuery};

/// Sees the statements and saves of a [`SharedConnection`](super::SharedConnection), like an `IInterceptor` of
/// Entity Framework: `DbCommandInterceptor` and `SaveChangesInterceptor` in one. Every method does nothing
/// unless you write it. Add it with [`add_interceptor`](super::SharedConnection::add_interceptor).
///
/// The connection may be locked meanwhile, so a method must not use it.
///
/// ```ignore
/// /// Keeps the time of the last change, and rows that were deleted.
/// struct Audit;
///
/// impl Interceptor for Audit {
///     fn saving_changes(&self, changes: &mut [Change]) -> Result<(), QueryError> {
///         for change in changes.iter_mut().filter(|change| change.table() == "posts") {
///             match change.state() {
///                 EntityState::Deleted => change.update_instead("is_deleted", true),
///                 _ => drop(change.set("changed_at", now())),
///             }
///         }
///         Ok(())
///     }
/// }
///
/// db.source().add_interceptor(Audit);
/// ```
pub trait Interceptor: Send + Sync {
    /// A statement is about to run, and may be changed. An error keeps it from running.
    fn executing(&self, command: &mut SqlQuery) -> Result<(), QueryError> {
        let _ = command;
        Ok(())
    }

    /// A statement has run for `elapsed`, or failed with `error`. An async one that was cancelled counts too.
    fn executed(&self, command: &SqlQuery, elapsed: Duration, error: Option<&QueryError>) {
        let _ = (command, elapsed, error);
    }

    /// `save_changes` is about to write `changes`, in this order. What is set in them is written, but does not
    /// come into your entities. An error keeps the save from writing anything, and the changes go on waiting.
    fn saving_changes(&self, changes: &mut [Change]) -> Result<(), QueryError> {
        let _ = changes;
        Ok(())
    }

    /// `save_changes` has changed this number of rows. In a transaction, they are not committed yet.
    fn saved_changes(&self, rows: usize) {
        let _ = rows;
    }

    /// `save_changes` has failed and written nothing.
    fn save_changes_failed(&self, error: &QueryError) {
        let _ = error;
    }
}

/// The interceptors of a connection, in the order in which they were added.
#[derive(Default)]
pub(crate) struct Interceptors(RwLock<Vec<Arc<dyn Interceptor>>>);

/// A statement that runs, for the interceptors.
pub(crate) struct Running {
    command: SqlQuery,
    start: Instant,
    /// Empty once they know how it ended.
    interceptors: Vec<Arc<dyn Interceptor>>,
}

/// A stream may be dropped before its last row, and any future before its end.
impl Drop for Running {
    fn drop(&mut self) {
        self.tell(None);
    }
}

impl Interceptors {
    pub(crate) fn add(&self, interceptor: Arc<dyn Interceptor>) {
        self.0.write().unwrap_or_else(PoisonError::into_inner).push(interceptor);
    }

    fn all(&self) -> Vec<Arc<dyn Interceptor>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Lets the interceptors see `command` before it runs. `None` when there are none.
    pub(crate) fn start(&self, command: &SqlQuery) -> Result<Option<Running>, QueryError> {
        let interceptors = self.all();
        if interceptors.is_empty() {
            return Ok(None);
        }
        let mut command = command.clone();
        interceptors.iter().try_for_each(|interceptor| interceptor.executing(&mut command))?;
        Ok(Some(Running { command, start: Instant::now(), interceptors }))
    }

    pub(crate) fn saving(&self, changes: &mut [Change]) -> Result<(), QueryError> {
        self.all().iter().try_for_each(|interceptor| interceptor.saving_changes(changes))
    }

    pub(crate) fn saved(&self, result: &Result<usize, QueryError>) {
        for interceptor in self.all() {
            match result {
                Ok(rows) => interceptor.saved_changes(*rows),
                Err(error) => interceptor.save_changes_failed(error),
            }
        }
    }
}

impl Running {
    /// The statement as the interceptors have left it, or `command` without any.
    pub(crate) fn command<'a>(running: &'a Option<Running>, command: &'a SqlQuery) -> &'a SqlQuery {
        running.as_ref().map_or(command, |running| &running.command)
    }

    /// Lets the interceptors see how the statement ended.
    pub(crate) fn end<T>(running: Option<Running>, result: Result<T, QueryError>) -> Result<T, QueryError> {
        if let Some(mut running) = running {
            running.tell(result.as_ref().err());
        }
        result
    }

    fn tell(&mut self, error: Option<&QueryError>) {
        let elapsed = self.start.elapsed();
        for interceptor in std::mem::take(&mut self.interceptors) {
            interceptor.executed(&self.command, elapsed, error);
        }
    }
}

/// Writes a line for each statement, like `LogTo`.
pub(crate) struct Log<F> {
    pub(crate) write: F,
    /// Whether it has the values of the parameters, like `EnableSensitiveDataLogging`.
    pub(crate) with_values: bool,
}

impl<F: Fn(&str) + Send + Sync> Interceptor for Log<F> {
    fn executed(&self, command: &SqlQuery, elapsed: Duration, error: Option<&QueryError>) {
        let parameters = if self.with_values {
            command.params.iter().map(|value| format!("{value:?}")).collect::<Vec<_>>().join(", ")
        } else {
            vec!["?"; command.params.len()].join(", ")
        };
        let (what, why) = match error {
            Some(error) => ("Failed", format!(": {error}")),
            None => ("Executed", String::new()),
        };
        (self.write)(&format!("{what} ({} ms) [{parameters}] {}{why}", elapsed.as_millis(), command.sql));
    }
}
