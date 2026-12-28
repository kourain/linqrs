//! SQL Server through `tiberius`.

use std::borrow::Cow;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tiberius::{Client, Config, EncryptionLevel, QueryItem, QueryStream, SqlBrowser as _, ToSql};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::task::JoinHandle;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt as _};

use super::execute::next_item;
use super::sqlserver_values::{Parameter, decode};
use super::{AsyncExecutor, AsyncStreamExecutor, QueryError, SqlQuery, SqlServer, Value};

/// What carries the bytes to the server.
#[doc(hidden)]
#[derive(Debug)]
pub enum Wire {
    Tcp(TcpStream),
    #[cfg(windows)]
    Pipe(NamedPipeClient),
}

macro_rules! wire {
    ($self:expr, $wire:ident => $call:expr) => {
        match $self.get_mut() {
            Wire::Tcp($wire) => $call,
            #[cfg(windows)]
            Wire::Pipe($wire) => $call,
        }
    };
}

impl AsyncRead for Wire {
    fn poll_read(self: Pin<&mut Self>, context: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        wire!(self, wire => Pin::new(wire).poll_read(context, buffer))
    }
}

impl AsyncWrite for Wire {
    fn poll_write(self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        wire!(self, wire => Pin::new(wire).poll_write(context, bytes))
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        wire!(self, wire => Pin::new(wire).poll_flush(context))
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        wire!(self, wire => Pin::new(wire).poll_shutdown(context))
    }
}

/// A connection to SQL Server. [`SharedConnection::connect_sqlserver`](super::SharedConnection::connect_sqlserver) opens and
/// shares one.
#[derive(Debug)]
pub struct SqlServerConnection {
    /// `None` while a request has it.
    client: Option<Wired>,
    /// The request that runs, or that ran when its caller was cancelled. It ends all the same: what the server says about
    /// its transaction at the end must be read, or it would refuse every other request.
    running: Option<JoinHandle<Answered>>,
    /// How long the server may take to answer.
    timeout: Option<Duration>,
    /// Whether a transaction has begun and not ended.
    has_begun: bool,
    /// The error with which the server has rolled that back. Nothing runs after it but the end of the transaction: it would
    /// be written for good.
    lost: Option<String>,
    /// Whether it is closed when a pool gets it back.
    pub(crate) is_spent: bool,
}

/// As in Entity Framework.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How long the server may take to stop a statement.
const PATIENCE: Duration = Duration::from_secs(5);

type Wired = Client<Compat<Wire>>;

/// What a request is for.
#[derive(Debug, Clone, Copy)]
enum Ask {
    Rows,
    /// The number of rows that a statement changes.
    Count,
    /// A part of a script, which may be anything.
    Script,
}

#[derive(Debug, Default)]
struct Reply {
    rows: Vec<Vec<Value>>,
    count: u64,
}

#[derive(Debug)]
struct Answered {
    /// `None` when it is of no use any more.
    client: Option<Wired>,
    reply: Result<Reply, QueryError>,
    /// Whether the transaction that was open is no longer.
    has_lost: bool,
}

fn failed(error: tiberius::error::Error) -> QueryError {
    QueryError::database(error)
}

/// The value of one of `keys` in an ADO.NET connection string.
fn value_of<'a>(url: &'a str, keys: &[&str]) -> Option<&'a str> {
    let is_key = |key: &str| keys.iter().any(|other| key.trim().replace(' ', "").eq_ignore_ascii_case(other));
    url.split(';').filter_map(|part| part.split_once('=')).find(|(key, _)| is_key(key)).map(|(_, value)| value.trim())
}

