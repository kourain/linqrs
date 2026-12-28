//! Tables created from entities, like `Database.EnsureCreated()`, and SQL migrations applied
//! once each, like `Database.Migrate()`.

// Only the drivers and generated migrations of SQLite use all of the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use super::entity::HISTORY_TABLE;
use super::layout::Layout;
use super::macro_support::check_table_name;
use super::table_name::{bare, split};
use super::{ColumnDefault, DeleteBehavior, Dialect, EntityValues, ForeignKey, Index, QueryError, SqlQuery, Sqlite, StoreType, Value};

/// A database for whose SQL a [`TableSchema`] is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Database {
    Sqlite,
    Postgres,
    MySql,
    SqlServer,
}

impl Database {
    /// The statement that creates the history of the migrations where there is none.
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn create_history(self) -> &'static str {
        match self {
            Database::Sqlite => r#"CREATE TABLE IF NOT EXISTS "__linqrs_migrations" ("id" TEXT NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "applied_at" TEXT NOT NULL, "checksum" TEXT)"#,
            Database::Postgres => {
                r#"CREATE TABLE IF NOT EXISTS "__linqrs_migrations" ("id" text NOT NULL CONSTRAINT "PK___linqrs_migrations" PRIMARY KEY, "position" bigint GENERATED ALWAYS AS IDENTITY, "applied_at" timestamp with time zone NOT NULL DEFAULT now(), "checksum" text)"#
            }
            Database::MySql => {
                "CREATE TABLE IF NOT EXISTS `__linqrs_migrations` (`id` varchar(255) NOT NULL, `position` bigint NOT NULL AUTO_INCREMENT UNIQUE, `applied_at` datetime(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6), `checksum` varchar(255), PRIMARY KEY (`id`))"
            }
            Database::SqlServer => {
                "IF OBJECT_ID(N'[__linqrs_migrations]') IS NULL CREATE TABLE [__linqrs_migrations] ([id] nvarchar(255) NOT NULL CONSTRAINT [PK___linqrs_migrations] PRIMARY KEY, [position] bigint NOT NULL IDENTITY, [applied_at] datetimeoffset NOT NULL DEFAULT SYSDATETIMEOFFSET(), [checksum] nvarchar(255) NULL)"
            }
        }
    }

    /// Finds the column with the checksums, which a history from before there were any does not have.
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn find_checksums(self) -> SqlQuery {
        plain(match self {
            Database::Sqlite => "SELECT 1 FROM pragma_table_info('__linqrs_migrations') WHERE name = 'checksum'",
            Database::Postgres => "SELECT 1 FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = current_schema() AND c.relname = '__linqrs_migrations' AND a.attname = 'checksum' AND NOT a.attisdropped",
            Database::MySql => "SELECT 1 FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = '__linqrs_migrations' AND column_name = 'checksum'",
            Database::SqlServer => "SELECT 1 FROM sys.columns WHERE object_id = OBJECT_ID(N'[__linqrs_migrations]') AND name = N'checksum'",
        })
    }

    /// Adds that column. The statement can run again, but for SQLite, which has none that can.
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn add_checksums(self) -> &'static str {
        match self {
            Database::Sqlite => r#"ALTER TABLE "__linqrs_migrations" ADD COLUMN "checksum" TEXT"#,
            Database::Postgres => r#"ALTER TABLE "__linqrs_migrations" ADD COLUMN IF NOT EXISTS "checksum" text"#,
            Database::MySql => {
                "SET @linqrs = IF((SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = '__linqrs_migrations' AND column_name = 'checksum') = 0, 'ALTER TABLE `__linqrs_migrations` ADD COLUMN `checksum` varchar(255)', 'DO 0'); PREPARE linqrs FROM @linqrs; EXECUTE linqrs; DEALLOCATE PREPARE linqrs"
            }
            Database::SqlServer => "IF COL_LENGTH(N'[__linqrs_migrations]', N'checksum') IS NULL ALTER TABLE [__linqrs_migrations] ADD [checksum] nvarchar(255) NULL",
        }
    }

    /// Reads the ids of the applied migrations, in the order they were applied, and their checksums if there is a column
    /// for these.
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn read_history(self, has_checksums: bool) -> SqlQuery {
        let checksum = if has_checksums { self.quote("checksum") } else { "NULL".to_owned() };
        let position = if self == Database::Sqlite { "rowid".to_owned() } else { self.quote("position") };
        plain(&format!("SELECT {}, {checksum} FROM {} ORDER BY {position}", self.quote("id"), self.quote(HISTORY_TABLE)))
    }

    /// Records the checksum of an applied migration.
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn record_checksum(self, migration: &Migration) -> SqlQuery {
        let (first, second) = self.two_parameters();
        SqlQuery {
            sql: format!("UPDATE {} SET {} = {first} WHERE {} = {second}", self.quote(HISTORY_TABLE), self.quote("checksum"), self.quote("id")),
            params: vec![Value::Text(migration.checksum()), Value::Text(migration.id.to_owned())],
        }
    }

    fn two_parameters(self) -> (&'static str, &'static str) {
        match self {
            Database::Postgres => ("$1", "$2"),
            Database::SqlServer => ("@P1", "@P2"),
            Database::Sqlite | Database::MySql => ("?", "?"),
        }
    }

    /// The first parameter of a statement.
    pub(crate) fn first_parameter(self) -> &'static str {
        match self {
            Database::Postgres => "$1",
            Database::SqlServer => "@P1",
            Database::Sqlite | Database::MySql => "?",
        }
    }

    /// The database whose driver in `sqlx` has this name.
    #[cfg(feature = "_async")]
    pub(crate) const fn named(name: &str) -> Self {
        match name.as_bytes() {
            [b'P', ..] => Database::Postgres,
            [b'M', ..] => Database::MySql,
            _ => Database::Sqlite,
        }
    }

    /// The type of a column whose values are `store`, or that SQLite calls `sql_type`.
    pub(crate) fn column_type(self, store: StoreType, sql_type: &'static str) -> &'static str {
        match (self, store) {
            (Database::Sqlite, _) => sql_type,
            (Database::Postgres, StoreType::Unknown) => match sql_type {
                "INTEGER" => "bigint",
                "REAL" => "double precision",
                "BLOB" => "bytea",
                "NUMERIC" => "numeric",
                _ => "text",
            },
            (Database::MySql, StoreType::Unknown) => match sql_type {
                "INTEGER" => "bigint",
                "REAL" => "double",
                "BLOB" => "longblob",
                "NUMERIC" => "decimal(65,30)",
                _ => "longtext",
            },
            (Database::SqlServer, StoreType::Unknown) => match sql_type {
                "INTEGER" => "bigint",
                "REAL" => "float",
                "BLOB" => "varbinary(max)",
                "NUMERIC" => "decimal(18,2)",
                _ => "nvarchar(max)",
            },
            (Database::SqlServer, StoreType::Bool) => "bit",
            (Database::SqlServer, StoreType::Int16) => "smallint",
            (Database::SqlServer, StoreType::Int32) => "int",
            // `time` has neither a sign nor more than a day.
            (Database::SqlServer, StoreType::Int64 | StoreType::Duration) => "bigint",
            (Database::SqlServer, StoreType::Float32) => "real",
            (Database::SqlServer, StoreType::Float64) => "float",
            (Database::SqlServer, StoreType::Text | StoreType::Json) => "nvarchar(max)",
            (Database::SqlServer, StoreType::Blob) => "varbinary(max)",
            (Database::SqlServer, StoreType::Date) => "date",
            (Database::SqlServer, StoreType::Time) => "time",
            (Database::SqlServer, StoreType::DateTime) => "datetime2",
            (Database::SqlServer, StoreType::Instant) => "datetimeoffset",
            (Database::SqlServer, StoreType::Uuid) => "uniqueidentifier",
            (Database::SqlServer, StoreType::Decimal) => "decimal(18,2)",
            (Database::MySql, StoreType::Bool) => "tinyint(1)",
            (Database::MySql, StoreType::Int16) => "smallint",
            (Database::MySql, StoreType::Int32) => "int",
            (Database::MySql, StoreType::Int64) => "bigint",
            (Database::MySql, StoreType::Float32) => "float",
            (Database::MySql, StoreType::Float64) => "double",
            (Database::MySql, StoreType::Text) => "longtext",
            (Database::MySql, StoreType::Blob) => "longblob",
            (Database::MySql, StoreType::Date) => "date",
            (Database::MySql, StoreType::Time | StoreType::Duration) => "time(6)",
            (Database::MySql, StoreType::DateTime | StoreType::Instant) => "datetime(6)",
            (Database::MySql, StoreType::Uuid) => "char(36)",
            (Database::MySql, StoreType::Decimal) => "decimal(65,30)",
            (Database::MySql, StoreType::Json) => "json",
            (Database::Postgres, StoreType::Json) => "jsonb",
            (Database::Postgres, StoreType::Bool) => "boolean",
            (Database::Postgres, StoreType::Int16) => "smallint",
            (Database::Postgres, StoreType::Int32) => "integer",
            (Database::Postgres, StoreType::Int64) => "bigint",
            (Database::Postgres, StoreType::Float32) => "real",
            (Database::Postgres, StoreType::Float64) => "double precision",
            (Database::Postgres, StoreType::Text) => "text",
            (Database::Postgres, StoreType::Blob) => "bytea",
            (Database::Postgres, StoreType::Date) => "date",
            (Database::Postgres, StoreType::Time) => "time without time zone",
            (Database::Postgres, StoreType::DateTime) => "timestamp without time zone",
            (Database::Postgres, StoreType::Instant) => "timestamp with time zone",
            (Database::Postgres, StoreType::Duration) => "interval",
            (Database::Postgres, StoreType::Uuid) => "uuid",
            (Database::Postgres, StoreType::Decimal) => "numeric",
        }
    }

    /// The value `zero`, as SQLite writes it, of a column whose values are `store`.
    fn zero(self, store: StoreType, zero: &'static str) -> &'static str {
        match (self, store) {
            (Database::Postgres, StoreType::Bool) => "FALSE",
            (Database::Postgres, StoreType::Blob) => "''",
            (Database::SqlServer, StoreType::Blob) => "0x",
            (Database::SqlServer, StoreType::Duration) => "0",
            _ => zero,
        }
    }

    /// The SQL of a default, as it stands after `DEFAULT`.
    pub(crate) fn default_sql(self, default: &ColumnDefault) -> String {
        match (default, self) {
            (ColumnDefault::Sql(sql), _) => format!("({sql})"),
            (ColumnDefault::Value(Value::Bool(flag)), Database::Postgres) => if *flag { "TRUE" } else { "FALSE" }.to_owned(),
            (ColumnDefault::Value(Value::Blob(bytes)), Database::Postgres) => format!("'\\x{}'", hex(bytes)),
            // A default in parentheses may be of any type, also a `longtext`.
            (ColumnDefault::Value(value), Database::MySql) => format!("({})", literal(value).replace('\\', "\\\\")),
            (ColumnDefault::Value(value @ (Value::Text(_) | Value::Blob(_) | Value::Float(_))), Database::SqlServer) => server_literal(value),
            (ColumnDefault::Value(value), _) => literal(value),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

/// The same for a text, bytes or a floating-point number of SQL Server.
fn server_literal(value: &Value) -> String {
    match value {
        Value::Float(number) => format!("{number:e}"),
        Value::Text(text) => format!("N'{}'", text.replace('\'', "''")),
        Value::Blob(bytes) => format!("0x{}", hex(bytes)),
        other => literal(other),
    }
}

/// The SQL of `value`.
fn literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Bool(flag) => i32::from(*flag).to_string(),
        Value::Int(number) => number.to_string(),
        Value::Float(number) => format!("{number:?}"),
        Value::Text(text) => format!("'{}'", text.replace('\'', "''")),
        Value::Blob(bytes) => format!("X'{}'", hex(bytes)),
    }
}

/// The table of an entity with its indexes and foreign keys, for `ensure_created`.
#[derive(Debug, Clone)]
pub struct TableSchema {
    name: &'static str,
    /// Creates the schema of the table unless it is there, for one that has a schema.
    #[cfg_attr(not(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver")), allow(dead_code))]
    schema: Option<String>,
    create: String,
    /// What the statement says of each column, and then of the keys: the last ones are the foreign
    /// keys in their order.
    parts: Vec<String>,
    /// What rows that exist get in each column, for a type that has such a value.
    zeros: Vec<Option<&'static str>>,
    column_count: usize,
    /// The SQL of the default of each column that has one.
    defaults: Vec<Option<String>>,
    indexes: Vec<String>,
    foreign_keys: &'static [ForeignKey],
    /// The tables between this one and others.
    between: &'static [fn() -> TableSchema],
    is_view: bool,
    /// The statements that add the foreign keys once all tables are there, where the table is created without them.
    constraints: Vec<String>,
    /// What the table consists of, on a database other than SQLite.
    pub(crate) layout: Layout,
    /// The same table for another database.
    remake: fn(Database) -> TableSchema,
}

/// Two tables are equal when the statements that create them are.
impl PartialEq for TableSchema {
    fn eq(&self, other: &Self) -> bool {
        self.statements() == other.statements()
    }
}

impl Eq for TableSchema {}

impl TableSchema {
    /// The table of `E`, with the SQLite statements that create it as Entity Framework creates
    /// it: a single generated integer key is `INTEGER PRIMARY KEY AUTOINCREMENT`, another key a
    /// `PRIMARY KEY` constraint, a column that is not an `Option` is `NOT NULL`, and a foreign key
    /// has a constraint and an index.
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
        Self::on::<E>(Database::Sqlite)
    }

    /// The same table for another database, as Entity Framework creates it there: with `bigint GENERATED BY DEFAULT AS
    /// IDENTITY`, `timestamp with time zone` and so on in PostgreSQL. A type that `#[entity(sql_type = "...")]` gives stays
    /// as it is.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Database, TableSchema};
    ///
    /// assert_eq!(
    ///     TableSchema::of::<User>().for_database(Database::Postgres).create_sql(),
    ///     r#"CREATE TABLE IF NOT EXISTS "users" ("id" bigint NOT NULL GENERATED BY DEFAULT AS IDENTITY CONSTRAINT "PK_users" PRIMARY KEY, "name" text NOT NULL, "age" integer NOT NULL, "email" text)"#
    /// );
    /// ```
    pub fn for_database(&self, database: Database) -> Self {
        (self.remake)(database)
    }

    fn on<E: EntityValues>(database: Database) -> Self {
        // For an entity written by hand: the derive has checked its own.
        const { check_table_name(E::TABLE) };
        if database != Database::Sqlite {
            return Self::on_server::<E>(database);
        }
        let default = |position| E::column_default(position).map(|default| database.default_sql(&default));
        let primary_key = format!("CONSTRAINT {} PRIMARY KEY", quote(&format!("PK_{}", bare(E::TABLE))));
        let columns = E::COLUMNS.iter().enumerate().map(|(position, name)| {
            let (sql_type, nullable) = column_type::<E>(position);
            let mut column = quote(name);
            if !sql_type.is_empty() {
                column.push(' ');
                column.push_str(sql_type);
            }
            if !nullable {
                column.push_str(" NOT NULL");
            }
            if let Some(sql) = default(position) {
                column.push_str(" DEFAULT ");
                column.push_str(&sql);
            }
            // Entity Framework gives it no type, but then a decimal, which is text, would not compare.
            if let Some((_, sql, is_stored)) = E::COMPUTED.iter().find(|(computed, ..)| *computed == position) {
                column.push_str(&format!(" AS ({sql}){}", if *is_stored { " STORED" } else { "" }));
            }
            if E::KEY == [position] {
                column.push(' ');
                column.push_str(&primary_key);
            }
            if E::GENERATED == [position] {
                column.push_str(" AUTOINCREMENT");
            }
            column
        });
        let key = (E::KEY.len() > 1).then(|| format!("{primary_key} ({})", quoted(E::COLUMNS, E::KEY)));
        let foreign_keys = E::FOREIGN_KEYS.iter().map(foreign_key::<E>);
        let checks = E::CHECKS.iter().map(|(name, condition)| format!("CONSTRAINT {} CHECK ({condition})", quote(name)));
        let parts: Vec<String> = columns.chain(key).chain(checks).chain(foreign_keys).collect();
        TableSchema {
            name: E::TABLE,
            schema: None,
            create: format!("CREATE TABLE IF NOT EXISTS {} ({})", quote(&bare(E::TABLE)), parts.join(", ")),
            parts,
            zeros: E::COLUMN_ZEROS.to_vec(),
            column_count: E::COLUMNS.len(),
            defaults: (0..E::COLUMNS.len()).map(default).collect(),
            indexes: indexes::<E>().iter().map(create_index::<E>).collect(),
            foreign_keys: E::FOREIGN_KEYS,
            between: E::TABLES_BETWEEN,
            is_view: E::IS_VIEW,
            constraints: Vec::new(),
            layout: Layout::default(),
            remake: Self::on::<E>,
        }
    }

    fn on_server<E: EntityValues>(database: Database) -> Self {
        let layout = Layout::of::<E>(database);
        let parts = layout.parts(database);
        let zero = |(position, zero): (usize, &Option<&'static str>)| zero.map(|zero| database.zero(E::COLUMN_STORES.get(position).copied().unwrap_or_default().0, zero));
        TableSchema {
            name: E::TABLE,
            schema: database.create_schema(E::TABLE),
            create: format!("CREATE TABLE {}{} ({})", if database == Database::SqlServer { "" } else { "IF NOT EXISTS " }, database.quote_table(E::TABLE), parts.join(", ")),
            zeros: E::COLUMN_ZEROS.iter().enumerate().map(zero).collect(),
            column_count: E::COLUMNS.len(),
            defaults: layout.columns.iter().map(|column| column.default.clone()).collect(),
            indexes: layout.indexes.iter().map(|index| database.create_index(E::TABLE, index)).collect(),
            foreign_keys: E::FOREIGN_KEYS,
            between: E::TABLES_BETWEEN,
            is_view: E::IS_VIEW,
            constraints: layout.foreign_keys.iter().map(|key| database.add_foreign_key(E::TABLE, key)).collect(),
            layout,
            parts,
            remake: Self::on::<E>,
        }
    }

    /// The statements that add the foreign keys once every table is there, for a database other than SQLite, which has
    /// them in [`create_sql`](Self::create_sql).
    ///
    /// ```ignore
    /// let statements = TableSchema::of::<Post>().for_database(Database::Postgres).constraint_sql();
    /// ```
    pub fn constraint_sql(&self) -> &[String] {
        &self.constraints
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

    /// The statements that create the indexes of the table, once it is created: those the entity
    /// declares, and one for each foreign key that no other index begins with, as in Entity
    /// Framework.
    ///
    /// ```ignore
    /// let statements = TableSchema::of::<Post>().index_sql();
    /// ```
    pub fn index_sql(&self) -> &[String] {
        &self.indexes
    }

    /// What the statement says of the columns, and then of the key, the checks and the foreign keys.
    pub(crate) fn parts(&self) -> &[String] {
        &self.parts
    }

    pub(crate) fn column_count(&self) -> usize {
        self.column_count
    }

    /// The default of the column at `position`.
    pub(crate) fn default(&self, position: usize) -> Option<&str> {
        self.defaults[position].as_deref()
    }

    /// The value for rows that exist in a new column at `position`, if its type has one.
    pub(crate) fn zero(&self, position: usize) -> Option<&'static str> {
        self.zeros.get(position).copied().flatten()
    }

    /// The foreign keys of the column at `position` alone, as its definition has them.
    pub(crate) fn inline_references(&self, position: usize) -> String {
        let constraints = &self.parts[self.parts.len() - self.foreign_keys.len()..];
        let is_alone = |(key, _): &(&ForeignKey, &String)| key.columns == [position];
        self.foreign_keys.iter().zip(constraints).filter(is_alone).map(|(_, sql)| match sql.split_once("FOREIGN KEY (") {
            Some((constraint, rest)) => format!(" {constraint}{}", rest.find("REFERENCES ").map_or("", |start| &rest[start..])),
            None => String::new(),
        }).collect()
    }

    /// The statements that create the table and then its indexes.
    pub(crate) fn statements(&self) -> Vec<&str> {
        std::iter::once(&self.create).chain(&self.indexes).map(String::as_str).collect()
    }

    /// The statement that drops the table when it exists. Its indexes go with it, and SQLite first
    /// deletes its rows, so drop a table before those that its foreign keys refer to.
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
        format!("DROP TABLE IF EXISTS {}", quote(self.name))
    }
}

pub(crate) fn quote(name: &str) -> String {
    Sqlite.quote_identifier(name)
}

/// The names of the columns at `positions`, quoted, with commas.
fn quoted(columns: &[&str], positions: &[usize]) -> String {
    let names: Vec<String> = positions.iter().map(|&position| quote(columns[position])).collect();
    names.join(", ")
}

/// The names of the columns at `positions`, as they are part of a default name.
fn joined(columns: &[&str], positions: &[usize]) -> String {
    let names: Vec<&str> = positions.iter().map(|&position| columns[position]).collect();
    names.join("_")
}

/// The type of the column at `position` and whether it can be `NULL`.
pub(crate) fn column_type<E: EntityValues>(position: usize) -> (&'static str, bool) {
    E::COLUMN_TYPES.get(position).copied().unwrap_or(("", true))
}

pub(crate) fn foreign_key_name<E: EntityValues>(key: &ForeignKey) -> String {
    key.name.map_or_else(|| format!("FK_{}_{}_{}", bare(E::TABLE), bare(key.principal.table), joined(E::COLUMNS, key.columns)), str::to_owned)
}

pub(crate) fn on_delete<E: EntityValues>(key: &ForeignKey) -> DeleteBehavior {
    // A row that refers to no other one is not to be deleted with it.
    let optional = key.columns.iter().any(|&position| column_type::<E>(position).1);
    key.on_delete.unwrap_or(if optional { DeleteBehavior::NoAction } else { DeleteBehavior::Cascade })
}

pub(crate) fn index_name<E: EntityValues>(index: &Index) -> String {
    index.name.map_or_else(|| format!("IX_{}_{}", bare(E::TABLE), joined(E::COLUMNS, index.columns)), str::to_owned)
}

/// The constraint of a foreign key.
fn foreign_key<E: EntityValues>(key: &ForeignKey) -> String {
    let principal = &key.principal;
    let name = foreign_key_name::<E>(key);
    let on_delete = match on_delete::<E>(key) {
        DeleteBehavior::Cascade => " ON DELETE CASCADE",
        DeleteBehavior::SetNull => " ON DELETE SET NULL",
        DeleteBehavior::Restrict => " ON DELETE RESTRICT",
        DeleteBehavior::NoAction => "",
    };
    format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({}){on_delete}",
        quote(&name),
        quoted(E::COLUMNS, key.columns),
        quote(&bare(principal.table)),
        quoted(principal.columns, principal.key)
    )
}

