#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use linqrs::query::Entity;

/// The tables of `query_common`'s `User` and `Order`, and of `File` and `StrictUser` below.
pub const SCHEMA: &str = "
    CREATE TABLE users (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        age INTEGER NOT NULL,
        email TEXT
    );
    INSERT INTO users (id, name, age, email) VALUES
        (1, 'Anna', 17, 'anna@example.com'),
        (2, 'Bob', 25, NULL),
        (3, 'Alice', 34, 'alice@example.com'),
        (4, 'Chris', 65, 'chris@example.com'),
        (5, 'Eve', 25, 'eve@example.com');
    CREATE TABLE orders (
        id INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL,
        total REAL NOT NULL
    );
    INSERT INTO orders (id, user_id, total) VALUES
        (1, 1, 10.5),
        (2, 1, 4.5),
        (3, 3, 20.0),
        (4, 4, 7.0);
    CREATE TABLE files (
        id INTEGER PRIMARY KEY,
        data BLOB NOT NULL,
        public INTEGER NOT NULL,
        size REAL
    );
    INSERT INTO files (id, data, public, size) VALUES
        (1, x'00FF10', 1, 3),
        (2, x'', 0, NULL);
    CREATE TABLE order_line (
        order_id INTEGER NOT NULL,
        quantity INTEGER NOT NULL
    );
    CREATE TABLE settings (
        name TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    INSERT INTO settings (name, value) VALUES ('theme', 'dark');
";

/// A table with a blob, a boolean and a nullable real column.
#[derive(Entity, Debug, PartialEq)]
#[entity(table = "files")]
pub struct File {
    pub id: i64,
    pub data: Vec<u8>,
    pub public: bool,
    pub size: Option<f64>,
}

/// `users` with `email` declared as never `NULL`, to read a `NULL` into a `String`.
#[derive(Entity, Debug)]
#[entity(table = "users")]
pub struct StrictUser {
    pub id: i64,
    pub name: String,
    pub age: i32,
    pub email: String,
}

/// A table whose key is a text column marked `#[entity(key)]`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "settings")]
pub struct Setting {
    #[entity(key)]
    pub name: String,
    pub value: String,
}

/// A SQLite file in the temp directory, deleted on drop, for tests with several connections.
pub struct TempFile(pub PathBuf);

impl TempFile {
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let file = format!("linqrs_{name}_{}_{}.db", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let file = TempFile(std::env::temp_dir().join(file));
        file.remove();
        file
    }

    /// Creates the file with [`SCHEMA`].
    pub fn seeded(name: &str) -> Self {
        let file = Self::new(name);
        file.open().execute_batch(SCHEMA).unwrap();
        file
    }

    /// Opens another connection to the file.
    pub fn open(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.0).unwrap()
    }

    pub fn url(&self) -> String {
        format!("sqlite:{}", self.0.display().to_string().replace('\\', "/"))
    }

    /// Deletes the file. Windows deletes no open file, and an async connection closes on a thread
    /// of its own, a moment after it is dropped.
    fn remove(&self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let path = format!("{}{suffix}", self.0.display());
            for _ in 0..200 {
                match std::fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(5)),
                    _ => break,
                }
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Runs `future` until it was polled `polls` times and drops it, as a timeout does. Returns
/// whether it ended before that.
pub async fn cancel_after<F: Future>(polls: usize, future: F) -> bool {
    let mut future = std::pin::pin!(future);
    let mut left = polls;
    std::future::poll_fn(|context| {
        left -= 1;
        match future.as_mut().poll(context) {
            std::task::Poll::Ready(output) => {
                drop(output);
                std::task::Poll::Ready(true)
            }
            std::task::Poll::Pending if left == 0 => std::task::Poll::Ready(false),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    })
    .await
}

/// Runs `test` with one poll, with two and so on, until the operation that it cancels after that
/// many polls ends before. So the operation stops at every place where it waits for the database.
/// The database may answer before it is waited for: the test runs again when nothing was cancelled.
pub async fn at_every_wait(mut test: impl AsyncFnMut(usize) -> bool) {
    for _ in 0..50 {
        let mut polls = 1;
        while !test(polls).await {
            polls += 1;
        }
        if polls > 1 {
            return;
        }
    }
    panic!("the operation was never cancelled");
}

/// Runs `save` until its commit waits for another connection that reads, and cancels it there.
/// Returns the connection that reads: the commit can go on once it is dropped.
pub async fn cancel_commit<F: Future>(file: &TempFile, save: F) -> rusqlite::Connection {
    let reader = file.open();
    reader.execute_batch("BEGIN; SELECT * FROM sqlite_schema;").unwrap();
    // Nobody else can begin to read while the commit waits.
    let other = file.open();
    other.busy_timeout(Duration::ZERO).unwrap();
    let commit_waits = async {
        while other.query_row("SELECT COUNT(*) FROM sqlite_schema", [], |_| Ok(())).is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = save => panic!("the commit did not wait for the reader"),
        () = commit_waits => {}
    }
    reader
}
