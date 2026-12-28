//! What fails for a moment only, and is tried again.

use std::error::Error;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::QueryError;

/// Tries an operation again that has failed because another connection was writing, like the execution strategy
/// of `EnableRetryOnFailure` in Entity Framework. That has none for SQLite, where a statement already waits for the
/// other one as long as the command timeout says: this is for what fails all the same, such as a transaction from
/// `begin_deferred_transaction` whose first write comes too late.
///
/// ```ignore
/// let strategy = ExecutionStrategy::retry_on_failure();
/// strategy.execute_async(async || {
///     let transaction = db.begin_transaction_async().await?;
///     let count = db.order.count_async().await?;
///     db.summary.execute_update_async(...).await?;
///     transaction.commit_async().await
/// }).await?;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionStrategy {
    max_retry_count: u32,
    max_retry_delay: Duration,
}

impl ExecutionStrategy {
    /// Tries again up to 6 times, after at most 30 seconds each, the defaults of Entity Framework: the first time at
    /// once, and then after 1, 3, 7 seconds and so on.
    ///
    /// ```ignore
    /// let strategy = ExecutionStrategy::retry_on_failure().max_retry_count(3);
    /// ```
    pub const fn retry_on_failure() -> Self {
        ExecutionStrategy { max_retry_count: 6, max_retry_delay: Duration::from_secs(30) }
    }

    /// How often it tries again.
    ///
    /// ```ignore
    /// let strategy = strategy.max_retry_count(3);
    /// ```
    pub const fn max_retry_count(self, count: u32) -> Self {
        ExecutionStrategy { max_retry_count: count, ..self }
    }

    /// How long it waits at most before it tries again.
    ///
    /// ```ignore
    /// let strategy = strategy.max_retry_delay(Duration::from_millis(100));
    /// ```
    pub const fn max_retry_delay(self, delay: Duration) -> Self {
        ExecutionStrategy { max_retry_delay: delay, ..self }
    }

    /// How long to wait after `error`, the one after `retries` others. `None` when it is the last one.
    fn delay(&self, retries: u32, error: &QueryError) -> Option<Duration> {
        if retries >= self.max_retry_count || !error.is_transient() {
            return None;
        }
        // Several that failed together do not come back together.
        let chance = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.subsec_nanos() % 1_000);
        let seconds = f64::from(2u32.saturating_pow(retries.min(30)) - 1) * (1.0 + f64::from(chance) / 10_000.0);
        Some(Duration::from_secs_f64(seconds).min(self.max_retry_delay))
    }

    /// Runs `operation`, and again when it fails with an error that [`is_transient`](QueryError::is_transient).
    /// It returns the last error when no try succeeds. What the operation does has to be a transaction, or one
    /// `save_changes`, whose changes go on waiting after it has failed.
    ///
    /// ```ignore
    /// let rows = ExecutionStrategy::retry_on_failure().execute(|| db.save_changes())?;
    /// ```
    pub fn execute<T>(self, mut operation: impl FnMut() -> Result<T, QueryError>) -> Result<T, QueryError> {
        let mut retries = 0;
        loop {
            match operation() {
                Err(error) => match self.delay(retries, &error) {
                    Some(delay) => std::thread::sleep(delay),
                    None => return Err(error),
                },
                done => return done,
            }
            retries += 1;
        }
    }

    /// The same for an async operation.
    ///
    /// ```ignore
    /// let rows = ExecutionStrategy::retry_on_failure().execute_async(async || db.save_changes_async().await).await?;
    /// ```
    #[cfg(feature = "_async")]
    pub async fn execute_async<T>(self, mut operation: impl AsyncFnMut() -> Result<T, QueryError>) -> Result<T, QueryError> {
        let mut retries = 0;
        loop {
            match operation().await {
                Err(error) => match self.delay(retries, &error) {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => return Err(error),
                },
                done => return done,
            }
            retries += 1;
        }
    }
}

impl QueryError {
    /// Whether the same may succeed a moment later: the database or a table was locked by another connection.
    ///
    /// ```ignore
    /// if error.is_transient() { /* try again */ }
    /// ```
    pub fn is_transient(&self) -> bool {
        const BUSY: i32 = 5;
        const LOCKED: i32 = 6;
        // The lower byte tells the kind of an extended code.
        let is_locked = |code: i32| matches!(code & 0xff, BUSY | LOCKED);
        match self {
            QueryError::Migration { source, .. } => source.is_transient(),
            QueryError::Database(error) => code_of(error.as_ref()).is_some_and(is_locked) || is_transient_on_server(error.as_ref()),
            _ => false,
        }
    }
}

/// The code of an error of SQLite.
/// Whether a database server may answer the next time: the connection broke, the server is not ready, or another
/// transaction was in the way. The codes are those of Npgsql.
fn is_transient_on_server(error: &(dyn Error + 'static)) -> bool {
    #[cfg(feature = "_async")]
    match error.downcast_ref::<sqlx::Error>() {
        Some(sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut) => return true,
        Some(sqlx::Error::Database(failure)) => {
            const CODES: [&str; 13] = ["40001", "40P01", "53000", "53100", "53200", "53300", "53400", "55006", "55P03", "57P03", "57P05", "58000", "58030"];
            #[cfg(feature = "db-mysql")]
            if let Some(failure) = failure.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
                // Too many connections, a lost one, a lock that was waited for too long, a deadlock and a server that stops.
                return matches!(failure.number(), 1040 | 1042 | 1043 | 1053 | 1129 | 1158..=1161 | 1203 | 1205 | 1213 | 1226 | 4031);
            }
            return failure.code().is_some_and(|code| code.len() == 5 && (code.starts_with("08") || CODES.contains(&&*code)));
        }
        _ => {}
    }
    #[cfg(feature = "db-sqlserver")]
    match error.downcast_ref::<tiberius::error::Error>() {
        Some(tiberius::error::Error::Io { .. }) => return true,
        // Those of `SqlServerRetryingExecutionStrategy`: a deadlock, a lock that was waited for too long, a lost connection
        // and a server without resources.
        Some(tiberius::error::Error::Server(failure)) => {
            const CODES: [u32; 52] = [
                20, 64, 121, 233, 617, 669, 921, 997, 1203, 1204, 1205, 1221, 1222, 1807, 3935, 3960, 3966, 4060, 4221, 8628, 8645, 8651, 9515, 10053, 10054, 10060, 10922, 10928, 10929, 10936, 14355, 17197, 20041, 40143, 40197, 40501,
                40540, 40613, 41301, 41302, 41305, 41325, 41839, 42108, 42109, 45168, 45169, 45170, 49918, 49919, 49920, 49983,
            ];
            return CODES.contains(&failure.code());
        }
        _ => {}
    }
    let _ = error;
    false
}

fn code_of(error: &(dyn Error + 'static)) -> Option<i32> {
    #[cfg(feature = "db-sqlite")]
    if let Some(rusqlite::Error::SqliteFailure(failure, _)) = error.downcast_ref::<rusqlite::Error>() {
        return Some(failure.extended_code);
    }
    #[cfg(feature = "_async")]
    if let Some(sqlx::Error::Database(failure)) = error.downcast_ref::<sqlx::Error>() {
        // One of five characters is an `SQLSTATE` of another database.
        return failure.code().filter(|code| code.len() < 5)?.parse().ok();
    }
    let _ = error;
    None
}
