//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use super::entity::assert_key;
use super::{Dialect, EntityValues, Snapshot, SqlQuery, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Insert,
    Update,
    Delete,
}

/// An insert, update or delete of one entity, waiting for `save_changes`.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    kind: Kind,
    table: &'static str,
    /// The columns written: all but the generated ones for an insert, the changed ones for an
    /// update, none for a delete.
    columns: Vec<(&'static str, Value)>,
    /// The row version an update increases by one.
    increment: Option<&'static str>,
    /// The columns that find the row of an update or delete, with the values they must have:
    /// the key, then the concurrency tokens.
    conditions: Vec<(&'static str, Value)>,
    /// The column the statement reads back with `RETURNING`, the generated key of an insert or
    /// the new row version of an update, and where it puts the value once `save_changes`
    /// commits.
    returning: Option<(&'static str, KeySlot)>,
    /// The row as it is once the change is saved, for the change tracker.
    saved: Option<SavedRow>,
}

/// A row as a saved change leaves it, for the change tracker: the values written, the positions of
/// the key, and those of the values the database generated.
#[derive(Debug, Clone, PartialEq)]
struct SavedRow {
    table: &'static str,
    values: Vec<Value>,
    key: &'static [usize],
    /// The position the returned value goes to: the generated key or the row version.
    returned: Option<usize>,
    deleted: bool,
}

/// What the change tracker does with a saved change.
pub(crate) enum AfterSave {
    /// Track the row with these values.
    Track(Snapshot),
    /// Stop tracking the row of a delete.
    Forget { table: &'static str, key: Vec<Value> },
}

/// Where `save_changes` puts a value the database generated: the key of an insert or the row
/// version of an update. Clones of the change share it, so the value reaches the [`Added`] or
/// [`Updated`] that the table returned.
pub(crate) type KeySlot = Arc<OnceLock<i64>>;

impl Change {
    /// Inserts `entity`, like `Add`. A generated key that is `0` is left out, so that the
    /// database chooses it, and the insert reads it back with `RETURNING`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, Sqlite};
    ///
    /// let change = Change::insert(&User { id: 0, name: "Eve".into(), age: 25, email: None });
    /// assert_eq!(change.to_sql(&Sqlite).sql, r#"INSERT INTO "users" ("name", "age", "email") VALUES (?, ?, ?) RETURNING "id""#);
    /// ```
    pub fn insert<E: EntityValues>(entity: &E) -> Self {
        let columns = E::COLUMNS
            .iter()
            .copied()
            .zip(entity.values())
            .enumerate()
            .filter(|(position, (_, value))| !(E::GENERATED.contains(position) && *value == Value::Int(0)))
            .map(|(_, column)| column)
            .collect();
        Change {
            kind: Kind::Insert,
            table: E::TABLE,
            columns,
            increment: None,
            conditions: Vec::new(),
            returning: match E::GENERATED {
                [position] => Some((E::COLUMNS[*position], KeySlot::default())),
                _ => None,
            },
            saved: Some(SavedRow {
                table: E::TABLE,
                values: entity.values(),
                key: E::KEY,
                returned: E::GENERATED.first().copied(),
                deleted: false,
            }),
        }
    }

    /// Updates every column of the row with `entity`'s key, like `Update`. A concurrency
    /// token must still have the entity's value, and a row version is increased and read
    /// back. It does not compile for an entity without a key.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, Sqlite};
    ///
    /// let change = Change::update(&User { id: 7, name: "Eve".into(), age: 26, email: None });
    /// assert_eq!(change.to_sql(&Sqlite).sql, r#"UPDATE "users" SET "name" = ?, "age" = ?, "email" = ? WHERE "id" = ?"#);
    /// ```
    pub fn update<E: EntityValues>(entity: &E) -> Self {
        const { assert_key::<E>() };
        let values = entity.values();
        let changed: Vec<usize> = (0..E::COLUMNS.len()).filter(|position| !E::KEY.contains(position)).collect();
        Self::update_columns::<E>(&values, &values, &changed)
    }

    /// Updates the columns of `entity` whose value differs from `original`, the values it
    /// had when it was loaded, finding its row by the original key and concurrency tokens, as
    /// Entity Framework updates a tracked entity. `None` when nothing changed. Tables call it
    /// with the values their context tracks. It does not compile for an entity without a key.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, EntityValues, Sqlite};
    ///
    /// let mut eve = User { id: 7, name: "Eve".into(), age: 26, email: None };
    /// let original = eve.values();
    /// assert!(Change::update_from(&original, &eve).is_none());
    /// eve.age = 27;
    /// let change = Change::update_from(&original, &eve).unwrap();
    /// assert_eq!(change.to_sql(&Sqlite).sql, r#"UPDATE "users" SET "age" = ? WHERE "id" = ?"#);
    /// ```
    pub fn update_from<E: EntityValues>(original: &[Value], entity: &E) -> Option<Self> {
        const { assert_key::<E>() };
        let current = entity.values();
        let changed: Vec<usize> = (0..E::COLUMNS.len()).filter(|&position| original.get(position) != current.get(position)).collect();
        if changed.is_empty() {
            return None;
        }
        Some(Self::update_columns::<E>(original, &current, &changed))
    }

    /// The update of the `changed` columns to their `current` values, for the row whose key
    /// and concurrency tokens have their `original` values.
    fn update_columns<E: EntityValues>(original: &[Value], current: &[Value], changed: &[usize]) -> Self {
        let mut columns: Vec<(&'static str, Value)> = changed
            .iter()
            .filter(|position| Some(**position) != E::ROW_VERSION && !E::KEY.contains(position))
            .map(|&position| (E::COLUMNS[position], current[position].clone()))
            .collect();
        let row_version = E::ROW_VERSION.map(|position| E::COLUMNS[position]);
        // An entity made only of its key has nothing else to set: setting the key to itself
        // still checks that the row exists.
        if columns.is_empty() && row_version.is_none() {
            columns = E::KEY.iter().map(|&position| (E::COLUMNS[position], original[position].clone())).collect();
        }
        Change {
            kind: Kind::Update,
            table: E::TABLE,
            columns,
            increment: row_version,
            conditions: Self::conditions::<E>(original),
            returning: row_version.map(|column| (column, KeySlot::default())),
            saved: Some(SavedRow {
                table: E::TABLE,
                values: current.to_vec(),
                key: E::KEY,
                returned: E::ROW_VERSION,
                deleted: false,
            }),
        }
    }

    /// Deletes the row with `entity`'s key, like `Remove`. A concurrency token must still
    /// have the entity's value. It does not compile for an entity without a key.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, Sqlite};
    ///
    /// let change = Change::delete(&User { id: 7, name: "Eve".into(), age: 26, email: None });
    /// assert_eq!(change.to_sql(&Sqlite).sql, r#"DELETE FROM "users" WHERE "id" = ?"#);
    /// ```
    pub fn delete<E: EntityValues>(entity: &E) -> Self {
        const { assert_key::<E>() };
        Self::delete_row::<E>(&entity.values())
    }

    /// Deletes the row of an entity that had the `original` values when it was loaded, by
    /// its original key and concurrency tokens. Tables call it with the values their context
    /// tracks. It does not compile for an entity without a key.
    ///
    /// ```ignore
    /// let change = Change::delete_from::<User>(&original);
    /// ```
    pub fn delete_from<E: EntityValues>(original: &[Value]) -> Self {
        const { assert_key::<E>() };
        Self::delete_row::<E>(original)
    }

    fn delete_row<E: EntityValues>(original: &[Value]) -> Self {
        Change {
            kind: Kind::Delete,
            table: E::TABLE,
            columns: Vec::new(),
            increment: None,
            conditions: Self::conditions::<E>(original),
            returning: None,
            saved: Some(SavedRow {
                table: E::TABLE,
                values: original.to_vec(),
                key: E::KEY,
                returned: None,
                deleted: true,
            }),
        }
    }

    /// The key, then the concurrency tokens, with their `original` values.
    fn conditions<E: EntityValues>(original: &[Value]) -> Vec<(&'static str, Value)> {
        E::KEY
            .iter()
            .chain(E::CONCURRENCY_TOKENS.iter().filter(|position| !E::KEY.contains(position)))
            .map(|&position| (E::COLUMNS[position], original[position].clone()))
            .collect()
    }

    /// The table the change writes to.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::Change;
    ///
    /// assert_eq!(Change::delete(&User { id: 7, name: "Eve".into(), age: 26, email: None }).table(), "users");
    /// ```
    pub fn table(&self) -> &'static str {
        self.table
    }

    /// Whether the change must find its row: an update or delete that changes no row fails,
    /// as `DbUpdateConcurrencyException` does in Entity Framework.
    pub(crate) fn needs_row(&self) -> bool {
        self.kind != Kind::Insert
    }

    /// What the change tracker does once the change is saved: track the row with the values
    /// written, completed with the key or row version the database returned, or forget the
    /// row of a delete. `None` for an entity without a key, which is not tracked.
    pub(crate) fn after_save(&self) -> Option<AfterSave> {
        let saved = self.saved.as_ref().filter(|saved| !saved.key.is_empty())?;
        let mut values = saved.values.clone();
        if let (Some(position), Some(returned)) = (saved.returned, self.returning_slot().and_then(|slot| slot.get())) {
            values[position] = Value::Int(*returned);
        }
        let key = saved.key.iter().map(|&position| values[position].clone()).collect();
        Some(if saved.deleted {
            AfterSave::Forget { table: saved.table, key }
        } else {
            AfterSave::Track(Snapshot { table: saved.table, key, values })
        })
    }

    /// Where the statement puts the value it reads back with `RETURNING`: the generated key
    /// of an insert, or the new row version of an update.
    pub(crate) fn returning_slot(&self) -> Option<&KeySlot> {
        self.returning.as_ref().map(|(_, slot)| slot)
    }

    /// Renders the change as SQL for `dialect`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, Postgres};
    ///
    /// let sql = Change::update(&User { id: 7, name: "Eve".into(), age: 26, email: None }).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"UPDATE "users" SET "name" = $1, "age" = $2, "email" = $3 WHERE "id" = $4"#);
    /// assert_eq!(sql.params, [Value::Text("Eve".into()), Value::Int(26), Value::Null, Value::Int(7)]);
    /// ```
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        let table = dialect.quote_identifier(self.table);
        let mut params = Vec::new();
        let mut bind = |value: &Value| {
            params.push(value.clone());
            dialect.placeholder(params.len())
        };
        let mut sql = match self.kind {
            Kind::Insert if self.columns.is_empty() => format!("INSERT INTO {table} DEFAULT VALUES"),
            Kind::Insert => {
                let names: Vec<String> = self.columns.iter().map(|(name, _)| dialect.quote_identifier(name)).collect();
                let values: Vec<String> = self.columns.iter().map(|(_, value)| bind(value)).collect();
                format!("INSERT INTO {table} ({}) VALUES ({})", names.join(", "), values.join(", "))
            }
            Kind::Update => {
                let mut set: Vec<String> = self.columns.iter().map(|(name, value)| format!("{} = {}", dialect.quote_identifier(name), bind(value))).collect();
                if let Some(column) = self.increment {
                    let column = dialect.quote_identifier(column);
                    set.push(format!("{column} = {column} + 1"));
                }
                let conditions = self.render_conditions(dialect, &mut bind);
                format!("UPDATE {table} SET {} WHERE {conditions}", set.join(", "))
            }
            Kind::Delete => {
                let conditions = self.render_conditions(dialect, &mut bind);
                format!("DELETE FROM {table} WHERE {conditions}")
            }
        };
        if let Some((column, _)) = &self.returning
            && dialect.supports_returning()
        {
            sql.push_str(" RETURNING ");
            sql.push_str(&dialect.quote_identifier(column));
        }
        SqlQuery { sql, params }
    }

    /// `"column" = ?` for each condition, or `"column" IS NULL` for a `NULL` token.
    fn render_conditions<D: Dialect + ?Sized>(&self, dialect: &D, bind: &mut impl FnMut(&Value) -> String) -> String {
        let conditions: Vec<String> = self
            .conditions
            .iter()
            .map(|(name, value)| match value {
                Value::Null => format!("{} IS NULL", dialect.quote_identifier(name)),
                value => format!("{} = {}", dialect.quote_identifier(name), bind(value)),
            })
            .collect();
        conditions.join(" AND ")
    }
}

/// An entity that `add` queued. Once `save_changes` committed it, it holds the key the
/// database generated, the key Entity Framework sets on an added entity.
///
/// ```ignore
/// let mut finn = User { id: 0, name: "Finn".into(), age: 30, email: None };
/// let added = db.user.add(&finn);
/// assert_eq!(added.key(), None);
/// conn.save_changes_async().await?;
/// added.assign_key(&mut finn);
/// assert_eq!(Some(finn.id), added.key());
/// ```
pub struct Added<E> {
    key: Option<KeySlot>,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Added<E> {
    pub(crate) fn new(change: &Change) -> Self {
        Added {
            key: change.returning_slot().cloned(),
            _entity: PhantomData,
        }
    }
}

impl<E: EntityValues> Added<E> {
    /// The key the database generated, once `save_changes` committed the entity. `None`
    /// before that, and for an entity whose key is not generated.
    ///
    /// ```ignore
    /// let added = db.user.add(&finn);
    /// conn.save_changes()?;
    /// let id = added.key().expect("users have a generated key");
    /// ```
    pub fn key(&self) -> Option<i64> {
        self.key.as_ref().and_then(|slot| slot.get().copied())
    }

    /// Writes the generated key into `entity`, as Entity Framework does after `SaveChanges`.
    /// It returns whether there was a key to write.
    ///
    /// ```ignore
    /// let added = db.user.add(&finn);
    /// conn.save_changes()?;
    /// assert!(added.assign_key(&mut finn));
    /// ```
    pub fn assign_key(&self, entity: &mut E) -> bool {
        match self.key() {
            Some(key) => {
                entity.set_generated_key(key);
                true
            }
            None => false,
        }
    }
}

impl<E> fmt::Debug for Added<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Added").field("key", &self.key.as_ref().and_then(|slot| slot.get())).finish()
    }
}

/// An entity that `update` queued. Once `save_changes` committed it, it holds the new row
/// version the database gave it, the value Entity Framework sets on an updated entity with a
/// `[Timestamp]`.
///
/// ```ignore
/// let updated = db.document.update(&document);
/// conn.save_changes()?;
/// updated.assign_row_version(&mut document);
/// ```
pub struct Updated<E> {
    version: Option<KeySlot>,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Updated<E> {
    pub(crate) fn new(change: Option<&Change>) -> Self {
        Updated {
            version: change.and_then(Change::returning_slot).cloned(),
            _entity: PhantomData,
        }
    }
}

impl<E: EntityValues> Updated<E> {
    /// The new row version, once `save_changes` committed the update. `None` before that, for
    /// an entity without a row version, and for a tracked entity that had not changed.
    ///
    /// ```ignore
    /// let updated = db.document.update(&document);
    /// conn.save_changes()?;
    /// assert_eq!(updated.row_version(), Some(document.version + 1));
    /// ```
    pub fn row_version(&self) -> Option<i64> {
        self.version.as_ref().and_then(|slot| slot.get().copied())
    }

    /// Writes the new row version into `entity`. A context that tracks the entity already
    /// checks the new version on the next update, so this only keeps `entity` itself up to
    /// date. It returns whether there was a version to write.
    ///
    /// ```ignore
    /// conn.save_changes()?;
    /// updated.assign_row_version(&mut document);
    /// ```
    pub fn assign_row_version(&self, entity: &mut E) -> bool {
        match self.row_version() {
            Some(version) => {
                entity.set_row_version(version);
                true
            }
            None => false,
        }
    }
}

impl<E> fmt::Debug for Updated<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Updated").field("row_version", &self.version.as_ref().and_then(|slot| slot.get())).finish()
    }
}
