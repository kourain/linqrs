//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations applied
//! once each, like `Database.Migrate()`.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use super::entity::HISTORY_TABLE;
use super::macro_support::check_table_name;
use super::{Dialect, EntityValues, QueryError, SqlQuery, Sqlite, Value};

/// The table of an entity, for `ensure_created`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchema {
    name: &'static str,
    create: String,
}

impl TableSchema {
    /// The table of `E`, with the SQLite statement that creates it as Entity Framework
    /// creates it: a single generated integer key is `INTEGER PRIMARY KEY AUTOINCREMENT`,
    /// another key a `PRIMARY KEY` constraint, and a column that is not an `Option` is
    /// `NOT NULL`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::TableSchema;
    ///
    /// assert_eq!(
    ///     TableSchema::of::<User>().create_sql(),
    ///     r#"CREATE TABLE IF NOT EXISTS "users" ("id" INTEGER NOT NULL CONSTRAINT "PK_users" PRIMARY KEY AUTOINCREMENT, "name" TEXT NOT NULL, "age" INTEGER NOT NULL, "email" TEXT)"#
    /// );
    /// ```
    pub fn of<E: EntityValues>() -> Self {
        // For an entity written by hand: the derive has checked its own.
        const { check_table_name(E::TABLE) };
        let quote = |name: &str| Sqlite.quote_identifier(name);
        let primary_key = quote(&format!("PK_{}", E::TABLE));
        let mut columns: Vec<String> = E::COLUMNS
            .iter()
            .enumerate()
            .map(|(position, name)| {
                let (sql_type, nullable) = E::COLUMN_TYPES.get(position).copied().unwrap_or(("", true));
                let mut column = quote(name);
                if !sql_type.is_empty() {
                    column.push(' ');
                    column.push_str(sql_type);
                }
                if !nullable {
                    column.push_str(" NOT NULL");
                }
                if E::GENERATED == [position] {
                    column.push_str(&format!(" CONSTRAINT {primary_key} PRIMARY KEY AUTOINCREMENT"));
                }
                column
            })
            .collect();
        if !E::KEY.is_empty() && E::GENERATED.is_empty() {
            let key: Vec<String> = E::KEY.iter().map(|&position| quote(E::COLUMNS[position])).collect();
            columns.push(format!("CONSTRAINT {primary_key} PRIMARY KEY ({})", key.join(", ")));
        }
        TableSchema {
            name: E::TABLE,
            create: format!("CREATE TABLE IF NOT EXISTS {} ({})", quote(E::TABLE), columns.join(", ")),
        }
    }

    /// The table's name.
    ///
    /// ```ignore
    /// assert_eq!(TableSchema::of::<User>().name(), "users");
    /// ```
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The statement that creates the table when it does not exist.
    ///
    /// ```ignore
    /// let sql = TableSchema::of::<User>().create_sql();
    /// ```
    pub fn create_sql(&self) -> &str {
        &self.create
    }

    /// The statement that drops the table when it exists.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::TableSchema;
    ///
    /// assert_eq!(TableSchema::of::<User>().drop_sql(), r#"DROP TABLE IF EXISTS "users""#);
    /// ```
    pub fn drop_sql(&self) -> String {
        format!("DROP TABLE IF EXISTS {}", Sqlite.quote_identifier(self.name))
    }
}

/// One step of a database's schema, applied once by `migrate`, like a migration of Entity
/// Framework. The script is SQL, one or more statements; the id names it in the history, so it
/// must not change once applied. Name ids so that they sort in order, such as
/// `20240301_create_users`.
///
/// The script runs in a transaction, so it has no `BEGIN` or `COMMIT` of its own. SQLite changes
/// a table beyond `ALTER TABLE` by rebuilding it: create the new table, copy the rows, drop the
/// old one and rename. Start such a script with `PRAGMA foreign_keys = OFF`, or dropping the old
/// table deletes the rows of other tables that refer to it with `ON DELETE CASCADE`. SQLite
/// ignores the pragma inside a transaction, so `migrate` turns foreign keys off around it, and
/// checks before it commits that the script left no row that refers to a missing one.
///
/// ```ignore
/// const MIGRATIONS: &[Migration] = &[
///     Migration::new("20240301_create_users", "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)"),
///     Migration::new("20240302_add_email", "ALTER TABLE users ADD COLUMN email TEXT"),
/// ];
/// db.migrate(MIGRATIONS)?;
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Migration {
    id: &'static str,
    sql: &'static str,
}

