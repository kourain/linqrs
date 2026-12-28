use std::any::type_name;
use std::error::Error;
use std::fmt;

use super::{Value, ValueKind};

/// Failures of running a query, like the exceptions that `ToList` or `First` throw in
/// Entity Framework.
#[derive(Debug)]
#[non_exhaustive]
pub enum QueryError {
    /// `first`, `single`, `last` or `element_at` found no row.
    NoElements,
    /// `single` or `single_or_default` found more than one row.
    MoreThanOneElement,
    /// A column's value does not convert to the Rust type of its field, such as `NULL` for
    /// an `i64`.
    Conversion {
        /// The column's position in the row, counted from 0.
        column: usize,
        /// The Rust type the value was read as.
        expected: &'static str,
        /// The value the database returned.
        found: Value,
    },
    /// A row has fewer columns than the Rust type reads.
    MissingColumn {
        /// The position of the first missing column, counted from 0.
        column: usize,
    },
    /// An update or delete of `save_changes` found no row with the entity's key, as
    /// `DbUpdateConcurrencyException` reports in Entity Framework. No change was written.
    RowNotFound {
        /// The statement that changed no row.
        sql: String,
    },
    /// A change of `save_changes` has a temporary key that no real one can replace, as Entity
    /// Framework refuses to save a temporary value. No change was written.
    TemporaryKey {
        /// The table that the change writes to.
        table: &'static str,
        /// The column with the temporary key.
        column: &'static str,
        /// The table of the added row that has the key, when the column is no foreign key to it.
        /// `None` when no change adds a row with the key before.
        key_of: Option<&'static str>,
    },
    /// `add` or `update` was given an entity whose navigations hold one that an earlier
    /// `save_changes` added, but which has not got its key since. It would be added once more, so no
    /// change was written.
    KeyNotAssigned {
        /// The table of the entity without its key.
        table: &'static str,
    },
    /// `update` was given an entity that `add` had left to the defaults of the database, and a query has returned
    /// its row since. It has the value for "not set" in such a column, and the context cannot tell whether that is
    /// from before or was set now. No change was written.
    DefaultsNotAssigned {
        /// The table of the entity.
        table: &'static str,
    },
    /// `update` was given an entity without one that its navigation held, whose foreign key can neither be
    /// `NULL` nor delete its row, as `on_delete` says. Entity Framework throws then, too. No change was
    /// written.
    Severed {
        /// The table of the entity that is missing.
        table: &'static str,
        /// The table to which its foreign key refers.
        principal: &'static str,
    },
    /// `execute_update` was given no column to set, which setters written with `if` can do.
    /// Nothing was run.
    NothingToUpdate,
    /// A migration of `migrate` failed. It was rolled back, and so were none of the
    /// migrations before it, which stay applied.
    Migration {
        /// The id of the migration that failed.
        id: String,
        /// Why it failed.
        source: Box<QueryError>,
    },
    /// The SQL of migrations was changed after they were applied, so that `migrate` did nothing.
    MigrationsChanged {
        /// The ids of these migrations.
        ids: Vec<String>,
    },
    /// `add_migration` wrote no migration, since it has to be told something about the changes of the
    /// model, or could not read or write the folder.
    MigrationNotAdded {
        /// Why, one reason a line.
        reason: String,
    },
    /// The database or its driver reported an error.
    Database(Box<dyn Error + Send + Sync>),
}