/// The indexes that `E` declares, and one for each foreign key, with which the database finds the
/// rows that refer to a deleted one, unless its columns are the first ones of the key or of
/// another index.
pub(crate) fn indexes<E: EntityValues>() -> Vec<Index> {
    let mut indexes = E::INDEXES.to_vec();
    for (position, key) in E::FOREIGN_KEYS.iter().enumerate() {
        let is_covered = |columns: &[usize]| columns.starts_with(key.columns);
        // Of two foreign keys of the same columns, the first one has the index.
        let mut others = E::FOREIGN_KEYS.iter().enumerate().filter(|(other, others)| *other < position || others.columns.len() > key.columns.len());
        if !is_covered(E::KEY) && !E::INDEXES.iter().any(|index| is_covered(index.columns)) && !others.any(|(_, other)| is_covered(other.columns)) {
            indexes.push(Index::on(key.columns));
        }
    }
    indexes
}

fn create_index<E: EntityValues>(index: &Index) -> String {
    let columns: Vec<String> = index
        .columns
        .iter()
        .map(|position| quote(E::COLUMNS[*position]) + if index.descending.contains(position) { " DESC" } else { "" })
        .collect();
    let name = index_name::<E>(index);
    let unique = if index.unique { "UNIQUE " } else { "" };
    let filter = index.filter.map_or_else(String::new, |condition| format!(" WHERE {condition}"));
    format!("CREATE {unique}INDEX {} ON {} ({}){filter}", quote(&name), quote(&bare(E::TABLE)), columns.join(", "))
}