/// The named pipe of the LocalDB instance `name`, which this starts.
#[cfg(windows)]
async fn local_db(name: &str) -> Result<String, QueryError> {
    let name = name.to_owned();
    let found = tokio::task::spawn_blocking(move || {
        let run = |command: &str| {
            let tools = std::env::var_os("ProgramFiles").map(|folder| std::path::Path::new(&folder).join("Microsoft SQL Server"));
            let versions = tools.and_then(|folder| std::fs::read_dir(folder).ok()).into_iter().flatten().flatten();
            let mut programs: Vec<std::path::PathBuf> = versions.map(|version| version.path().join("Tools").join("Binn").join("SqlLocalDB.exe")).filter(|program| program.is_file()).collect();
            programs.sort();
            let program = programs.pop().unwrap_or_else(|| "SqlLocalDB.exe".into());
            std::process::Command::new(program).args([command, &name]).output()
        };
        // An instance with one of the names that every user has is made when it is used first.
        run("start").and_then(|_| run("info")).map(|answer| {
            let answer = String::from_utf8_lossy(&answer.stdout).replace('\0', "");
            // The labels are in the language of Windows.
            answer.split_whitespace().find_map(|word| word.strip_prefix("np:")).map(str::to_owned)
        })
    });
    let pipe = found.await.map_err(QueryError::database)?.map_err(QueryError::database)?;
    pipe.ok_or_else(|| QueryError::database("LocalDB has no such instance, or cannot start it: see `SqlLocalDB info`"))
}