impl QueryError {
    /// Wraps an error from the database driver.
    ///
    /// ```no_run
    /// use linqrs::query::QueryError;
    ///
    /// let error = QueryError::database(std::io::Error::other("disk full"));
    /// assert_eq!(error.to_string(), "database error: disk full");
    /// ```
    pub fn database(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        QueryError::Database(error.into())
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::NoElements => f.write_str("sequence contains no elements"),
            QueryError::MoreThanOneElement => f.write_str("sequence contains more than one element"),
            QueryError::Conversion { column, expected, found } => write!(f, "column {column}: cannot read {found:?} as `{expected}`"),
            QueryError::MissingColumn { column } => write!(f, "the row has no column {column}"),
            QueryError::RowNotFound { sql } => write!(f, "no row was changed by `{sql}`"),
            QueryError::TemporaryKey { table, column, key_of: Some(other) } => {
                write!(
                    f,
                    "`{table}.{column}` has the temporary key of a new row of `{other}`, but it is no foreign key to it, which `#[entity(foreign_key = ...)]` declares"
                )
            }
            QueryError::TemporaryKey { table, column, key_of: None } => {
                write!(f, "`{table}.{column}` has the temporary key of a row that no change adds before it")
            }
            QueryError::KeyNotAssigned { table } => {
                write!(
                    f,
                    "an entity of `{table}` was saved, but it has not got its key, so it would be added once more: after `save_changes`, call `assign_key` on what `add` or `update` returned"
                )
            }
            QueryError::DefaultsNotAssigned { table } => {
                write!(
                    f,
                    "an entity of `{table}` was saved, but it has not got the defaults of the database: after `save_changes`, call `assign_key` on what `add` returned, or `detach` it before a query returns another copy"
                )
            }
            QueryError::Severed { table, principal } => {
                write!(
                    f,
                    "an entity of `{table}` was taken out of its entity of `{principal}`, but its foreign key can neither be NULL nor delete it: remove it, put it into another list, or declare the foreign key with `on_delete = Cascade`"
                )
            }
            QueryError::NothingToUpdate => f.write_str("execute_update sets no column"),
            QueryError::Migration { id, source } => write!(f, "migration `{id}` failed: {source}"),
            QueryError::MigrationsChanged { ids } => write!(
                f,
                "the SQL of `{}` was changed after it was applied to this database, which does not run it again: take the change back and write a new migration, or let `accept_changed_migrations` or `cargo linqrs database update --accept-changes` record that the database is right",
                ids.join("`, `")
            ),
            QueryError::MigrationNotAdded { reason } => write!(f, "no migration was added: {reason}"),
            QueryError::Database(error) => write!(f, "database error: {error}"),
        }
    }
}

impl Error for QueryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            QueryError::Database(error) => Some(error.as_ref()),
            QueryError::Migration { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// The values of one result row, read from left to right by [`FromRow`].
#[derive(Debug)]
pub struct RowReader {
    values: std::vec::IntoIter<Value>,
    column: usize,
}

impl RowReader {
    /// Starts reading `values` at the first column.
    ///
    /// ```no_run
    /// use linqrs::query::{RowReader, Value};
    ///
    /// let mut row = RowReader::new(vec![Value::Int(7), Value::Text("Eve".into())]);
    /// assert_eq!(row.read::<i64>().unwrap(), 7);
    /// assert_eq!(row.read::<String>().unwrap(), "Eve");
    /// ```
    pub fn new(values: Vec<Value>) -> Self {
        Self { values: values.into_iter(), column: 0 }
    }

    /// Reads the next column as `T`.
    ///
    /// ```no_run
    /// use linqrs::query::{QueryError, RowReader, Value};
    ///
    /// let mut row = RowReader::new(vec![Value::Null]);
    /// assert!(matches!(row.read::<i64>(), Err(QueryError::Conversion { column: 0, .. })));
    /// ```
    pub fn read<T: FromValue>(&mut self) -> Result<T, QueryError> {
        let column = self.column;
        let value = self.values.next().ok_or(QueryError::MissingColumn { column })?;
        self.column += 1;
        T::from_value(value).map_err(|found| QueryError::Conversion {
            column,
            expected: type_name::<T>(),
            found,
        })
    }

    /// The next column as it is.
    pub(crate) fn take(&mut self) -> Result<Value, QueryError> {
        let column = self.column;
        self.column += 1;
        self.values.next().ok_or(QueryError::MissingColumn { column })
    }

    /// The columns not read yet.
    ///
    /// ```no_run
    /// use linqrs::query::{RowReader, Value};
    ///
    /// let mut row = RowReader::new(vec![Value::Int(1), Value::Null]);
    /// row.read::<i64>().unwrap();
    /// assert_eq!(row.remaining(), [Value::Null]);
    /// ```
    pub fn remaining(&self) -> &[Value] {
        self.values.as_slice()
    }

    /// Skips `count` columns.
    ///
    /// ```no_run
    /// use linqrs::query::{RowReader, Value};
    ///
    /// let mut row = RowReader::new(vec![Value::Null, Value::Int(2)]);
    /// row.skip(1);
    /// assert_eq!(row.read::<i64>().unwrap(), 2);
    /// ```
    pub fn skip(&mut self, count: usize) {
        for _ in 0..count {
            if self.values.next().is_some() {
                self.column += 1;
            }
        }
    }
}

/// What the values of a Rust type are, from which a database other than SQLite chooses the type of a column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum StoreType {
    /// Only [`SQL_TYPE`](FromValue::SQL_TYPE) tells.
    #[default]
    Unknown,
    Bool,
    Int16,
    Int32,
    Int64,
    Float32,
    Float64,
    Text,
    Blob,
    Date,
    Time,
    /// A date and time without an offset, like a `DateTime` that is not in UTC.
    DateTime,
    /// A moment: a date and time in UTC or with an offset.
    Instant,
    /// A length of time, like a `TimeSpan`.
    Duration,
    Uuid,
    Decimal,
    /// A JSON document.
    Json,
}