/// The tables of a context whose `Table` fields have the tables `own`: these, and those that their
/// foreign keys reach, as Entity Framework adds an entity type that a relationship reaches to the
/// model, with the tables between two of them. Each comes after the ones it refers to, unless they refer to each other.
pub fn context_tables(own: Vec<TableSchema>) -> Vec<TableSchema> {
    let find = |tables: &[TableSchema], name: &str| tables.iter().position(|table| table.name.eq_ignore_ascii_case(name));
    let mut tables: Vec<TableSchema> = Vec::new();
    for table in own {
        // Two entity types may share a table: the first one creates it.
        if find(&tables, table.name).is_none() {
            tables.push(table);
        }
    }
    let mut next = 0;
    while let Some(table) = tables.get(next) {
        for between in table.between {
            let between = between();
            if find(&tables, between.name).is_none() {
                tables.push(between);
            }
        }
        for key in tables[next].foreign_keys {
            if find(&tables, key.principal.table).is_none() {
                tables.push((key.principal.schema)());
            }
        }
        next += 1;
    }

    // Someone else creates a view, and it may read any of the tables.
    tables.retain(|table| !table.is_view);

    fn place(position: usize, principals: &[Vec<usize>], placed: &mut Vec<usize>, seen: &mut [bool]) {
        if !std::mem::replace(&mut seen[position], true) {
            for &principal in &principals[position] {
                place(principal, principals, placed, seen);
            }
            placed.push(position);
        }
    }

    let principals: Vec<Vec<usize>> = tables.iter().map(|table| table.foreign_keys.iter().filter_map(|key| find(&tables, key.principal.table)).collect()).collect();
    let mut placed = Vec::new();
    let mut seen = vec![false; tables.len()];
    for position in 0..tables.len() {
        place(position, &principals, &mut placed, &mut seen);
    }
    let mut tables: Vec<Option<TableSchema>> = tables.into_iter().map(Some).collect();
    placed.into_iter().filter_map(|position| tables[position].take()).collect()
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
    down: Option<&'static str>,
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
        Migration { id, sql, down: None }
    }

    /// The same migration with the SQL that takes it back, like the method `Down` in Entity Framework. `migrate_to` runs it.
    ///
    /// ```no_run
    /// use linqrs::query::Migration;
    ///
    /// const ADD_EMAIL: Migration = Migration::new("20240302_add_email", "ALTER TABLE users ADD email TEXT").with_down("ALTER TABLE users DROP COLUMN email");
    /// assert_eq!(ADD_EMAIL.down(), Some("ALTER TABLE users DROP COLUMN email"));
    /// ```
    pub const fn with_down(self, sql: &'static str) -> Self {
        Migration { down: Some(sql), ..self }
    }

    /// The name of the migration in the history.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// The SQL the migration runs.
    pub fn sql(&self) -> &'static str {
        self.sql
    }

    /// The SQL that takes the migration back.
    pub fn down(&self) -> Option<&'static str> {
        self.down
    }

    /// What the history has of the SQL, to tell when it is changed later: the 64-bit FNV-1a hash of its lines. How they end
    /// does not count, which git changes from one system to another, nor do empty lines at the end.
    pub(crate) fn checksum(&self) -> String {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for line in self.sql.trim_start_matches('\u{feff}').trim_end().lines() {
            for byte in line.bytes().chain(*b"\n") {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
        format!("{hash:016x}")
    }

    /// Whether `name` is the id, or what stands in it after the time.
    pub(crate) fn is_named(&self, name: &str) -> bool {
        self.id == name || self.id.split_once('_').is_some_and(|(_, own)| own.eq_ignore_ascii_case(name))
    }

    /// The error of the migration when it fails because of `source`.
    pub(crate) fn failed(&self, source: QueryError) -> QueryError {
        QueryError::Migration {
            id: self.id.to_owned(),
            source: Box::new(source),
        }
    }

}

/// Whether `script` has a statement such as `PRAGMA foreign_keys = OFF`.
fn turns_foreign_keys_off(script: &str) -> bool {
    tokens(script).split(|token| *token == Token::Symbol(';')).any(|statement| {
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

/// A migration that is applied, or taken back.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Step<'m> {
    pub(crate) migration: &'m Migration,
    pub(crate) is_back: bool,
}

impl<'m> Step<'m> {
    pub(crate) fn apply(migration: &'m Migration) -> Self {
        Step { migration, is_back: false }
    }

    /// The script to run.
    pub(crate) fn sql(&self) -> &'static str {
        if self.is_back { self.migration.down.unwrap_or_default() } else { self.migration.sql }
    }

    pub(crate) fn turns_foreign_keys_off(&self) -> bool {
        turns_foreign_keys_off(self.sql())
    }

    /// Finds the record of the migration in the history. One that is applied has none before, and one that is taken back has it.
    pub(crate) fn find_record(&self, database: Database) -> SqlQuery {
        self.query(format!("SELECT 1 FROM {} WHERE {} = {}", database.quote(HISTORY_TABLE), database.quote("id"), database.first_parameter()))
    }

    /// Records the migration as applied, or forgets it.
    pub(crate) fn record(&self, database: Database) -> SqlQuery {
        let (first, second) = database.two_parameters();
        let mut query = self.query(self.record_sql(database, first, Some(second)));
        query.params.extend((!self.is_back).then(|| Value::Text(self.migration.checksum())));
        query
    }

    /// The same, with `id` for the id and `checksum` for the checksum, if that is to be recorded.
    pub(crate) fn record_sql(&self, database: Database, id: &str, checksum: Option<&str>) -> String {
        let (history, column) = (database.quote(HISTORY_TABLE), database.quote("id"));
        if self.is_back {
            return format!("DELETE FROM {history} WHERE {column} = {id}");
        }
        let (mut columns, mut values) = (column, id.to_owned());
        if let Some(checksum) = checksum {
            columns += &format!(", {}", database.quote("checksum"));
            values += &format!(", {checksum}");
        }
        if database == Database::Sqlite {
            columns += ", \"applied_at\"";
            values += ", datetime('now')";
        }
        format!("INSERT INTO {history} ({columns}) VALUES ({values})")
    }

    fn query(&self, sql: String) -> SqlQuery {
        SqlQuery { sql, params: vec![Value::Text(self.migration.id.to_owned())] }
    }
}

/// What the history of a database tells: the ids of the applied migrations, in the order they were applied, and the
/// checksums of their SQL.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
#[derive(Default)]
pub(crate) struct History {
    pub(crate) rows: Vec<(String, Option<String>)>,
    /// Whether there is a history that has no column for the checksums yet.
    pub(crate) lacks_checksums: bool,
}

#[cfg(any(feature = "db-sqlite", feature = "_async"))]
impl History {
    pub(crate) fn ids(self) -> Vec<String> {
        self.rows.into_iter().map(|(id, _)| id).collect()
    }

    /// Those of `migrations` that are applied and whose checksum is another one, and those that have none.
    pub(crate) fn changed<'m>(&self, migrations: &'m [Migration]) -> (Vec<&'m Migration>, Vec<&'m Migration>) {
        let recorded = |migration: &&'m Migration| self.rows.iter().find(|(id, _)| id == migration.id).map(|(_, checksum)| checksum.as_deref());
        let changed = |migration: &&'m Migration| recorded(migration).flatten().is_some_and(|checksum| checksum != migration.checksum());
        (migrations.iter().filter(changed).collect(), migrations.iter().filter(|migration| recorded(migration) == Some(None)).collect())
    }

    /// What applies the migrations that were not applied yet, or leads to the one named `target`. One that stays applied
    /// has to be as it was then. The other list is of those whose checksums the history does not have.
    pub(crate) fn steps<'m>(&self, migrations: &'m [Migration], target: Option<&str>) -> Result<(Vec<Step<'m>>, Vec<&'m Migration>), QueryError> {
        let ids: Vec<String> = self.rows.iter().map(|(id, _)| id.clone()).collect();
        let steps = match target {
            Some(target) => steps(migrations, &ids, target)?,
            None => migrations.iter().filter(|migration| !ids.iter().any(|id| id == migration.id)).map(Step::apply).collect(),
        };
        let (mut changed, unknown) = self.changed(migrations);
        changed.retain(|migration| !steps.iter().any(|step| step.migration.id == migration.id));
        if !changed.is_empty() {
            return Err(QueryError::MigrationsChanged { ids: changed.iter().map(|migration| migration.id.to_owned()).collect() });
        }
        Ok((steps, unknown))
    }
}

