//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations applied
//! once each, like `Database.Migrate()`.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use super::{Dialect, EntityValues, Sqlite};

/// The table of an entity, for `ensure_created` and `ensure_deleted`.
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
}

/// The table that records the applied migrations, like `__EFMigrationsHistory`.
pub(crate) const HISTORY: &str =
    r#"CREATE TABLE IF NOT EXISTS "__linqrs_migrations" ("id" TEXT NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "applied_at" TEXT NOT NULL)"#;

/// The ids of the applied migrations, in the order they were applied.
pub(crate) const APPLIED: &str = r#"SELECT "id" FROM "__linqrs_migrations" ORDER BY rowid"#;

/// Records a migration as applied.
pub(crate) const RECORD: &str = r#"INSERT INTO "__linqrs_migrations" ("id", "applied_at") VALUES (?, datetime('now'))"#;

/// Whether a table exists.
pub(crate) const TABLE_EXISTS: &str = "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?";