impl SqlServerConnection {
    /// Connects with an ADO.NET connection string, as [`connect_sqlserver`](super::SharedConnection::connect_sqlserver) says.
    pub async fn connect(url: &str) -> Result<Self, QueryError> {
        let server = value_of(url, &["server", "datasource", "address", "addr", "networkaddress"]).unwrap_or_default().to_owned();
        let local = server.to_lowercase().strip_prefix(r"(localdb)\").map(|_| server[r"(localdb)\".len()..].to_owned());
        let pipe = server.strip_prefix("np:").or_else(|| server.starts_with(r"\\").then_some(&*server));
        let is_pipe = local.is_some() || pipe.is_some();
        // The driver knows only addresses.
        let other: String = url.split(';').filter(|part| !part.trim().is_empty()).map(|part| {
            let is_server = part.split_once('=').is_some_and(|(_, value)| value.trim() == server);
            if is_server && is_pipe { "server=tcp:localhost;".to_owned() } else { format!("{part};") }
        }).collect();
        let mut config = Config::from_ado_string(&other).map_err(failed)?;
        if is_pipe && value_of(url, &["encrypt"]).is_none() {
            // It does not leave the machine.
            config.encryption(EncryptionLevel::NotSupported);
        }
        config.command_timeout(None);
        match (local, pipe) {
            #[cfg(windows)]
            (Some(name), _) => Self::open_pipe(config, &local_db(&name).await?).await,
            #[cfg(windows)]
            (None, Some(pipe)) => Self::open_pipe(config, pipe).await,
            #[cfg(not(windows))]
            (Some(_), _) | (_, Some(_)) => Err(QueryError::database("LocalDB and named pipes are only on Windows: connect to `server=tcp:host,1433`")),
            (None, None) => Self::connect_with(config).await,
        }
    }

    /// Connects over TCP as `config` says, for what a connection string cannot say.
    pub async fn connect_with(config: Config) -> Result<Self, QueryError> {
        let mut config = config;
        config.command_timeout(None);
        let stream = TcpStream::connect_named(&config).await.map_err(failed)?;
        stream.set_nodelay(true).map_err(QueryError::database)?;
        match Client::connect(config.clone(), Wire::Tcp(stream).compat_write()).await {
            // A gateway, such as that of Azure, sends the client on.
            Err(tiberius::error::Error::Routing { host, port }) => {
                config.host(&host);
                config.port(port);
                let stream = TcpStream::connect((host.as_str(), port)).await.map_err(QueryError::database)?;
                stream.set_nodelay(true).map_err(QueryError::database)?;
                Client::connect(config, Wire::Tcp(stream).compat_write()).await.map(Self::new).map_err(failed)
            }
            client => client.map(Self::new).map_err(failed),
        }
    }

    #[cfg(windows)]
    async fn open_pipe(config: Config, name: &str) -> Result<Self, QueryError> {
        use tokio::net::windows::named_pipe::ClientOptions;

        const BUSY: i32 = 231;
        let mut tries = 0;
        let pipe = loop {
            match ClientOptions::new().open(name) {
                Err(error) if error.raw_os_error() == Some(BUSY) && tries < 100 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                pipe => break pipe.map_err(QueryError::database)?,
            }
        };
        Client::connect(config, Wire::Pipe(pipe).compat_write()).await.map(Self::new).map_err(failed)
    }

    fn new(client: Wired) -> Self {
        SqlServerConnection { client: Some(client), running: None, timeout: Some(TIMEOUT), has_begun: false, lost: None, is_spent: false }
    }

    /// Takes back what the last user of a pooled connection has left: a transaction, and the time for a statement.
    pub(crate) async fn reset(&mut self) -> Result<(), QueryError> {
        self.timeout = Some(TIMEOUT);
        self.run_batch("ROLLBACK").await
    }

    /// The connection of `tiberius` itself, for what only that can do, such as `bulk_insert`.
    pub async fn client(&mut self) -> Result<&mut Client<Compat<Wire>>, QueryError> {
        self.settle().await;
        self.client.as_mut().ok_or_else(broken)
    }

    /// Waits for the request that runs, and returns its reply.
    async fn settle(&mut self) -> Option<Result<Reply, QueryError>> {
        let running = self.running.as_mut()?;
        let answered = running.await;
        self.running = None;
        let answered = match answered {
            Ok(answered) => answered,
            Err(error) => return Some(Err(QueryError::database(error))),
        };
        self.client = answered.client;
        self.is_spent |= self.client.is_none();
        if let (true, Err(error)) = (answered.has_lost, &answered.reply) {
            self.lost = Some(error.to_string());
        }
        Some(answered.reply)
    }

    async fn ask(&mut self, query: SqlQuery, ask: Ask) -> Result<Reply, QueryError> {
        self.settle().await;
        self.check()?;
        let client = self.client.take().ok_or_else(broken)?;
        self.running = Some(tokio::spawn(answer(client, query, ask, self.timeout, self.has_begun)));
        self.settle().await.unwrap_or_else(|| Err(broken()))
    }

    fn check(&self) -> Result<(), QueryError> {
        match &self.lost {
            Some(error) => Err(QueryError::database(format!("the server has rolled the transaction back, after this error: {error}"))),
            None => Ok(()),
        }
    }

    pub(crate) async fn fetch_all(&mut self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.ask(query, Ask::Rows).await.map(|reply| reply.rows)
    }

    pub(crate) async fn execute(&mut self, query: SqlQuery) -> Result<u64, QueryError> {
        // A script begins and ends transactions, which one statement cannot. Nobody counts its rows.
        if query.params.is_empty() && batches(&query.sql).len() > 1 {
            return self.run_script(&query.sql).await.map(|()| 0);
        }
        self.ask(query, Ask::Count).await.map(|reply| reply.count)
    }

    pub(crate) fn stream(&mut self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send + '_ {
        async_stream::try_stream! {
            self.settle().await;
            self.check()?;
            let timeout = self.timeout;
            let mut failure = None;
            let client = self.client.as_mut().ok_or_else(broken)?;
            {
                let params: Vec<Parameter<'_>> = query.params.iter().map(Parameter).collect();
                let params: Vec<&dyn ToSql> = params.iter().map(|param| param as &dyn ToSql).collect();
                match within(timeout, client.query(query.sql.as_str(), &params)).await {
                    Some(Ok(mut rows)) => loop {
                        match within(timeout, next_item(Pin::new(&mut rows))).await {
                            Some(Some(Ok(QueryItem::Row(found)))) if found.result_index() == 0 => yield row(&found)?,
                            Some(Some(Ok(_))) => {}
                            Some(Some(Err(error))) => {
                                failure = Some(Some(failed(error)));
                                break;
                            }
                            Some(None) => break,
                            None => {
                                failure = Some(None);
                                break;
                            }
                        }
                    },
                    Some(Err(error)) => failure = Some(Some(failed(error))),
                    None => failure = Some(None),
                }
            }
            if let Some(error) = failure {
                let was_stopped = error.is_none();
                let error = match error {
                    Some(error) => error,
                    None => stop(client).await,
                };
                if self.has_begun && !has_transaction(client).await {
                    self.lost = Some(error.to_string());
                }
                if was_stopped && !is_in_step(client).await {
                    (self.client, self.is_spent) = (None, true);
                }
                Err(error)?;
            }
        }
    }

    /// Runs statements without parameters and rows: a part of a script at a time, whose parts are apart by a line `GO`.
    pub(crate) async fn run_script(&mut self, script: &str) -> Result<(), QueryError> {
        for sql in batches(script) {
            self.run_batch(&sql).await?;
        }
        Ok(())
    }

    async fn run_batch(&mut self, sql: &str) -> Result<(), QueryError> {
        self.settle().await;
        let sql: Cow<'_, str> = match sql.split_once(' ') {
            None if sql == "ROLLBACK" => {
                (self.has_begun, self.lost) = (false, None);
                "IF @@TRANCOUNT > 0 ROLLBACK".into()
            }
            None if sql == "COMMIT" => {
                self.check()?;
                self.has_begun = false;
                sql.into()
            }
            Some(("SAVEPOINT", name)) => format!("SAVE TRANSACTION {name}").into(),
            // A savepoint is there until the transaction ends.
            Some(("RELEASE", _)) => return self.check(),
            Some(("ROLLBACK", name)) if name.starts_with("TO ") => format!("ROLLBACK TRANSACTION {}", &name[3..]).into(),
            Some(("BEGIN", kind)) if kind.starts_with("TRANSACTION") => {
                self.has_begun = true;
                sql.into()
            }
            _ => sql.into(),
        };
        if sql.trim().is_empty() {
            return Ok(());
        }
        self.ask(SqlQuery { sql: sql.into_owned(), params: Vec::new() }, Ask::Script).await.map(drop)
    }
}

