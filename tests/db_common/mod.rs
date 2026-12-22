#![allow(dead_code)]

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