impl Migration {
    /// A migration named `id` that runs `sql`.
    ///
    /// ```no_run
    /// use linqrs::query::Migration;
    ///
    /// const CREATE_USERS: Migration = Migration::new("20240301_create_users", "CREATE TABLE users (id INTEGER PRIMARY KEY)");
    /// assert_eq!(CREATE_USERS.id(), "20240301_create_users");
    /// ```
    pub const fn new(id: &'static str, sql: &'static str) -> Self {
        Migration { id, sql }
    }

    /// The name of the migration in the history.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// The SQL the migration runs.
    pub fn sql(&self) -> &'static str {
        self.sql
    }

    /// The error of the migration when it fails because of `source`.
    pub(crate) fn failed(&self, source: QueryError) -> QueryError {
        QueryError::Migration {
            id: self.id.to_owned(),
            source: Box::new(source),
        }
    }

    /// Finds the record of the migration in the history.
    pub(crate) fn find_record(&self) -> SqlQuery {
        self.query(format!(r#"SELECT 1 FROM "{HISTORY_TABLE}" WHERE "id" = ?"#))
    }

    /// Records the migration as applied.
    pub(crate) fn record(&self) -> SqlQuery {
        self.query(format!(r#"INSERT INTO "{HISTORY_TABLE}" ("id", "applied_at") VALUES (?, datetime('now'))"#))
    }

    fn query(&self, sql: String) -> SqlQuery {
        SqlQuery {
            sql,
            params: vec![Value::Text(self.id.to_owned())],
        }
    }

    /// Whether the script has a statement such as `PRAGMA foreign_keys = OFF`.
    pub(crate) fn turns_foreign_keys_off(&self) -> bool {
        tokens(self.sql).split(|token| *token == Token::Symbol(';')).any(|statement| {
            let [Token::Word(pragma), rest @ ..] = statement else {
                return false;
            };
            // A pragma may name its database, as in `PRAGMA main.foreign_keys`.
            let rest = match rest {
                [_, Token::Symbol('.'), rest @ ..] => rest,
                rest => rest,
            };
            matches!(rest, [Token::Word(name), Token::Symbol('=' | '('), Token::Word(value), ..]
                if pragma == "pragma" && name == "foreign_keys" && ["off", "no", "false", "0"].contains(&value.as_str()))
        })
    }
}

/// A word, name or string of a script in lowercase, or a symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    Symbol(char),
}

/// The words, names, strings and symbols of `sql`, without its comments.
fn tokens(sql: &str) -> Vec<Token> {
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut tokens = Vec::new();
    let mut rest = sql;
    while let Some(first) = rest.chars().next() {
        if let Some(comment) = rest.strip_prefix("--") {
            rest = comment.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, rest)| rest);
        } else if is_word(first) {
            let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
            tokens.push(Token::Word(rest[..end].to_lowercase()));
            rest = &rest[end..];
        } else if let '\'' | '"' | '`' | '[' = first {
            let close = if first == '[' { ']' } else { first };
            let (text, after) = rest[1..].split_once(close).unwrap_or((&rest[1..], ""));
            tokens.push(Token::Word(text.to_lowercase()));
            rest = after;
        } else {
            if !first.is_whitespace() {
                tokens.push(Token::Symbol(first));
            }
            rest = &rest[first.len_utf8()..];
        }
    }
    tokens
}

/// Finds the history: a row, or none before the first migration.
pub(crate) fn find_history() -> SqlQuery {
    find_table(HISTORY_TABLE)
}

/// Creates the history.
pub(crate) fn create_history() -> SqlQuery {
    plain(&format!(
        r#"CREATE TABLE IF NOT EXISTS "{HISTORY_TABLE}" ("id" TEXT NOT NULL CONSTRAINT "PK_{HISTORY_TABLE}" PRIMARY KEY, "applied_at" TEXT NOT NULL)"#
    ))
}