fn broken() -> QueryError {
    QueryError::database("the connection to the server is lost")
}

/// Asks the server, and finds out whether an error has ended the transaction, as a deadlock does and a value that cannot be
/// converted.
async fn answer(mut client: Wired, query: SqlQuery, ask: Ask, timeout: Option<Duration>, has_begun: bool) -> Answered {
    let reply = async {
        Ok(match ask {
            Ask::Rows => Reply { rows: rows(&mut client, &query).await?, count: 0 },
            Ask::Count => Reply { count: change(&mut client, &query).await?, rows: Vec::new() },
            Ask::Script => batch(&mut client, query.sql).await.map(|()| Reply::default())?,
        })
    };
    let reply = within(timeout, reply).await;
    let was_stopped = reply.is_none();
    let reply = match reply {
        Some(reply) => reply,
        None => Err(stop(&mut client).await),
    };
    let has_lost = has_begun && reply.is_err() && !has_transaction(&mut client).await;
    // What comes next must be the answer to what is asked next.
    let is_in_step = !was_stopped || is_in_step(&mut client).await;
    Answered { client: is_in_step.then_some(client), reply, has_lost }
}

/// Whether the server answers what it is asked now, and not what it was asked before.
async fn is_in_step(client: &mut Wired) -> bool {
    let number = i64::from(std::time::UNIX_EPOCH.elapsed().map_or(1, |time| time.subsec_nanos()));
    let ask = SqlQuery { sql: "SELECT @P1".to_owned(), params: vec![Value::Int(number)] };
    matches!(within(Some(PATIENCE), rows(client, &ask)).await, Some(Ok(answer)) if answer == [[Value::Int(number)]])
}

/// Ends a statement that takes too long.
async fn stop(client: &mut Wired) -> QueryError {
    let stopped = within(Some(PATIENCE), client.cancel_query()).await;
    if let Some(Err(tiberius::error::Error::Protocol(_))) = stopped {
        // The statement has ended with a message of its own, and the answer to the signal is still to come. The driver would
        // read each answer one request too late from then on. A request that it cannot write, since its name is too long,
        // sends nothing, but the one after it first reads what is left.
        let _ = tiberius::Command::new("-".repeat(usize::from(u16::MAX) + 1)).exec(client).await;
    }
    QueryError::database("the statement took longer than `set_command_timeout` allows")
}

async fn has_transaction(client: &mut Wired) -> bool {
    let count = SqlQuery { sql: "SELECT @@TRANCOUNT".to_owned(), params: Vec::new() };
    rows(client, &count).await.is_ok_and(|rows| rows.first().and_then(|row| row.first()).is_some_and(|count| *count != Value::Int(0)))
}