/// The number of the migrations up to the one named `name`, where `0` is before the first one.
pub(crate) fn place_of(migrations: &[Migration], name: &str) -> Result<usize, QueryError> {
    let place = migrations.iter().position(|migration| migration.is_named(name)).map(|position| position + 1);
    place.or((name == "0").then_some(0)).ok_or_else(|| QueryError::database(format!("there is no migration `{name}`")))
}

/// What leads from the `applied` migrations to the one named `target`: those after it are taken back, the last one first,
/// and then the others are applied.
pub(crate) fn steps<'m>(migrations: &'m [Migration], applied: &[String], target: &str) -> Result<Vec<Step<'m>>, QueryError> {
    let (before, after) = migrations.split_at(place_of(migrations, target)?);
    let is_applied = |migration: &&Migration| applied.iter().any(|id| id == migration.id);
    let back = after.iter().rev().filter(is_applied).map(|migration| Step { migration, is_back: true });
    let steps: Vec<Step<'m>> = back.chain(before.iter().filter(|migration| !is_applied(migration)).map(Step::apply)).collect();
    check_way_back(&steps)?;
    Ok(steps)
}

/// Nothing is taken back when one of the migrations cannot be.
pub(crate) fn check_way_back(steps: &[Step<'_>]) -> Result<(), QueryError> {
    match steps.iter().find(|step| step.is_back && step.migration.down.is_none()) {
        Some(step) => Err(step.migration.failed(QueryError::database(format!("it has no script that takes it back, which is `{}.down.sql` beside it", step.migration.id)))),
        None => Ok(()),
    }
}

/// A word, name or string of a script in lowercase, or a symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Token {
    Word(String),
    Symbol(char),
}