/// What a column holds, and whether its SQL type is given, as `#[entity(sql_type = "...")]` does, whatever the database is.
#[doc(hidden)]
pub type ColumnStore = (StoreType, bool);

/// The default of a column: a value, or SQL that calculates it.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnDefault {
    Value(Value),
    Sql(String),
}

/// Rust types read from one column. `#[derive(DbEnum)]` implements it for an enum; implement it to
/// read other column types of your own.
pub trait FromValue: Sized {
    /// How values of the type compare in a query. Set it for a type that wraps a decimal or a
    /// time with an offset, such as `struct Price(Decimal)`.
    ///
    /// ```no_run
    /// use linqrs::query::{FromValue, ValueKind};
    ///
    /// assert_eq!(i64::KIND, ValueKind::Plain);
    /// ```
    const KIND: ValueKind = ValueKind::Plain;

    /// The type of a column of this type on SQLite, for `ensure_created`. By default the column
    /// gets no type, and SQLite keeps each value in it as it is.
    ///
    /// ```no_run
    /// use linqrs::query::FromValue;
    ///
    /// assert_eq!((bool::SQL_TYPE, String::SQL_TYPE), ("INTEGER", "TEXT"));
    /// ```
    const SQL_TYPE: &'static str = "";

    /// What the values are, for the type of a column in a database other than SQLite. By default
    /// [`SQL_TYPE`](Self::SQL_TYPE) tells: `INTEGER` is a `bigint` in PostgreSQL, `REAL` a `double precision`, `BLOB` a
    /// `bytea`, and anything else a `text`.
    ///
    /// ```no_run
    /// use linqrs::query::{FromValue, StoreType};
    ///
    /// assert_eq!(i32::STORE, StoreType::Int32);
    /// ```
    const STORE: StoreType = StoreType::Unknown;

    /// The value, as SQL, that the rows of a table get when `add_migration` adds a required column of
    /// this type, such as `0` for a number. `None`, the default, when no value fits every row, as for
    /// a date: then `add_migration` asks for one.
    ///
    /// ```no_run
    /// use linqrs::query::FromValue;
    ///
    /// assert_eq!((i64::SQL_ZERO, String::SQL_ZERO), (Some("0"), Some("''")));
    /// ```
    const SQL_ZERO: Option<&'static str> = None;

    /// Converts a column's value, or returns it back when it does not convert.
    ///
    /// ```no_run
    /// use linqrs::query::{FromValue, Value};
    ///
    /// assert_eq!(i32::from_value(Value::Int(7)), Ok(7));
    /// assert_eq!(bool::from_value(Value::Int(1)), Ok(true));
    /// assert_eq!(String::from_value(Value::Null), Err(Value::Null));
    /// ```
    fn from_value(value: Value) -> Result<Self, Value>;
}

