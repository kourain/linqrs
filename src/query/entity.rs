use super::navigation::{RelatedRows, RelatedVisitor, RelatedVisitorMut};
use super::required::Required;
use super::{ForeignKey, Index, QueryError, Queryable};

/// The table that records the applied migrations, like `__EFMigrationsHistory`. Databases hold
/// it under this name, so it must never change: `migrate` would find no history in them and run
/// every migration again.
pub(crate) const HISTORY_TABLE: &str = "__linqrs_migrations";

/// A struct mapped to a table. Implement it with `#[derive(Entity)]`.
pub trait Entity: Sized {
    /// The column handles that query closures receive.
    type Columns;

    /// The name of the table, after its schema and a dot if it has one: `sales.orders`. A dot that belongs to the name of
    /// the table or of the schema is doubled.
    const TABLE: &'static str;
    const COLUMNS: &'static [&'static str];

    /// The related entities that every entity has in a field without `Option`, which its queries join.
    #[doc(hidden)]
    const REQUIRED: &'static [Required] = &[];

    /// The column handles, qualified with the table's position in a join, or unqualified
    /// for `None`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// let columns = User::columns_in(Some(1));
    /// assert_eq!((columns.name.name(), columns.name.table()), ("name", Some(1)));
    /// ```
    fn columns_in(table: Option<u8>) -> Self::Columns;

    /// The unqualified column handles.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// let columns = User::columns();
    /// assert_eq!((columns.age.name(), columns.age.table()), ("age", None));
    /// ```
    fn columns() -> Self::Columns {
        Self::columns_in(None)
    }

    /// Starts a query over the entity's table.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// let sql = User::query().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users""#);
    /// ```
    fn query() -> Queryable<Self> {
        Queryable::new()
    }

    /// Puts the entities that an include read into the navigation at `position`.
    #[doc(hidden)]
    fn set_related(&mut self, position: usize, rows: RelatedRows<'_>) -> Result<(), QueryError> {
        let _ = (position, rows);
        Ok(())
    }

    /// Takes the related entities out of the navigations of `other`, a copy of the same entity from
    /// before, where they are still the ones that it refers to.
    #[doc(hidden)]
    fn take_related(&mut self, other: &mut Self) {
        let _ = other;
    }

    /// Shows `visitor` the entities that the navigations hold.
    #[doc(hidden)]
    fn visit_related<V: RelatedVisitor>(&self, visitor: &mut V) {
        let _ = visitor;
    }

    /// The same for a visitor that changes them.
    #[doc(hidden)]
    fn visit_related_mut<V: RelatedVisitorMut>(&mut self, visitor: &mut V) {
        let _ = visitor;
    }
}

/// What a query reads: one entity, or a tuple of them after a join. Query closures receive
/// its [`Columns`](QuerySource::Columns): the entity's column handles, or a tuple of them
/// such as `|(u, o)| u.id == o.user_id`.
pub trait QuerySource {
    type Columns;

    /// The number of tables, which is also the position of the next table joined.
    const TABLES: u8;

    /// The column handles. In a join, the tables take the positions from `first` on.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::query::QuerySource;
    ///
    /// let (users, orders) = <(User, Order)>::columns_at(None);
    /// assert_eq!((users.id.table(), orders.id.table()), (Some(0), Some(1)));
    /// ```
    fn columns_at(first: Option<u8>) -> Self::Columns;
}

impl<E: Entity> QuerySource for E {
    type Columns = E::Columns;

    const TABLES: u8 = 1;

    fn columns_at(first: Option<u8>) -> Self::Columns {
        E::columns_in(first)
    }
}

impl<A: QuerySource, B: QuerySource> QuerySource for (A, B) {
    type Columns = (A::Columns, B::Columns);

    const TABLES: u8 = A::TABLES + B::TABLES;

    fn columns_at(first: Option<u8>) -> Self::Columns {
        let first = first.unwrap_or(0);
        (A::columns_at(Some(first)), B::columns_at(Some(first + A::TABLES)))
    }
}

/// The values of an entity's columns and which of them form its key, for writing it with
/// `add`, `update` and `remove`. `#[derive(Entity)]` implements it.
pub trait EntityValues: Entity {
    /// The type of the key: the key field's type, a tuple of them for a key of several
    /// fields, or `()` for an entity without a key. `find` takes a value of it.
    type Key;

    /// The positions in [`COLUMNS`](Entity::COLUMNS) of the key columns: the fields marked
    /// `#[entity(key)]`, or else the field named `id`, or else the one named after the type,
    /// such as `user_id` for a `User`. Empty when the entity has no key, and then it cannot be
    /// found, updated or removed.
    const KEY: &'static [usize];

    /// The positions of the columns that the database generates when the value is `0`: an
    /// integer key that is the only key and no foreign key, as in Entity Framework. `add` leaves
    /// them out of the `INSERT` when they are `0`.
    const GENERATED: &'static [usize];