/// A token and where it is in the script.
pub(crate) struct Piece {
    pub(crate) token: Token,
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// Whether it is a name or a string in quotes, and so no keyword.
    pub(crate) is_quoted: bool,
}

/// The words, names, strings and symbols of `sql`, without its comments.
fn tokens(sql: &str) -> Vec<Token> {
    pieces(sql).into_iter().map(|piece| piece.token).collect()
}

/// The words, names and strings of `sql` in lowercase.
pub(crate) fn names(sql: &str) -> Vec<String> {
    let name = |token| if let Token::Word(name) = token { Some(name) } else { None };
    tokens(sql).into_iter().filter_map(name).collect()
}

/// The parts of a script between the lines that only say `GO`, as the tools of SQL Server read it.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
pub(crate) fn batches(script: &str) -> Vec<String> {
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

/// The [`tokens`] of `sql` with their places.
pub(crate) fn pieces(sql: &str) -> Vec<Piece> {
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut pieces = Vec::new();
    // An editor may have written a byte order mark, which SQLite skips.
    let mut rest = sql.trim_start_matches('\u{feff}');
    while let Some(first) = rest.chars().next() {
        let start = sql.len() - rest.len();
        let mut push = |token, is_quoted, rest: &str| pieces.push(Piece { token, start, end: sql.len() - rest.len(), is_quoted });
        if let Some(comment) = rest.strip_prefix("--") {
            rest = comment.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, rest)| rest);
        } else if is_word(first) {
            let end = rest.find(|ch| !is_word(ch)).unwrap_or(rest.len());
            push(Token::Word(rest[..end].to_lowercase()), false, &rest[end..]);
            rest = &rest[end..];
        } else if let '\'' | '"' | '`' | '[' = first {
            let close = if first == '[' { ']' } else { first };
            let (text, after) = rest[1..].split_once(close).unwrap_or((&rest[1..], ""));
            push(Token::Word(text.to_lowercase()), true, after);
            rest = after;
        } else {
            if !first.is_whitespace() {
                push(Token::Symbol(first), false, &rest[first.len_utf8()..]);
            }
            rest = &rest[first.len_utf8()..];
        }
    }
    pieces
}