macro_rules! impl_from_int {
    ($($ty:ty: $store:ident),*) => {
        $(
            impl FromValue for $ty {
                const SQL_TYPE: &'static str = "INTEGER";

                const STORE: StoreType = StoreType::$store;

                const SQL_ZERO: Option<&'static str> = Some("0");

                fn from_value(value: Value) -> Result<Self, Value> {
                    match value {
                        Value::Int(number) => <$ty>::try_from(number).map_err(|_| value),
                        Value::Bool(flag) => Ok(<$ty>::from(flag)),
                        other => Err(other),
                    }
                }
            }
        )*
    };
}

impl_from_int!(i8: Int16, i16: Int16, i32: Int32, i64: Int64, u8: Int16, u16: Int32, u32: Int64, u64: Int64, usize: Int64);

impl FromValue for f64 {
    const SQL_TYPE: &'static str = "REAL";

    const STORE: StoreType = StoreType::Float64;

    const SQL_ZERO: Option<&'static str> = Some("0.0");

    fn from_value(value: Value) -> Result<Self, Value> {
        match value {
            Value::Float(number) => Ok(number),
            // SQLite returns whole numbers of a REAL column, and integer sums, as integers.
            Value::Int(number) => Ok(number as f64),
            other => Err(other),
        }
    }
}

impl FromValue for f32 {
    const SQL_TYPE: &'static str = "REAL";

    const STORE: StoreType = StoreType::Float32;

    const SQL_ZERO: Option<&'static str> = Some("0.0");

    fn from_value(value: Value) -> Result<Self, Value> {
        f64::from_value(value).map(|number| number as f32)
    }
}

impl FromValue for bool {
    const SQL_TYPE: &'static str = "INTEGER";

    const STORE: StoreType = StoreType::Bool;

    const SQL_ZERO: Option<&'static str> = Some("0");

    fn from_value(value: Value) -> Result<Self, Value> {
        match value {
            Value::Bool(flag) => Ok(flag),
            // SQLite stores booleans as integers: any other than 0 is true, as
            // Microsoft.Data.Sqlite reads them.
            Value::Int(number) => Ok(number != 0),
            other => Err(other),
        }
    }
}

impl FromValue for String {
    const SQL_TYPE: &'static str = "TEXT";

    const STORE: StoreType = StoreType::Text;

    const SQL_ZERO: Option<&'static str> = Some("''");

    fn from_value(value: Value) -> Result<Self, Value> {
        match value {
            Value::Text(text) => Ok(text),
            other => Err(other),
        }
    }
}

impl FromValue for Vec<u8> {
    const SQL_TYPE: &'static str = "BLOB";

    const STORE: StoreType = StoreType::Blob;

    const SQL_ZERO: Option<&'static str> = Some("X''");

    fn from_value(value: Value) -> Result<Self, Value> {
        match value {
            Value::Blob(bytes) => Ok(bytes),
            other => Err(other),
        }
    }
}

impl FromValue for Value {
    fn from_value(value: Value) -> Result<Self, Value> {
        Ok(value)
    }
}

/// Rust types read from a result row: a column type, an `Option`, a tuple of them, or an
/// entity, for which `#[derive(Entity)]` implements it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be read from a row",
    note = "a column is read with `FromValue` and written with `SqlValue`, which `#[derive(DbEnum)]` implements for an enum",
    note = "an entity is read with `#[derive(Entity)]`"
)]
pub trait FromRow: Sized {
    /// The number of columns the type reads.
    const WIDTH: usize;

    /// How the value compares in a query, for a row of one column.
    #[doc(hidden)]
    const KIND: ValueKind = ValueKind::Plain;

    /// The SQLite type of the column, for a row of one column.
    #[doc(hidden)]
    const SQL_TYPE: &'static str = "";

    /// What the column holds, for a row of one column.
    #[doc(hidden)]
    const STORE: StoreType = StoreType::Unknown;

    /// The value for rows that exist in a new column, for a row of one column.
    #[doc(hidden)]
    const SQL_ZERO: Option<&'static str> = None;

    /// Whether the value can be `NULL`.
    #[doc(hidden)]
    const NULLABLE: bool = false;