/// Reads the ids of the applied migrations, in the order they were applied.
pub(crate) fn read_history() -> SqlQuery {
    plain(&format!(r#"SELECT "id" FROM "{HISTORY_TABLE}" ORDER BY rowid"#))
}

/// A query without parameters.
pub(crate) fn plain(sql: &str) -> SqlQuery {
    SqlQuery {
        sql: sql.to_owned(),
        params: Vec::new(),
    }
}

/// Finds the table or view `name`: a row with its type, or no row. Names have no case in
/// SQLite.
pub(crate) fn find_table(name: &str) -> SqlQuery {
    SqlQuery {
        sql: "SELECT type FROM sqlite_master WHERE type IN ('table', 'view') AND name = ? COLLATE NOCASE".to_owned(),
        params: vec![Value::Text(name.to_owned())],
    }
}

/// A change of the schema that takes effect as a whole or not at all.
pub(crate) enum SchemaChange<'a> {
    /// Applies a migration that the history does not have.
    Migrate(&'a Migration),
    /// Drops every table and view.
    DropAll,
}

impl SchemaChange<'_> {
    /// Whether foreign keys are off meanwhile. SQLite turns them off only outside a transaction,
    /// so `nested` in one, a migration that needs it fails, and [`drop_script`] does without.
    pub(crate) fn turns_foreign_keys_off(&self, nested: bool) -> bool {
        match self {
            SchemaChange::Migrate(migration) => migration.turns_foreign_keys_off(),
            SchemaChange::DropAll => !nested,
        }
    }
}

/// The type and name of every table and view, the last created first, without the tables that
/// belong to SQLite or to a virtual table.
pub(crate) const TABLES: &str = "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT GLOB 'sqlite_*' \
     AND name NOT IN (SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'shadow') ORDER BY rowid DESC";

/// Drops `tables`, the rows of [`TABLES`]. Foreign keys that are on are checked once every table
/// is gone, since the rows of two tables may refer to each other.
pub(crate) fn drop_script(tables: &[(String, String)]) -> String {
    let drops: String = tables.iter().map(|(kind, name)| format!("DROP {kind} main.{};\n", Sqlite.quote_identifier(name))).collect();
    format!("PRAGMA defer_foreign_keys = ON;\n{drops}PRAGMA defer_foreign_keys = OFF;")
}

/// Finds a new database: a row when it has no tables and the connection uses the journal that is
/// SQLite's default. A database in memory has another one, and so has a connection for which one
/// was chosen. `sqlite_sequence` stays when every table is dropped.
pub(crate) const NEW_DATABASE: &str = "SELECT 1 FROM pragma_journal_mode WHERE journal_mode = 'delete' \
     AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name NOT GLOB 'sqlite_*')";

/// Turns on write-ahead logging, which the file keeps. It fails when another connection is
/// writing, and does not wait for it as a transaction does.
pub(crate) const USE_WAL: &str = "PRAGMA main.journal_mode = WAL";

/// How often [`USE_WAL`] is tried at most. Each try after the first one follows a wait for the
/// other connections, so it hardly ever takes a third one.
pub(crate) const WAL_TRIES: usize = 100;

/// Whether foreign keys are enforced on the connection, as one integer.
pub(crate) const FOREIGN_KEYS: &str = "PRAGMA foreign_keys";
pub(crate) const FOREIGN_KEYS_OFF: &str = "PRAGMA foreign_keys = OFF";
pub(crate) const FOREIGN_KEYS_ON: &str = "PRAGMA foreign_keys = ON";

/// The rows that refer to a missing row: their table, rowid, the table referred to and the
/// position of the foreign key.
pub(crate) const FOREIGN_KEY_CHECK: &str = "PRAGMA foreign_key_check";

/// Fails when `after` has rows that refer to a missing row and that `before` does not have.
pub(crate) fn check_references(mut before: Vec<Vec<Value>>, after: &[Vec<Value>]) -> Result<(), QueryError> {
    // The rows of a table without rowids all read the same, so each cancels only one.
    let broken: Vec<&Vec<Value>> = after
        .iter()
        .filter(|row| match before.iter().position(|old| old == *row) {
            Some(known) => {
                before.swap_remove(known);
                false
            }
            None => true,
        })
        .collect();
    let Some(first) = broken.first() else {
        return Ok(());
    };
    let name = |column: usize| match first.get(column) {
        Some(Value::Text(name)) => name.as_str(),
        _ => "?",
    };
    Err(QueryError::database(format!(
        "foreign key check failed: {} row(s) refer to a missing row, the first in `{}` to `{}`",
        broken.len(),
        name(0),
        name(2)
    )))
}

/// The error of a migration that turns foreign keys off inside a transaction of the caller.
pub(crate) fn foreign_keys_in_transaction() -> QueryError {
    QueryError::database("the migration turns foreign keys off, which SQLite ignores inside a transaction: run `migrate` outside one")
}
