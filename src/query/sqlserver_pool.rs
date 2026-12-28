//! Connections to SQL Server that are used again, as the ones of .NET are, since `sqlx` has no pool for them.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[cfg(feature = "dbctx")]
use super::TableSchema;
use super::{AsyncExecutor, AsyncStreamExecutor, QueryError, SqlQuery, SqlServer, SqlServerConnection, Value};

/// The most connections of a pool, as in .NET.
const MOST: usize = 100;

/// How long a request waits for a connection that others use, as in .NET.
const PATIENCE: Duration = Duration::from_secs(15);

struct Inner {
    url: String,
    idle: Mutex<Vec<SqlServerConnection>>,
    free: Arc<Semaphore>,
}

/// Connections to one database that go back when they are no longer used, like those of an ADO.NET connection string. A clone
/// is the same pool. A context on it reads, and [`SharedConnection::acquire_sqlserver`](super::SharedConnection::acquire_sqlserver)
/// takes one connection for a request that saves.
///
/// ```ignore
/// let pool = SqlServerPool::new("Server=localhost;Database=shop;User Id=app;Password=secret");
/// let db = AppDb::new(SharedConnection::acquire_sqlserver(&pool).await?);
/// ```
#[derive(Clone)]
pub struct SqlServerPool {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SqlServerPool {
    /// Without the connection string, which has the password.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlServerPool").field("idle", &self.idle().len()).finish_non_exhaustive()
    }
}

impl SqlServerPool {
    /// A pool of up to 100 connections with this connection string, as
    /// [`connect_sqlserver`](super::SharedConnection::connect_sqlserver) reads it. The first one is made when it is needed.
    pub fn new(url: impl Into<String>) -> Self {
        Self::with_max_connections(url, MOST)
    }

    /// The same with another number of connections at most.
    pub fn with_max_connections(url: impl Into<String>, most: usize) -> Self {
        SqlServerPool {
            inner: Arc::new(Inner {
                url: url.into(),
                idle: Mutex::new(Vec::new()),
                free: Arc::new(Semaphore::new(most.max(1))),
            }),
        }
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<SqlServerConnection>> {
        self.inner.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A connection of the pool, or a new one. It waits up to 15 seconds for one of those that others use.
    pub async fn acquire(&self) -> Result<SqlServerLease, QueryError> {
        let permit = tokio::time::timeout(PATIENCE, Arc::clone(&self.inner.free).acquire_owned()).await;
        let permit = permit.map_err(|_| QueryError::database("every connection of the pool has been in use for 15 seconds"))?.map_err(QueryError::database)?;
        loop {
            let idle = self.idle().pop();
            let connection = match idle {
                // What the last user has set is gone then, and a connection that the server has closed is found.
                Some(mut connection) => match connection.reset().await {
                    Ok(()) => connection,
                    Err(_) => continue,
                },
                None => SqlServerConnection::connect(&self.inner.url).await?,
            };
            return Ok(SqlServerLease { connection: Some(connection), pool: self.clone(), _permit: permit });
        }
    }
}

/// A connection of a [`SqlServerPool`], which goes back when it is dropped.
#[derive(Debug)]
pub struct SqlServerLease {
    connection: Option<SqlServerConnection>,
    pool: SqlServerPool,
    _permit: OwnedSemaphorePermit,
}

impl SqlServerLease {
    /// Closes the connection when it is dropped, instead of giving it back.
    pub fn close_on_drop(&mut self) {
        if let Some(connection) = &mut self.connection {
            connection.is_spent = true;
        }
    }
}

const HERE: &str = "it is there until the lease is dropped";

impl Deref for SqlServerLease {
    type Target = SqlServerConnection;

    fn deref(&self) -> &SqlServerConnection {
        self.connection.as_ref().expect(HERE)
    }
}

impl DerefMut for SqlServerLease {
    fn deref_mut(&mut self) -> &mut SqlServerConnection {
        self.connection.as_mut().expect(HERE)
    }
}

impl Drop for SqlServerLease {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take().filter(|connection| !connection.is_spent) {
            self.pool.idle().push(connection);
        }
    }
}

impl AsyncExecutor for &SqlServerPool {
    type Dialect = SqlServer;

    fn dialect(&self) -> &SqlServer {
        &SqlServer
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.acquire().await?.fetch_all(query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        self.acquire().await?.execute(query).await
    }

    #[cfg(feature = "dbctx")]
    async fn create_tables(self, tables: Vec<TableSchema>) -> Result<bool, QueryError> {
        // The lock needs one connection, which is closed when this is cancelled.
        let connection = super::SharedConnection::acquire_sqlserver(self).await?;
        (&connection).create_tables(tables).await
    }
}

impl AsyncStreamExecutor for &SqlServerPool {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        async_stream::try_stream! {
            let mut connection = self.acquire().await?;
            for await values in connection.stream(query) {
                yield values?;
            }
        }
    }
}

#[cfg(feature = "dbctx")]
mod shared {
    use tokio::sync::Mutex;

    use super::SqlServerPool;
    use crate::query::async_connection::DriverCell;
    use crate::query::{AsyncDatabase, DataSource, QueryError, SharedConnection, SqlServerConnection};

    impl DataSource for SqlServerPool {
        type Target = Self;

        fn target(&self) -> &Self {
            self
        }

        const DATABASE: crate::query::Database = crate::query::Database::SqlServer;
    }

    impl AsyncDatabase for SqlServerPool {
        async fn delete_async(&self, schemas: &[String]) -> Result<bool, QueryError> {
            SharedConnection::acquire_sqlserver(self).await?.delete_async(schemas).await
        }
    }

    impl SharedConnection<SqlServerConnection> {
        /// Takes a connection from `pool` and shares it, like a `DbContext` scoped to one request. It goes back to the pool
        /// when the last clone is dropped, or is closed when a transaction may still be open on it.
        ///
        /// ```ignore
        /// let db = AppDb::new(SharedConnection::acquire_sqlserver(&pool).await?);
        /// ```
        pub async fn acquire_sqlserver(pool: &SqlServerPool) -> Result<Self, QueryError> {
            Ok(Self::from_cell(Mutex::new(DriverCell::Pooled(pool.acquire().await?))))
        }
    }
}