    /// Reads [`WIDTH`](Self::WIDTH) columns from `row`.
    ///
    /// ```no_run
    /// use linqrs::query::{FromRow, RowReader, Value};
    ///
    /// let mut row = RowReader::new(vec![Value::Int(7), Value::Null]);
    /// let pair = <(i64, Option<String>)>::from_row(&mut row).unwrap();
    /// assert_eq!(pair, (7, None));
    /// ```
    fn from_row(row: &mut RowReader) -> Result<Self, QueryError>;

    /// Whether `row`, which starts with the columns of the value, has none: a row of an outer join
    /// without a match.
    #[doc(hidden)]
    fn is_missing(row: &[Value]) -> bool {
        row.get(..Self::WIDTH).is_some_and(|columns| columns.iter().all(|value| *value == Value::Null))
    }

    /// The value of an `_or_default` operator that found no row: `Some(None)` for an
    /// `Option`, otherwise `None`.
    #[doc(hidden)]
    fn missing() -> Option<Self> {
        None
    }

    /// Reads a row that an `_or_default` operator found, as `Some` even when all its columns
    /// are `NULL`.
    #[doc(hidden)]
    fn from_found_row(row: &mut RowReader) -> Result<Self, QueryError> {
        Self::from_row(row)
    }

    /// Adds the snapshots of the entities in the row, for a context that tracks them: one for
    /// an entity, one for each entity of a tuple, none for other values.
    #[doc(hidden)]
    fn snapshots(&self, out: &mut Vec<super::Snapshot>) {
        let _ = out;
    }
}

impl<T: FromValue> FromRow for T {
    const WIDTH: usize = 1;

    const KIND: ValueKind = <T as FromValue>::KIND;

    const SQL_TYPE: &'static str = <T as FromValue>::SQL_TYPE;

    const STORE: StoreType = <T as FromValue>::STORE;

    const SQL_ZERO: Option<&'static str> = <T as FromValue>::SQL_ZERO;

    fn from_row(row: &mut RowReader) -> Result<Self, QueryError> {
        row.read()
    }
}

/// `None` when every column of `T` is `NULL`, such as the inner side of a `left_join` with
/// no match.
impl<T: FromRow> FromRow for Option<T> {
    const WIDTH: usize = T::WIDTH;

    const KIND: ValueKind = T::KIND;

    const SQL_TYPE: &'static str = T::SQL_TYPE;

    const STORE: StoreType = T::STORE;

    const NULLABLE: bool = true;

    fn from_row(row: &mut RowReader) -> Result<Self, QueryError> {
        if T::is_missing(row.remaining()) {
            row.skip(T::WIDTH);
            Ok(None)
        } else {
            T::from_row(row).map(Some)
        }
    }

    fn missing() -> Option<Self> {
        Some(None)
    }

    fn from_found_row(row: &mut RowReader) -> Result<Self, QueryError> {
        T::from_row(row).map(Some)
    }

    fn snapshots(&self, out: &mut Vec<super::Snapshot>) {
        if let Some(value) = self {
            value.snapshots(out);
        }
    }
}

macro_rules! impl_tuple {
    ($($name:ident),+) => {
        impl<$($name: FromRow),+> FromRow for ($($name,)+) {
            const WIDTH: usize = 0 $(+ $name::WIDTH)+;

            fn from_row(row: &mut RowReader) -> Result<Self, QueryError> {
                Ok(($($name::from_row(row)?,)+))
            }

            #[allow(non_snake_case)]
            fn snapshots(&self, out: &mut Vec<super::Snapshot>) {
                let ($($name,)+) = self;
                $($name.snapshots(out);)+
            }
        }
    };
}

impl_tuple!(A);
impl_tuple!(A, B);
impl_tuple!(A, B, C);
impl_tuple!(A, B, C, D);
impl_tuple!(A, B, C, D, E);
impl_tuple!(A, B, C, D, E, F);
impl_tuple!(A, B, C, D, E, F, G);
impl_tuple!(A, B, C, D, E, F, G, H);

/// Reads every row as `T`.
#[cfg(feature = "sql")]
pub(crate) fn read_rows<T: FromRow>(rows: Vec<Vec<Value>>) -> Result<Vec<T>, QueryError> {
    rows.into_iter().map(|values| T::from_row(&mut RowReader::new(values))).collect()
}