/// Finds the history: a row, or none before the first migration.
pub(crate) fn find_history() -> SqlQuery {
    find_table(HISTORY_TABLE)
}

/// Creates the history.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
pub(crate) fn create_history() -> SqlQuery {
    plain(Database::Sqlite.create_history())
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
        params: vec![Value::Text(bare(name))],
    }
}

/// The statements that create `missing` on a server. Two tables may refer to each other, and a constraint needs the
/// other table.
#[cfg(any(feature = "db-postgres", feature = "db-mysql", feature = "db-sqlserver"))]
pub(crate) fn creating(missing: &[TableSchema]) -> Vec<&str> {
    let mut statements: Vec<&str> = Vec::new();
    for schema in missing.iter().filter_map(|table| table.schema.as_deref()) {
        if !statements.contains(&schema) {
            statements.push(schema);
        }
    }
    statements.extend(missing.iter().flat_map(TableSchema::statements));
    statements.extend(missing.iter().flat_map(|table| table.constraint_sql()).map(String::as_str));
    statements
}

/// The schemas that `tables` name.
pub(crate) fn schemas_of(tables: &[TableSchema]) -> Vec<String> {
    let mut schemas: Vec<String> = tables.iter().filter_map(|table| split(table.name).0).collect();
    schemas.sort_unstable();
    schemas.dedup();
    schemas
}

