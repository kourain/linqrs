//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, OnceLock};

use super::entity::assert_key;
use super::{Dialect, EntityValues, SqlQuery, Value};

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

    /// Updates the columns of `tracked` that changed since it was loaded, finding its row by
    /// the key and concurrency tokens it was loaded with, as Entity Framework updates a
    /// tracked entity. `None` when nothing changed. It does not compile for an entity without
    /// a key.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, Sqlite, Tracked};
    ///
    /// let mut eve = Tracked::new(User { id: 7, name: "Eve".into(), age: 26, email: None });
    /// assert!(Change::update_tracked(&eve).is_none());
    /// eve.age = 27;
    /// let change = Change::update_tracked(&eve).unwrap();
    /// assert_eq!(change.to_sql(&Sqlite).sql, r#"UPDATE "users" SET "age" = ? WHERE "id" = ?"#);
    /// ```
    pub fn update_tracked<E: EntityValues>(tracked: &Tracked<E>) -> Option<Self> {
        const { assert_key::<E>() };
        let changed = tracked.changed_positions();
        if changed.is_empty() {
            return None;
        }
        Some(Self::update_columns::<E>(&tracked.original, &tracked.entity.values(), &changed))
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

    /// Deletes the row `tracked` was loaded from, by its original key and concurrency
    /// tokens. It does not compile for an entity without a key.
    ///
    /// ```ignore
    /// let change = Change::delete_tracked(&tracked_user);
    /// ```
    pub fn delete_tracked<E: EntityValues>(tracked: &Tracked<E>) -> Self {
        const { assert_key::<E>() };
        Self::delete_row::<E>(&tracked.original)
    }

    fn delete_row<E: EntityValues>(original: &[Value]) -> Self {
        Change {
            kind: Kind::Delete,
            table: E::TABLE,
            columns: Vec::new(),
            increment: None,
            conditions: Self::conditions::<E>(original),
            returning: None,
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

    /// Writes the new row version into `entity`, a plain or a [`Tracked`] one, so that it can
    /// be updated again. It returns whether there was a version to write.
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

/// An entity with the values it was loaded with, as the change tracker of Entity Framework
/// keeps them. It dereferences to the entity, so its fields are changed as usual; `update`
/// then writes only the columns that changed, and `update` and `remove` find the row by the
/// key and concurrency tokens it was loaded with.
///
/// ```ignore
/// let mut user = Tracked::new(db.user.find_async(7).await?.unwrap());
/// user.age += 1;
/// db.user.update(&user);              // UPDATE "users" SET "age" = ? WHERE "id" = ?
/// db.save_changes_async().await?;
/// user.accept_changes();
/// ```
#[derive(Clone)]
pub struct Tracked<E> {
    entity: E,
    original: Vec<Value>,
}

impl<E: EntityValues> Tracked<E> {
    /// Starts tracking `entity`: its current values become the original ones.
    ///
    /// ```ignore
    /// let user = Tracked::new(loaded_user);
    /// assert!(!user.is_modified());
    /// ```
    pub fn new(entity: E) -> Self {
        let original = entity.values();
        Tracked { entity, original }
    }

    fn changed_positions(&self) -> Vec<usize> {
        self.entity
            .values()
            .iter()
            .zip(&self.original)
            .enumerate()
            .filter(|(_, (current, original))| current != original)
            .map(|(position, _)| position)
            .collect()
    }

    /// The columns whose value changed since the entity was loaded, like the modified
    /// properties of an `EntityEntry`.
    ///
    /// ```ignore
    /// user.age += 1;
    /// assert_eq!(user.modified_columns(), ["age"]);
    /// ```
    pub fn modified_columns(&self) -> Vec<&'static str> {
        self.changed_positions().into_iter().map(|position| E::COLUMNS[position]).collect()
    }

    /// Whether a column changed since the entity was loaded.
    ///
    /// ```ignore
    /// user.age += 1;
    /// assert!(user.is_modified());
    /// ```
    pub fn is_modified(&self) -> bool {
        !self.changed_positions().is_empty()
    }

    /// The values the entity was loaded with, in the order of its columns.
    ///
    /// ```ignore
    /// let original_age = &user.original_values()[2];
    /// ```
    pub fn original_values(&self) -> &[Value] {
        &self.original
    }

    /// Makes the current values the original ones, as `AcceptAllChanges` does after
    /// `SaveChanges`. Call it once the update is saved.
    ///
    /// ```ignore
    /// db.save_changes()?;
    /// user.accept_changes();
    /// assert!(!user.is_modified());
    /// ```
    pub fn accept_changes(&mut self) {
        self.original = self.entity.values();
    }

    /// The entity, no longer tracked.
    ///
    /// ```ignore
    /// let user: User = tracked.into_inner();
    /// ```
    pub fn into_inner(self) -> E {
        self.entity
    }
}

impl<E: EntityValues> From<E> for Tracked<E> {
    fn from(entity: E) -> Self {
        Tracked::new(entity)
    }
}

impl<E> Deref for Tracked<E> {
    type Target = E;

    fn deref(&self) -> &E {
        &self.entity
    }
}

impl<E> DerefMut for Tracked<E> {
    fn deref_mut(&mut self) -> &mut E {
        &mut self.entity
    }
}

impl<E: fmt::Debug> fmt::Debug for Tracked<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tracked").field("entity", &self.entity).field("original", &self.original).finish()
    }
}

/// An entity that `update` and `remove` take: the entity itself, which updates every column,
/// or a [`Tracked`] one, which updates the columns that changed and finds its row by the values
/// it was loaded with.
pub trait EntityChange<E: EntityValues> {
    /// The update of the entity, or `None` when there is nothing to write.
    ///
    /// ```ignore
    /// let change = user.update_change();
    /// ```
    fn update_change(&self) -> Option<Change>;

    /// The delete of the entity's row.
    ///
    /// ```ignore
    /// let change = user.delete_change();
    /// ```
    fn delete_change(&self) -> Change;
}

impl<E: EntityValues> EntityChange<E> for E {
    fn update_change(&self) -> Option<Change> {
        Some(Change::update(self))
    }

    fn delete_change(&self) -> Change {
        Change::delete(self)
    }
}

impl<E: EntityValues> EntityChange<E> for Tracked<E> {
    fn update_change(&self) -> Option<Change> {
        Change::update_tracked(self)
    }

    fn delete_change(&self) -> Change {
        Change::delete_tracked(self)
    }
}
