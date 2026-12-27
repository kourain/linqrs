//! MySQL through `sqlx`.

use sqlx::encode::{Encode, IsNull};
use sqlx::mysql::{MySql as Driver, MySqlArguments, MySqlConnection, MySqlPool, MySqlRow, MySqlTypeInfo};
use sqlx::{Arguments as _, AssertSqlSafe, Decode, Row, Type, TypeInfo as _, ValueRef as _};

use super::execute::next_item;
use super::mysql_values::decode;
#[cfg(feature = "dbctx")]
use super::TableSchema;
use super::{AsyncExecutor, AsyncStreamExecutor, MySql, QueryError, SqlQuery, Value};

/// A `NULL`, which the driver only takes with a type.
struct Null;

impl Type<Driver> for Null {
    fn type_info() -> MySqlTypeInfo {
        <String as Type<Driver>>::type_info()
    }
}

impl Encode<'_, Driver> for Null {
    fn encode_by_ref(&self, _: &mut Vec<u8>) -> Result<IsNull, sqlx::error::BoxDynError> {
        Ok(IsNull::Yes)
    }
}

/// The parameters of `query`. There are always arguments, also none: with them, the rows come in the binary format.
fn bind(query: &SqlQuery) -> Result<MySqlArguments, QueryError> {
    let mut arguments = MySqlArguments::default();
    for value in &query.params {
        match value {
            Value::Null => arguments.add(Null),
            Value::Bool(flag) => arguments.add(*flag),
            Value::Int(number) => arguments.add(*number),
            Value::Float(number) => arguments.add(*number),
            Value::Text(text) => arguments.add(text.as_str()),
            Value::Blob(bytes) => arguments.add(bytes.as_slice()),
        }
        .map_err(QueryError::database)?;
    }
    Ok(arguments)
}

