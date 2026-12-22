//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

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
    /// The columns written: all but the generated ones for an insert, all but the key for an
    /// update, none for a delete.
    columns: Vec<(&'static str, Value)>,
    /// The key that finds the row of an update or delete.
    key: Vec<(&'static str, Value)>,
    /// The generated key column that an insert reads back with `RETURNING`, and where it
    /// puts the value once `save_changes` commits.
    returning: Option<(&'static str, KeySlot)>,
}

/// Where `save_changes` puts the key the database generated for an insert. Clones of the
/// change share it, so the key reaches the [`Added`] that `add` returned.
pub(crate) type KeySlot = Arc<OnceLock<i64>>;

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
            key: change.returning.as_ref().map(|(_, slot)| Arc::clone(slot)),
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

/// Fails to compile for an entity without a key, which cannot be found to update or delete.
const fn assert_key<E: EntityValues>() {
    assert!(!E::KEY.is_empty(), "the entity has no key: mark a field with `#[entity(key)]` or name it `id`");
}

impl Change {
    /// Inserts `entity`, like `Add`. A generated key that is `0` is left out, so that the
    /// database chooses it.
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
            key: Vec::new(),
            returning: match E::GENERATED {
                [position] => Some((E::COLUMNS[*position], KeySlot::default())),
                _ => None,
            },
        }
    }

    /// Updates every column of the row with `entity`'s key, like `Update`. It does not
    /// compile for an entity without a key.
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
        let (key, columns) = Self::split_key::<E>(entity);
        Change {
            kind: Kind::Update,
            table: E::TABLE,
            // An entity made only of its key has nothing else to set: setting the key to
            // itself still checks that the row exists.
            columns: if columns.is_empty() { key.clone() } else { columns },
            key,
            returning: None,
        }
    }

    /// Deletes the row with `entity`'s key, like `Remove`. It does not compile for an entity
    /// without a key.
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
        let (key, _) = Self::split_key::<E>(entity);
        Change {
            kind: Kind::Delete,
            table: E::TABLE,
            columns: Vec::new(),
            key,
            returning: None,
        }
    }


    /// The key columns and the other columns of `entity`, with their values.
    #[allow(clippy::type_complexity)]
    fn split_key<E: EntityValues>(entity: &E) -> (Vec<(&'static str, Value)>, Vec<(&'static str, Value)>) {
        E::COLUMNS.iter().copied().zip(entity.values()).enumerate().fold((Vec::new(), Vec::new()), |(mut key, mut other), (position, column)| {
            if E::KEY.contains(&position) {
                key.push(column);
            } else {
                other.push(column);
            }
            (key, other)
        })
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

    /// Where an insert puts the key it reads back with `RETURNING`, for an entity whose key
    /// the database generates.
    pub(crate) fn key_slot(&self) -> Option<&KeySlot> {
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
                let set: Vec<String> = self.columns.iter().map(|(name, value)| format!("{} = {}", dialect.quote_identifier(name), bind(value))).collect();
                let key = self.key_condition(dialect, &mut bind);
                format!("UPDATE {table} SET {} WHERE {key}", set.join(", "))
            }
            Kind::Delete => {
                let key = self.key_condition(dialect, &mut bind);
                format!("DELETE FROM {table} WHERE {key}")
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

    fn key_condition<D: Dialect + ?Sized>(&self, dialect: &D, bind: &mut impl FnMut(&Value) -> String) -> String {
        let conditions: Vec<String> = self.key.iter().map(|(name, value)| format!("{} = {}", dialect.quote_identifier(name), bind(value))).collect();
        conditions.join(" AND ")
    }
}