    /// Where the temporary keys of the entity begin, the numbers that stand for a generated key
    /// until the database has made it, or `0` when it has none. `#[derive(Entity)]` sets it for a
    /// generated key of 32 or 64 bits. An entity written by hand sets the one for the type of its
    /// key, since `save_changes` knows only these: `i64::MIN + 1000` for an `i64`,
    /// `i64::MAX - 1000` for a `u64`, `i32::MIN as i64 + 1000` for an `i32` and
    /// `u32::MAX as i64 - 1000` for a `u32`. They are as far from the keys of a database as those
    /// of Entity Framework.
    const TEMPORARY_KEY: i64 = 0;

    /// The positions of the columns that `update` and `remove` check against the value the
    /// entity was loaded with, so that a row another user changed meanwhile is not
    /// overwritten, like `[ConcurrencyCheck]`: the fields marked
    /// `#[entity(concurrency_token)]` and the [`ROW_VERSION`](Self::ROW_VERSION).
    const CONCURRENCY_TOKENS: &'static [usize] = &[];

    /// The position of the row version, the field marked `#[entity(row_version)]`: an
    /// integer the database increases with every update, like `[Timestamp]`.
    const ROW_VERSION: Option<usize> = None;

    /// The SQLite type of each column and whether it can be `NULL`, in the order of
    /// [`COLUMNS`](Entity::COLUMNS), for `ensure_created`: the
    /// [`SQL_TYPE`](super::FromValue::SQL_TYPE) of the field's type, or the type that
    /// `#[entity(sql_type = "...")]` sets, and nullable for an `Option`.
    const COLUMN_TYPES: &'static [(&'static str, bool)] = &[];

    /// Whether [`TABLE`](Entity::TABLE) is a view, from `#[entity(view = "...")]`, which `ensure_created` and
    /// `add_migration` do not create.
    #[doc(hidden)]
    const IS_VIEW: bool = false;

    /// What each column holds, in the order of [`COLUMNS`](Entity::COLUMNS), for databases with more types than SQLite.
    #[doc(hidden)]
    const COLUMN_STORES: &'static [super::row::ColumnStore] = &[];

    /// The [`SQL_ZERO`](super::FromValue::SQL_ZERO) of each column, in the order of
    /// [`COLUMNS`](Entity::COLUMNS), for `add_migration`.
    #[doc(hidden)]
    const COLUMN_ZEROS: &'static [Option<&'static str>] = &[];

    /// The indexes of the table, for `ensure_created`, like `[Index]`: those of
    /// `#[entity(index)]` and `#[entity(unique)]`.
    const INDEXES: &'static [Index] = &[];

    /// The foreign keys of the table, for `ensure_created`, like `[ForeignKey]`: those of
    /// `#[entity(foreign_key = ...)]`. `save_changes` writes a row after the one it refers to.
    const FOREIGN_KEYS: &'static [ForeignKey] = &[];

    /// The positions of the columns with a default: those of `#[entity(default = ...)]` and
    /// `#[entity(default_sql = "...")]`. `add` leaves such a column to the database when the field has the
    /// value that stands for "not set".
    #[doc(hidden)]
    const DEFAULTS: &'static [usize] = &[];

    /// The columns that the database calculates, with their SQL and whether it is stored, for
    /// `#[entity(computed = "...")]`. No change writes them.
    #[doc(hidden)]
    const COMPUTED: &'static [(usize, &'static str, bool)] = &[];

    /// The names and conditions of the `CHECK` constraints of the table.
    #[doc(hidden)]
    const CHECKS: &'static [(&'static str, &'static str)] = &[];

    /// The default of the column at `position`.
    #[doc(hidden)]
    fn column_default(position: usize) -> Option<super::ColumnDefault> {
        let _ = position;
        None
    }

    /// Whether `value` stands for "not set" in the column at `position`, one with a default.
    #[doc(hidden)]
    fn is_unset(position: usize, value: &super::Value) -> bool {
        let _ = (position, value);
        false
    }

    /// The `value` that the database made, as [`values`](Self::values) has it once it is in the field at
    /// `position`. Fails when that cannot hold it.
    #[doc(hidden)]
    fn read_made(position: usize, value: super::Value) -> Result<super::Value, super::QueryError> {
        let _ = position;
        Ok(value)
    }

    /// Writes `value`, which the database made, into the field at `position`.
    #[doc(hidden)]
    fn set_made(&mut self, position: usize, value: super::Value) {
        let _ = (position, value);
    }

    /// The tables between this entity and others that have no entity, for `#[entity(many_to_many)]`.
    #[cfg(feature = "dbctx")]
    #[doc(hidden)]
    const TABLES_BETWEEN: &'static [fn() -> super::TableSchema] = &[];

    /// For a row of such a table, the table of the entity to which it leads. An error is about that one.
    #[doc(hidden)]
    const LINKS_TO: Option<&'static str> = None;

    /// Whether such a row leads to the entity that `snapshot`, one of a row between, had.
    #[doc(hidden)]
    fn is_link_of(&self, snapshot: &super::Snapshot) -> bool {
        let _ = snapshot;
        true
    }

    /// The names of the fields in the order of [`COLUMNS`](Entity::COLUMNS), where a column has
    /// another name than its field.
    #[doc(hidden)]
    const FIELDS: &'static [&'static str] = Self::COLUMNS;

    /// The value of every column, in the order of [`COLUMNS`](Entity::COLUMNS).
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::EntityValues;
    ///
    /// let user = User { id: 7, name: "Eve".into(), age: 25, email: None };
    /// assert_eq!(user.values(), [Value::Int(7), Value::Text("Eve".into()), Value::Int(25), Value::Null]);
    /// assert_eq!(User::KEY, [0]);
    /// ```
    fn values(&self) -> Vec<super::Value>;

    /// Sets the generated key to `key`, the value the database chose for it. It does nothing
    /// for an entity without a [`GENERATED`](Self::GENERATED) key, or when `key` does not fit
    /// the key's type.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::EntityValues;
    ///
    /// let mut user = User { id: 0, name: "Eve".into(), age: 25, email: None };
    /// user.set_generated_key(6);
    /// assert_eq!(user.id, 6);
    /// ```
    fn set_generated_key(&mut self, key: i64) {
        let _ = key;
    }

    /// Sets the foreign key in the column at `position` to `key`, that of the row to which it
    /// refers. It does nothing for a column that is no foreign key, or when `key` does not fit the
    /// type of the field.
    ///
    /// ```ignore
    /// post.set_foreign_key(1, Value::Int(6));
    /// assert_eq!(post.blog_id, 6);
    /// ```
    fn set_foreign_key(&mut self, position: usize, key: super::Value) {
        let _ = (position, key);
    }

    /// Sets the row version to `version`, the value the database gave it. It does nothing for
    /// an entity without a [`ROW_VERSION`](Self::ROW_VERSION).
    ///
    /// ```ignore
    /// document.set_row_version(4);
    /// assert_eq!(document.version, 4);
    /// ```
    fn set_row_version(&mut self, version: i64) {
        let _ = version;
    }
}