async fn batch(client: &mut Wired, sql: String) -> Result<(), QueryError> {
    client.simple_query(sql).await.map_err(failed)?.into_results().await.map(drop).map_err(failed)
}

async fn change(client: &mut Client<Compat<Wire>>, query: &SqlQuery) -> Result<u64, QueryError> {
    let params: Vec<Parameter<'_>> = query.params.iter().map(Parameter).collect();
    let params: Vec<&dyn ToSql> = params.iter().map(|param| param as &dyn ToSql).collect();
    client.execute(query.sql.as_str(), &params).await.map(|done| done.total()).map_err(failed)
}

async fn within<T>(timeout: Option<Duration>, answer: impl Future<Output = T>) -> Option<T> {
    match timeout {
        Some(timeout) => tokio::time::timeout(timeout, answer).await.ok(),
        None => Some(answer.await),
    }
}

/// The parts of a script between the lines that only say `GO`, as the tools of SQL Server read it.
fn batches(script: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    for line in script.split_inclusive('\n') {
        if line.trim().eq_ignore_ascii_case("GO") {
            parts.push(String::new());
        } else if let Some(part) = parts.last_mut() {
            part.push_str(line);
        }
    }
    parts
}

fn row(row: &tiberius::Row) -> Result<Vec<Value>, QueryError> {
    row.cells().map(|(_, value)| decode(value)).collect()
}

/// The rows of the first result of `query`.
async fn rows(client: &mut Client<Compat<Wire>>, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
    let params: Vec<Parameter<'_>> = query.params.iter().map(Parameter).collect();
    let params: Vec<&dyn ToSql> = params.iter().map(|param| param as &dyn ToSql).collect();
    let answer: QueryStream<'_> = client.query(query.sql.as_str(), &params).await.map_err(failed)?;
    answer.into_first_result().await.map_err(failed)?.iter().map(row).collect()
}

impl AsyncExecutor for &mut SqlServerConnection {
    type Dialect = SqlServer;

    fn dialect(&self) -> &SqlServer {
        &SqlServer
    }

    async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.fetch_all(query).await
    }

    async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
        self.execute(query).await
    }
}

impl AsyncStreamExecutor for &mut SqlServerConnection {
    fn fetch_stream(self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
        self.stream(query)
    }
}


#[cfg(feature = "dbctx")]
mod shared {
    use std::borrow::Cow;
    use std::time::Duration;

    use tiberius::Config;
    use tokio::sync::Mutex;

    use super::SqlServerConnection;
    use crate::query::sqlserver_pool::SqlServerLease;
    use crate::query::async_connection::{AsyncDriver, Cleanup, DriverCell, Group, Lent, end_scope};
    use crate::query::row::read_rows;
    use crate::query::schema::{SchemaChange, Step, creating, plain};
    use crate::query::table_name::split;
    use crate::query::shared::{Scope, Sealed};
    use crate::query::{BlockingConnection, Database, QueryError, SharedConnection, SharedDriver, SqlQuery, SqlServer, TableSchema, Value};

    const TRANSACTION: Scope = Scope {
        begin: "BEGIN TRANSACTION",
        commit: "COMMIT",
        rollback: &["ROLLBACK"],
    };

    /// Only one connection at a time changes the schema: two that create one table at once would fail. The lock goes with
    /// the transaction.
    const LOCK: &str = "DECLARE @got int; EXEC @got = sp_getapplock @Resource = N'__linqrs_migrations', @LockMode = 'Exclusive', @LockTimeout = -1; IF @got < 0 THROW 50000, N'cannot lock the schema', 1";

    impl Sealed for SqlServerConnection {}

    impl Lent for SqlServerConnection {
        type Lease = SqlServerLease;

        fn close_on_drop(lease: &mut SqlServerLease) {
            lease.close_on_drop();
        }
    }

    impl SharedDriver for SqlServerConnection {
        const DATABASE: Database = Database::SqlServer;

        type Cell = Mutex<DriverCell<SqlServerConnection>>;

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

    impl AsyncDriver for SqlServerConnection {
        type Dialect = SqlServer;

