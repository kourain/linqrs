//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use super::entity::assert_key;
use super::order::Ties;
use super::tracker::{KnownRow, RowId};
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
    /// The row the change writes, for the change tracker: `None` for an entity without a key.
    row: Option<RowId>,
    /// What is known of the row once the change is written, `None` for a delete.
    after: Option<KnownRow>,
    /// The position of the key that an insert leaves to the database.
    generated: Option<usize>,
    /// What ties the change to others of the same save.
    ties: Option<Arc<Ties>>,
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
        let values = entity.values();
        let generated = |position: usize| E::GENERATED.contains(&position) && values[position] == Value::Int(0);
        Change {
            kind: Kind::Insert,
            table: E::TABLE,
            columns: (0..E::COLUMNS.len())
                .filter(|&position| !generated(position))
                .map(|position| (E::COLUMNS[position], values[position].clone()))
                .collect(),
            increment: None,
            conditions: Vec::new(),
            returning: E::GENERATED.first().map(|&position| (E::COLUMNS[position], KeySlot::default())),
            row: RowId::of::<E>(&values),
            generated: E::GENERATED.first().copied().filter(|&position| generated(position)),
            ties: Ties::of::<E>(None, Some(&values), |_| true),
            after: Some(KnownRow::new(values, E::ROW_VERSION)),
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
        let written: Vec<usize> = (0..E::COLUMNS.len()).filter(|&position| is_written::<E>(position)).collect();
        Self::update_columns::<E>(&KnownRow::new(values.clone(), E::ROW_VERSION), values, &written)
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
        assert_eq!(original.len(), E::COLUMNS.len(), "the original values must be one for each column of the entity");
        Self::update_known::<E>(&KnownRow::new(original.to_vec(), E::ROW_VERSION), entity.values())
    }

    /// Updates the columns of an entity with `values` that differ from what is known of its row,
    /// or that are not certain. `None` when there are none.
    pub(crate) fn update_known<E: EntityValues>(known: &KnownRow, values: Vec<Value>) -> Option<Self> {
        const { assert_key::<E>() };
        let changed: Vec<usize> = (0..E::COLUMNS.len())
            .filter(|&position| is_written::<E>(position) && (values[position] != known.values[position] || known.uncertain.contains(&position)))
            .collect();
        (!changed.is_empty()).then(|| Self::update_columns::<E>(known, values, &changed))
    }

    /// The update of the `written` columns to `values`, for the row whose key and concurrency
    /// tokens are those of `known`.
    fn update_columns<E: EntityValues>(known: &KnownRow, mut values: Vec<Value>, written: &[usize]) -> Self {
        let ties = Ties::of::<E>(Some(&known.values), Some(&values), |position| written.contains(&position));
        let mut columns: Vec<(&'static str, Value)> = written.iter().map(|&position| (E::COLUMNS[position], values[position].clone())).collect();
        let row_version = E::ROW_VERSION.map(|position| E::COLUMNS[position]);
        // An entity made only of its key has nothing else to set: setting the key to itself
        // still checks that the row exists.
        if columns.is_empty() && row_version.is_none() {
            columns = E::KEY.iter().map(|&position| (E::COLUMNS[position], known.values[position].clone())).collect();
        }
        // The update finds the row by its version and increases it by one, so the new version is
        // known before the update runs.
        let mut versions = known.versions;
        if let Some(position) = E::ROW_VERSION
            && let Value::Int(version) = known.values[position]
        {
            let version = version.saturating_add(1);
            values[position] = Value::Int(version);
            versions = versions.map(|(first, last)| (first, last.max(version)));
        }
        Change {
            kind: Kind::Update,
            table: E::TABLE,
            columns,
            increment: row_version,
            conditions: conditions::<E>(&known.values),
            returning: row_version.map(|column| (column, KeySlot::default())),
            row: RowId::of::<E>(&values),
            after: Some(KnownRow {
                values: values.into(),
                uncertain: Vec::new(),
                versions,
            }),
            generated: None,
            ties,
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
        Self::delete_from::<E>(&entity.values())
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
        assert_eq!(original.len(), E::COLUMNS.len(), "the original values must be one for each column of the entity");
        Change {
            kind: Kind::Delete,
            table: E::TABLE,
            columns: Vec::new(),
            increment: None,
            conditions: conditions::<E>(original),
            returning: None,
            row: RowId::of::<E>(original),
            after: None,
            generated: None,
            ties: Ties::of::<E>(Some(original), None, |_| true),
        }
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

    pub(crate) fn is_insert(&self) -> bool {
        self.kind == Kind::Insert
    }

    pub(crate) fn is_delete(&self) -> bool {
        self.kind == Kind::Delete
    }

    pub(crate) fn ties(&self) -> Option<&Ties> {
        self.ties.as_deref()
    }

    /// Whether the change writes `row`.
    pub(crate) fn writes(&self, row: &RowId) -> bool {
        self.known_row() == Some(row)
    }

    /// The row the change writes, unless it is an insert whose key the database generates: no one
    /// knows that row yet.
    pub(crate) fn known_row(&self) -> Option<&RowId> {
        self.row.as_ref().filter(|_| self.generated.is_none())
    }

    /// The row the change writes, for the change tracker. `None` for an entity without a key,
    /// and for an insert until the database has generated its key.
    pub(crate) fn row(&self) -> Option<RowId> {
        let row = self.row.clone()?;
        match self.generated {
            Some(position) => Some(row.with_key(position, self.generated_key()?)),
            None => Some(row),
        }
    }

    /// What is known of the row once the change is written, when `known` was known of it:
    /// `None` for a deleted row. Columns that were not certain stay so unless the change writes
    /// them.
    pub(crate) fn after(&self, known: Option<&KnownRow>) -> Option<KnownRow> {
        let mut after = self.after.clone()?;
        if let Some((position, key)) = self.generated.zip(self.generated_key()) {
            let mut values = after.values.to_vec();
            values[position] = Value::Int(key);
            after.values = values.into();
        }
        if let (Kind::Update, Some(row), Some(known)) = (self.kind, &self.row, known) {
            let is_written = |position: usize| self.columns.iter().any(|(name, _)| *name == row.column(position));
            after.uncertain = known.uncertain.iter().copied().filter(|&position| !is_written(position)).collect();
        }
        Some(after)
    }

    /// The key the database generated for an insert, once it did.
    fn generated_key(&self) -> Option<i64> {
        self.returning_slot()?.get().copied()
    }

    /// The new row version, for an update of an entity with one.
    pub(crate) fn version_slot(&self) -> Option<&KeySlot> {
        self.returning_slot().filter(|_| self.kind == Kind::Update)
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

/// Whether an update of an entity writes the column at `position`: any but the key, which finds
/// the row, and the row version, which the database increases.
fn is_written<E: EntityValues>(position: usize) -> bool {
    Some(position) != E::ROW_VERSION && !E::KEY.contains(&position)
}

/// The key, then the concurrency tokens, with their `original` values.
fn conditions<E: EntityValues>(original: &[Value]) -> Vec<(&'static str, Value)> {
    let tokens = E::CONCURRENCY_TOKENS.iter().filter(|position| !E::KEY.contains(position));
    E::KEY.iter().chain(tokens).map(|&position| (E::COLUMNS[position], original[position].clone())).collect()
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
            version: change.and_then(Change::version_slot).cloned(),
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