/// Refuses two tables that only differ in their schema, for a database that has none.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
pub(crate) fn check_schemas(tables: &[TableSchema], database: Database) -> Result<(), QueryError> {
    if database.has_schemas() {
        return Ok(());
    }
    for (position, table) in tables.iter().enumerate() {
        if let Some(other) = tables[..position].iter().find(|other| bare(other.name).eq_ignore_ascii_case(&bare(table.name))) {
            return Err(QueryError::database(format!("`{}` and `{}` are one table there: SQLite and MySQL have no schemas in a database, and the names of tables are written without theirs", other.name, table.name)));
        }
    }
    Ok(())
}

/// A change of the schema that takes effect as a whole or not at all.
#[doc(hidden)]
pub enum SchemaChange<'a> {
    /// Creates those of the tables that do not exist, with their indexes.
    Create(&'a [TableSchema]),
    /// Applies a migration that the history does not have, or takes one back that it has.
    Migrate(Step<'a>),
    /// Records the checksums of applied migrations, in a column that is added if it is not there.
    Checksums(&'a [&'a Migration]),
    /// Drops every table and view, of the schema that the connection uses and of those named here.
    DropAll(#[cfg_attr(not(any(feature = "db-postgres", feature = "db-sqlserver")), allow(dead_code))] &'a [String]),
}

impl SchemaChange<'_> {
    /// Whether foreign keys are off meanwhile. SQLite turns them off only outside a transaction,
    /// so `nested` in one, a migration that needs it fails, and [`drop_script`] does without.
    pub(crate) fn turns_foreign_keys_off(&self, nested: bool) -> bool {
        match self {
            SchemaChange::Create(_) | SchemaChange::Checksums(_) => false,
            SchemaChange::Migrate(step) => step.turns_foreign_keys_off(),
            SchemaChange::DropAll(_) => !nested,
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
    let drops: String = tables.iter().map(|(kind, name)| format!("DROP {kind} main.{};\n", quote(name))).collect();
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