        const ENDS_WHEN_DROPPED: bool = true;
        /// A statement has at most 2,100, and `sp_executesql` two of its own.
        const MOST_PARAMETERS: usize = 2_098;
        const BEGIN: &'static str = TRANSACTION.begin;
        const BEGIN_DEFERRED: &'static str = TRANSACTION.begin;

        fn dialect() -> &'static SqlServer {
            &SqlServer
        }

        async fn fetch_rows(&mut self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            self.fetch_all(query).await
        }

        async fn execute_query(&mut self, query: SqlQuery) -> Result<u64, QueryError> {
            self.execute(query).await
        }

        fn stream_rows(&mut self, query: SqlQuery) -> impl futures_core::Stream<Item = Result<Vec<Value>, QueryError>> + Send {
            self.stream(query)
        }

        async fn run(&mut self, sql: Cow<'static, str>) -> Result<(), QueryError> {
            self.run_script(&sql).await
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

        fn timeout_sql(_: Duration) -> String {
            unreachable!("the connection keeps it")
        }

        async fn set_timeout(&mut self, timeout: Duration) -> Result<(), QueryError> {
            self.timeout = (!timeout.is_zero()).then_some(timeout);
            Ok(())
        }

        async fn change_schema(shared: &SharedConnection<Self>, connection: &mut Self, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
            let scope = if shared.is_transaction_open() { &Scope::SCHEMA } else { &TRANSACTION };
            let cleanup = Cleanup::new(shared, scope.rollback);
            connection.run(scope.begin.into()).await?;
            // Others may hold the lock for as long as their migration takes.
            let timeout = connection.timeout.take();
            let changed = apply(connection, change).await;
            let changed = end_scope(connection, scope, changed).await;
            connection.timeout = timeout;
            cleanup.disarm();
            changed
        }

        fn find_history() -> SqlQuery {
            Self::find_table(super::super::entity::HISTORY_TABLE)
        }


        fn find_table(name: &str) -> SqlQuery {
            let (schema, table) = split(name);
            let which = if schema.is_some() { "@P2" } else { "" };
            SqlQuery {
                sql: format!("SELECT 1 FROM sys.objects WHERE name = @P1 AND schema_id = SCHEMA_ID({which}) AND type IN ('U', 'V')"),
                params: [table].into_iter().chain(schema).map(Value::Text).collect(),
            }
        }
    }

    /// Makes `change` in the transaction that is open.
    async fn apply(connection: &mut SqlServerConnection, change: &SchemaChange<'_>) -> Result<bool, QueryError> {
        connection.run(LOCK.into()).await?;
        match change {
            SchemaChange::Create(tables) => create_missing(connection, tables).await,
            SchemaChange::Migrate(step) => run_migration(connection, *step).await,
            SchemaChange::Checksums(migrations) => crate::query::async_connection::record_checksums(connection, migrations).await,
            SchemaChange::DropAll(schemas) => drop_all(connection, schemas).await,
        }
    }

    async fn create_missing(connection: &mut SqlServerConnection, tables: &[TableSchema]) -> Result<bool, QueryError> {
        let mut missing = Vec::new();
        for table in tables {
            if connection.fetch_rows(SqlServerConnection::find_table(table.name())).await?.is_empty() {
                missing.push(table.for_database(Database::SqlServer));
            }
        }
        for sql in creating(&missing) {
            connection.run(sql.to_owned().into()).await?;
        }
        Ok(!missing.is_empty())
    }

    async fn run_migration(connection: &mut SqlServerConnection, step: Step<'_>) -> Result<bool, QueryError> {
        connection.run(Database::SqlServer.create_history().into()).await?;
        if connection.fetch_rows(step.find_record(Database::SqlServer)).await?.is_empty() == step.is_back {
            return Ok(false);
        }
        connection.run(step.sql().into()).await?;
        connection.execute_query(step.record(Database::SqlServer)).await?;
        Ok(true)
    }