fn row(row: &MySqlRow) -> Result<Vec<Value>, QueryError> {
    (0..row.len())
        .map(|column| {
            let raw = row.try_get_raw(column).map_err(QueryError::database)?;
            if raw.is_null() {
                return Ok(Value::Null);
            }
            let name = raw.type_info().name().to_owned();
            decode(<&[u8] as Decode<'_, Driver>>::decode(raw).map_err(QueryError::database)?, &name)
        })
        .collect()
}

/// Runs a query on `connection` and returns its rows as the server sends them.
fn stream_on(connection: &mut MySqlConnection, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send + '_ {
    async_stream::try_stream! {
        let arguments = bind(&query)?;
        let mut rows = sqlx::query_with(AssertSqlSafe(query.sql), arguments).fetch(&mut *connection);
        while let Some(found) = next_item(rows.as_mut()).await {
            yield row(&found.map_err(QueryError::database)?)?;
        }
    }
}

/// Runs a query on `connection` and returns its rows.
async fn fetch_on(connection: &mut MySqlConnection, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    let arguments = bind(&query)?;
    let rows = sqlx::query_with(AssertSqlSafe(query.sql), arguments).fetch_all(connection).await;
    rows.map_err(QueryError::database)?.iter().map(row).collect()
}

/// Runs SQL on `connection` and returns the number of rows it changed and the last key that it generated. Without
/// parameters, it may be several statements.
async fn execute_on(connection: &mut MySqlConnection, query: SqlQuery) -> Result<(u64, u64), QueryError> {
    let done = if query.params.is_empty() {
        sqlx::raw_sql(AssertSqlSafe(query.sql)).execute(connection).await
    } else {
        let arguments = bind(&query)?;
        sqlx::query_with(AssertSqlSafe(query.sql), arguments).execute(connection).await
    };
    done.map(|done| (done.rows_affected(), done.last_insert_id())).map_err(QueryError::database)
}

impl AsyncExecutor for &MySqlPool {
    type Dialect = MySql;

    fn dialect(&self) -> &MySql {
        &MySql
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        let mut connection = self.acquire().await.map_err(QueryError::database)?;
        fetch_on(&mut connection, query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        let mut connection = self.acquire().await.map_err(QueryError::database)?;
        execute_on(&mut connection, query).await.map(|(rows, _)| rows)
    }

    #[cfg(feature = "dbctx")]
    async fn create_tables(self, tables: Vec<TableSchema>) -> Result<bool, QueryError> {
        // The lock needs one connection, which is closed when this is cancelled.
        let connection = super::SharedConnection::acquire(self).await?;
        (&connection).create_tables(tables).await
    }
}

impl AsyncExecutor for &mut MySqlConnection {
    type Dialect = MySql;

    fn dialect(&self) -> &MySql {
        &MySql
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        fetch_on(self, query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        execute_on(self, query).await.map(|(rows, _)| rows)
    }
}

impl AsyncStreamExecutor for &MySqlPool {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        async_stream::try_stream! {
            let mut connection = self.acquire().await.map_err(QueryError::database)?;
            for await values in stream_on(&mut connection, query) {
                yield values?;
            }
        }
    }
}

impl AsyncStreamExecutor for &mut MySqlConnection {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        stream_on(self, query)
    }
}

#[cfg(feature = "dbctx")]
mod shared {
    use std::borrow::Cow;
    use std::time::Duration;

    use sqlx::mysql::{MySqlConnection, MySqlDatabaseError};
    use sqlx::{AssertSqlSafe, Connection as _};
    use tokio::sync::Mutex;

    use super::{execute_on, fetch_on, stream_on};
    use crate::query::async_connection::{AsyncDriver, Cleanup, DriverCell, Group};
    use crate::query::row::read_rows;
    use crate::query::schema::{SchemaChange, plain};
    use crate::query::shared::{COMMAND_TIMEOUT, Scope, Sealed};
    use crate::query::{BlockingConnection, Database, Migration, MySql, QueryError, SharedConnection, SharedDriver, SqlQuery, TableSchema, Value};

    const TRANSACTION: Scope = Scope {
        begin: "START TRANSACTION",
        commit: "COMMIT",
        rollback: &["ROLLBACK"],
    };

    /// Only one connection at a time changes the schema of a database. The lock is not one of a transaction, which a
    /// statement such as `CREATE TABLE` would end.
    const LOCK: &str = "SELECT GET_LOCK(CONCAT('linqrs_', MD5(DATABASE())), 3600)";
    const UNLOCK: &str = "DO RELEASE_LOCK(CONCAT('linqrs_', MD5(DATABASE())))";

    const CHECKS_ON: &str = "SET SESSION foreign_key_checks = 1";

    impl Sealed for MySqlConnection {}

    impl SharedDriver for MySqlConnection {
        const DATABASE: Database = Database::MySql;

        type Cell = Mutex<DriverCell<MySqlConnection>>;

        fn into_cell(self) -> Self::Cell {
            Mutex::new(DriverCell::Owned(self))
        }

        fn abandon_transaction(shared: &SharedConnection<Self>) {
            shared.roll_back_later();
        }

        fn release(cell: &mut Self::Cell, dirty: bool) {
            cell.get_mut().release(dirty);
        }
    }

    impl AsyncDriver for MySqlConnection {
        type Dialect = MySql;

        const ENDS_WHEN_DROPPED: bool = true;
        const MOST_PARAMETERS: usize = 65_535;

        async fn key_step(&mut self) -> Result<i64, QueryError> {
            // It is more than 1 where several servers of a group take writes.
            let rows: Vec<i64> = read_rows(self.fetch_rows(plain("SELECT @@auto_increment_increment")).await?)?;
            Ok(rows.first().copied().unwrap_or(1))
        }
        // The server ends a transaction by itself after a deadlock, and before a statement such as `CREATE TABLE`. The
        // savepoint is gone then, so that the commit is an error.
        const BEGIN: &'static str = "START TRANSACTION; SAVEPOINT linqrs_transaction";
        const BEGIN_DEFERRED: &'static str = "START TRANSACTION WITH CONSISTENT SNAPSHOT; SAVEPOINT linqrs_transaction";
        const COMMIT: &'static str = "RELEASE SAVEPOINT linqrs_transaction; COMMIT";

        fn restart(error: &QueryError) -> Option<&'static str> {
            const DEADLOCK: u16 = 1213;
            let QueryError::Database(error) = error else {
                return None;
            };
            let number = error.downcast_ref::<sqlx::Error>()?.as_database_error()?.try_downcast_ref::<MySqlDatabaseError>()?.number();
            (number == DEADLOCK).then_some(TRANSACTION.begin)
        }

        fn dialect() -> &'static MySql {
            &MySql
        }

        async fn fetch_rows(&mut self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            fetch_on(self, query).await
        }

        async fn execute_query(&mut self, query: SqlQuery) -> Result<u64, QueryError> {
            execute_on(self, query).await.map(|(rows, _)| rows)
        }

        async fn execute_insert(&mut self, query: SqlQuery) -> Result<(u64, i64), QueryError> {
            execute_on(self, query).await.map(|(rows, key)| (rows, key as i64))
        }

        fn stream_rows(&mut self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
            stream_on(self, query)
        }

        async fn run(&mut self, sql: Cow<'static, str>) -> Result<(), QueryError> {
            sqlx::raw_sql(AssertSqlSafe(sql.into_owned())).execute(self).await.map(drop).map_err(QueryError::database)
        }

        fn scope(group: Group, in_transaction: bool) -> &'static Scope {
            match group {
                _ if !in_transaction => &TRANSACTION,
                Group::Save => &Scope::SAVE,
                Group::Batch => &Scope::BATCH,
            }
        }

        async fn has_transaction(&mut self, known: bool) -> Result<bool, QueryError> {
            Ok(known)
        }

        fn timeout_sql(timeout: Duration) -> String {
            // The first is for a `SELECT`, in milliseconds, and the second for a wait, in seconds.
            let (milliseconds, seconds) = (timeout.as_millis().clamp(1, u128::from(u32::MAX)), timeout.as_secs_f64().ceil().clamp(1.0, 1e9));
            format!("SET SESSION max_execution_time = {milliseconds}, SESSION innodb_lock_wait_timeout = {seconds}")
        }

        async fn change_schema(shared: &SharedConnection<Self>, connection: &mut Self, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
            if shared.is_transaction_open() {
                return Err(QueryError::database("MySQL commits a transaction before it changes a table, so tables cannot be changed in one"));
            }
            let cleanup = Cleanup::new(shared, &["ROLLBACK", CHECKS_ON, UNLOCK]);
            connection.run(LOCK.into()).await?;
            let changed = apply(connection, change).await;
            let unlocked = connection.run(UNLOCK.into()).await;
            cleanup.disarm();
            let changed = changed?;
            // A statement that was prepared for columns of other types is made anew.
            connection.clear_cached_statements().await.map_err(QueryError::database)?;
            unlocked.map(|()| changed)
        }

        fn find_history() -> SqlQuery {
            Self::find_table(super::super::entity::HISTORY_TABLE)
        }

        fn read_history() -> SqlQuery {
            plain("SELECT `id` FROM `__linqrs_migrations` ORDER BY `position`")
        }

        fn find_table(name: &str) -> SqlQuery {
            SqlQuery {
                sql: "SELECT 1 FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = ?".to_owned(),
                params: vec![Value::Text(name.to_owned())],
            }
        }
    }

    async fn apply(connection: &mut MySqlConnection, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
        match change {
            SchemaChange::Create(tables) => create_missing(connection, tables).await,
            SchemaChange::Migrate(migration) => run_migration(connection, migration).await,
            SchemaChange::DropAll => drop_all(connection).await,
        }
    }

    async fn create_missing(connection: &mut MySqlConnection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        let mut missing = Vec::new();
        for table in tables {
            if connection.fetch_rows(MySqlConnection::find_table(table.name())).await?.is_empty() {
                missing.push(table.for_database(Database::MySql));
            }
        }
        // Two tables may refer to each other, and a constraint needs the other table.
        for sql in missing.iter().flat_map(|table| table.statements()).chain(missing.iter().flat_map(|table| table.constraint_sql()).map(String::as_str)) {
            connection.run(sql.to_owned().into()).await?;
        }
        Ok(!missing.is_empty())
    }

    async fn run_migration(connection: &mut MySqlConnection, migration: &Migration) -> Result<bool, QueryError> {
        connection
            .run("CREATE TABLE IF NOT EXISTS `__linqrs_migrations` (`id` varchar(255) NOT NULL, `position` bigint NOT NULL AUTO_INCREMENT UNIQUE, `applied_at` datetime(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6), PRIMARY KEY (`id`))".into())
            .await?;
        let id = || vec![Value::Text(migration.id().to_owned())];
        if !connection.fetch_rows(SqlQuery { sql: "SELECT 1 FROM `__linqrs_migrations` WHERE `id` = ?".to_owned(), params: id() }).await?.is_empty() {
            return Ok(false);
        }
        // One that only changes rows is taken back when it fails.
        connection.run(TRANSACTION.begin.into()).await?;
        let mut ran = connection.run(migration.sql().into()).await;
        if ran.is_ok() {
            ran = connection.execute_query(SqlQuery { sql: "INSERT INTO `__linqrs_migrations` (`id`) VALUES (?)".to_owned(), params: id() }).await.map(drop);
        }
        let end = if ran.is_ok() { TRANSACTION.commit } else { "ROLLBACK" };
        let ended = connection.run(end.into()).await;
        ran.and(ended).map(|()| true)
    }

    async fn drop_all(connection: &mut MySqlConnection) -> Result<bool, QueryError> {
        let relations = plain("SELECT IF(table_type = 'VIEW', 'VIEW', 'TABLE'), table_name FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_type DESC");
        let relations: Vec<(String, String)> = read_rows(connection.fetch_rows(relations).await?)?;
        if relations.is_empty() {
            return Ok(false);
        }
        let drops: String = relations.iter().map(|(kind, name)| format!("DROP {kind} IF EXISTS {}; ", Database::MySql.quote(name))).collect();
        connection.run("SET SESSION foreign_key_checks = 0".into()).await?;
        let dropped = connection.run(drops.into()).await;
        connection.run(CHECKS_ON.into()).await?;
        dropped.map(|()| true)
    }

    impl BlockingConnection<MySqlConnection> {
        /// Connects to the MySQL database at `url` for a blocking program. See
        /// [`connect_mysql`](SharedConnection::connect_mysql).
        ///
        /// ```ignore
        /// let conn = BlockingConnection::open_mysql("mysql://root@localhost/shop")?;
        /// ```
        pub fn open_mysql(url: &str) -> Result<Self, QueryError> {
            Self::connect(SharedConnection::connect_mysql(url))
        }
    }

    impl SharedConnection<MySqlConnection> {
        /// Connects to the MySQL database at `url`, such as `mysql://user:password@localhost/shop`, and shares the
        /// connection, like `UseMySql(...)`. The database has to be there. A `SELECT` may take 30 seconds, and so may the
        /// wait for another transaction, as in Entity Framework.
        ///
        /// ```ignore
        /// let conn = SharedConnection::connect_mysql("mysql://root@localhost/shop").await?;
        /// ```
        pub async fn connect_mysql(url: &str) -> Result<Self, QueryError> {
            let mut connection = MySqlConnection::connect(url).await.map_err(QueryError::database)?;
            connection.run(MySqlConnection::timeout_sql(COMMAND_TIMEOUT).into()).await?;
            Ok(Self::new(connection))
        }
    }
}