/// The first temporary key of a type of `bits` bits, or `0` for one that is too small to have them.
/// They begin near the lowest number of a signed type and near the highest one of an unsigned type:
/// a program may give the outermost ones a meaning of their own.
pub const fn first_temporary_key(bits: u32, is_signed: bool) -> i64 {
    match (bits, is_signed) {
        (32, true) => i32::MIN as i64 + 1000,
        (32, false) => u32::MAX as i64 - 1000,
        (64, true) => i64::MIN + 1000,
        // No column can have a `u64` above `i64::MAX`.
        (64, false) => i64::MAX - 1000,
        _ => 0,
    }
}

/// Fails to compile for an entity without a key, which cannot be found, updated or removed.
pub(crate) const fn assert_key<E: EntityValues>() {
    assert!(!E::KEY.is_empty(), "the entity has no key: mark a field with `#[entity(key)]` or name it `id`");
}

/// A value that finds an entity by its key of type `K`, for `find`: a value of the key's type,
/// such as `7` or `"theme"`, or a tuple of them for a key of several fields.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a value of the key `{K}`",
    label = "expected a value of the key, `{K}`",
    note = "`find` takes a value of the key's type, or a tuple for a key of several fields; an entity whose key is `()` has no key to find by"
)]
pub trait KeyValue<K> {
    /// The values of the key's columns, in order.
    ///
    /// ```no_run
    /// use linqrs::query::{KeyValue, Value};
    ///
    /// assert_eq!(KeyValue::<i64>::key_values(&7i64), [Value::Int(7)]);
    /// assert_eq!(KeyValue::<(i64, String)>::key_values(&(7i64, "a")), [Value::Int(7), Value::Text("a".into())]);
    /// ```
    fn key_values(&self) -> Vec<super::Value>;
}

impl<K, V: super::SqlValue<K>> KeyValue<K> for V {
    fn key_values(&self) -> Vec<super::Value> {
        vec![self.to_value()]
    }
}

macro_rules! impl_key_tuple {
    ($($key:ident $value:ident $index:tt),+) => {
        impl<$($key, $value: super::SqlValue<$key>),+> KeyValue<($($key,)+)> for ($($value,)+) {
            fn key_values(&self) -> Vec<super::Value> {
                vec![$(self.$index.to_value()),+]
            }
        }
    };
}

impl_key_tuple!(K0 V0 0, K1 V1 1);
impl_key_tuple!(K0 V0 0, K1 V1 1, K2 V2 2);
impl_key_tuple!(K0 V0 0, K1 V1 1, K2 V2 2, K3 V3 3);