    async fn drop_all(connection: &mut SqlServerConnection, schemas: &[String]) -> Result<bool, QueryError> {
        let schemas: String = schemas.iter().map(|schema| format!(", N'{}'", schema.replace('\'', "''"))).collect();
        let is_of = |schema: &str| format!("{schema} IN (SCHEMA_NAME(){schemas})");
        // Tables of other schemas may refer to one that goes.
        let keys = format!(
            "SELECT CONCAT(QUOTENAME(SCHEMA_NAME(schema_id)), '.', QUOTENAME(OBJECT_NAME(parent_object_id))), QUOTENAME(name) FROM sys.foreign_keys WHERE {} OR {}",
            is_of("SCHEMA_NAME(schema_id)"),
            is_of("OBJECT_SCHEMA_NAME(referenced_object_id)")
        );
        let relations = format!(
            "SELECT CASE type WHEN 'V' THEN 'VIEW' ELSE 'TABLE' END, CONCAT(QUOTENAME(SCHEMA_NAME(schema_id)), '.', QUOTENAME(name)) FROM sys.objects WHERE {} AND type IN ('U', 'V') AND is_ms_shipped = 0 ORDER BY type DESC, object_id DESC",
            is_of("SCHEMA_NAME(schema_id)")
        );
        let relations: Vec<(String, String)> = read_rows(connection.fetch_rows(plain(&relations)).await?)?;
        let keys: Vec<(String, String)> = read_rows(connection.fetch_rows(plain(&keys)).await?)?;
        for (table, key) in &keys {
            connection.run(format!("ALTER TABLE {table} DROP CONSTRAINT {key}").into()).await?;
        }
        for (kind, name) in &relations {
            connection.run(format!("DROP {kind} {name}").into()).await?;
        }
        Ok(!relations.is_empty())
    }

    impl BlockingConnection<SqlServerConnection> {
        /// Connects to a SQL Server database for a blocking program. See
        /// [`connect_sqlserver`](SharedConnection::connect_sqlserver).
        ///
        /// ```ignore
        /// let conn = BlockingConnection::open_sqlserver(r"Server=(localdb)\mssqllocaldb;Database=shop;Trusted_Connection=True")?;
        /// ```
        pub fn open_sqlserver(url: &str) -> Result<Self, QueryError> {
            Self::connect(SharedConnection::connect_sqlserver(url))
        }
    }

    impl SharedConnection<SqlServerConnection> {
        /// Connects to a SQL Server database with an ADO.NET connection string and shares the connection, like
        /// `UseSqlServer(...)`: `Server=localhost,1433;Database=shop;User Id=app;Password=secret;TrustServerCertificate=True`.
        /// On Windows, `Server=(localdb)\mssqllocaldb` starts that instance of LocalDB, `Server=np:\\.\pipe\sql\query` is a
        /// named pipe, and `Trusted_Connection=True` logs in as the user of the program. The database has to be there. The
        /// server may take 30 seconds to answer, as in Entity Framework.
        ///
        /// ```ignore
        /// let conn = SharedConnection::connect_sqlserver(r"Server=(localdb)\mssqllocaldb;Database=shop;Trusted_Connection=True").await?;
        /// ```
        pub async fn connect_sqlserver(url: &str) -> Result<Self, QueryError> {
            SqlServerConnection::connect(url).await.map(Self::new)
        }

        /// The same for a [`Config`] of `tiberius`, such as one with a token of Azure.
        pub async fn connect_sqlserver_with(config: Config) -> Result<Self, QueryError> {
            SqlServerConnection::connect_with(config).await.map(Self::new)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_has_parts() {
        assert_eq!(batches("CREATE TABLE a (b int);\r\nGO\r\nINSERT INTO a VALUES (1) -- GO\n  go  \nSELECT 1"), ["CREATE TABLE a (b int);\r\n", "INSERT INTO a VALUES (1) -- GO\n", "SELECT 1"]);
        assert_eq!(batches("GOTO x"), ["GOTO x"]);
    }

    #[test]
    fn a_connection_string_has_values() {
        let url = r"Server=(LocalDB)\x;Database=a;Trusted_Connection=True; Data Source = y";
        assert_eq!((value_of(url, &["server"]), value_of(url, &["datasource"]), value_of(url, &["encrypt"])), (Some(r"(LocalDB)\x"), Some("y"), None));
    }
}
