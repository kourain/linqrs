//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code, unused_imports))]

use std::fmt;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, OnceLock};

use super::entity::assert_key;
use super::order::Ties;
use super::temporary::{self, Reference};
use super::tracker::{KnownRow, RowId};
use super::{Dialect, EntityValues, SqlQuery, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Insert,
    Update,
    Delete,
}

/// An insert, update or delete of one entity, waiting for `save_changes`.
#[derive(Debug, Clone)]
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
    /// The key that an insert leaves to the database.
    generated: Option<GeneratedKey>,
    /// The temporary keys of other changes that this one has, or numbers that look like them.
    references: Vec<Reference>,
    /// What ties the change to others of the same save.
    ties: Option<Arc<Ties>>,
}

/// Two changes are equal when they write the same.
impl PartialEq for Change {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.table == other.table
            && self.columns == other.columns
            && self.increment == other.increment
            && self.conditions == other.conditions
            && self.returning.as_ref().map(|(column, _)| column) == other.returning.as_ref().map(|(column, _)| column)
    }
}

/// The key of an insert that the database generates.
#[derive(Debug, Clone, Copy)]
struct GeneratedKey {
    /// The position of its column.
    position: usize,
    /// The number that stands for it until a save has written the row.
    temporary: i64,
}

/// Where `save_changes` puts a value the database generated: the key of an insert or the row
/// version of an update. Clones of the change share it, so the value reaches the [`Added`] or
/// [`Updated`] that the table returned.
pub(crate) type KeySlot = Arc<Slot>;

#[derive(Debug, Default)]
pub(crate) struct Slot {
    value: OnceLock<i64>,
    /// Whether the caller asked for the temporary key, so that entities may have it.
    is_shared: AtomicBool,
}

impl Slot {
    /// The value, once a save has committed it.
    pub(crate) fn get(&self) -> Option<i64> {
        self.value.get().copied()
    }

    /// Sets the value, the first time.
    pub(crate) fn set(&self, value: i64) {
        let _ = self.value.set(value);
    }

    pub(crate) fn is_shared(&self) -> bool {
        self.is_shared.load(Ordering::Relaxed)
    }

    /// Records that entities may have the temporary key. Returns the real one when there is one
    /// already, which they get instead.
    fn share(&self) -> Option<i64> {
        self.is_shared.store(true, Ordering::Relaxed);
        // A save in another thread may be setting the key. With its own fence, that save sees this,
        // or this sees the key.
        fence(Ordering::SeqCst);
        self.get()
    }
}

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
        Self::insert_values::<E>(entity.values())
    }

    /// Inserts an entity with `values`.
    pub(crate) fn insert_values<E: EntityValues>(mut values: Vec<Value>) -> Self {
        let is_left_out = |position: usize| E::GENERATED.contains(&position) && values[position] == Value::Int(0);
        let columns = (0..E::COLUMNS.len())
            .filter(|&position| !is_left_out(position))
            .map(|position| (E::COLUMNS[position], values[position].clone()))
            .collect();
        let key = E::GENERATED.first().copied().filter(|&position| is_left_out(position));
        let generated = key.map(|position| GeneratedKey {
            position,
            temporary: temporary::next(E::TEMPORARY_KEY),
        });
        if let Some(key) = generated {
            values[key.position] = Value::Int(key.temporary);
        }
        let mut references = Reference::among::<E>(&values, |_| true);
        references.retain(|reference| generated.is_none_or(|key| key.position != reference.position));
        Change {
            kind: Kind::Insert,
            table: E::TABLE,
            columns,
            increment: None,
            conditions: Vec::new(),
            returning: E::GENERATED.first().map(|&position| (E::COLUMNS[position], KeySlot::default())),
            row: RowId::of::<E>(&values),
            generated,
            references,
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
        Self::update_values::<E>(entity.values())
    }

    /// Updates every column of the row with the key in `values`, those of an entity.
    pub(crate) fn update_values<E: EntityValues>(values: Vec<Value>) -> Self {
        const { assert_key::<E>() };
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
        let mut references = Reference::among::<E>(&values, |_| true);
        references.extend(Reference::among::<E>(&known.values, is_condition::<E>));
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
            references,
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
            references: Reference::among::<E>(original, is_condition::<E>),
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

    /// The change without its ties, for a save that has put its changes in order.
    pub(crate) fn untied(&self) -> Self {
        Change { ties: None, ..self.clone() }
    }

    /// Whether the change writes `row`.
    pub(crate) fn writes(&self, row: &RowId) -> bool {
        self.queued_row() == Some(row)
    }

    /// The row the change writes, as the queue knows it: that of an insert by its temporary key,
    /// when the database generates the real one. `None` for an entity without a key.
    pub(crate) fn queued_row(&self) -> Option<&RowId> {
        self.row.as_ref()
    }

    /// The same, but `None` for a new row whose temporary key nobody has asked for: no other change
    /// can be one of that row or refer to it.
    pub(crate) fn known_row(&self) -> Option<&RowId> {
        self.queued_row().filter(|_| self.temporary_key().is_none_or(|(_, key)| key.is_shared()))
    }

    /// The row the change writes, for the change tracker: by the key that the database generated,
    /// once a save has committed it. `None` for an entity without a key.
    pub(crate) fn row(&self) -> Option<RowId> {
        let mut row = self.row.clone()?;
        if let Some((generated, key)) = self.generated.zip(self.generated_key()) {
            row.replace_key(generated.temporary, key);
        }
        Some(row)
    }

    /// The temporary key of the row that the change inserts, with where the real one will be.
    pub(crate) fn temporary_key(&self) -> Option<(i64, &KeySlot)> {
        Some((self.generated?.temporary, self.returning_slot()?))
    }

    /// The temporary keys that wait for the real ones.
    pub(crate) fn references(&self) -> &[Reference] {
        &self.references
    }

    /// The temporary key that an insert has as the key of its own row, which another insert was
    /// given before.
    pub(crate) fn own_reference(&self) -> Option<&Reference> {
        let (column, _) = self.returning.as_ref().filter(|_| self.is_insert())?;
        self.references.iter().find(|reference| reference.column == *column)
    }

    /// Makes an insert with the temporary key `own` one that leaves the key to the database, which
    /// `slot` receives.
    pub(crate) fn wait_for(&mut self, own: &Reference, slot: KeySlot) {
        self.columns.retain(|(column, _)| *column != own.column);
        self.references.retain(|reference| reference.position != own.position);
        self.returning = Some((own.column, slot));
        self.generated = Some(GeneratedKey {
            position: own.position,
            temporary: own.number,
        });
    }

    /// Keeps the temporary keys for which `needs_key` holds.
    pub(crate) fn retain_references(&mut self, needs_key: impl FnMut(&mut Reference) -> bool) {
        self.references.retain_mut(needs_key);
    }

    /// Puts the real key in place of each temporary one for which `find` has it.
    pub(crate) fn put_keys(&mut self, find: impl Fn(&Reference) -> Option<i64>) {
        for reference in std::mem::take(&mut self.references) {
            match find(&reference) {
                Some(key) => self.put_key(&reference, key),
                None => self.references.push(reference),
            }
        }
    }

    fn put_key(&mut self, reference: &Reference, key: i64) {
        let (temporary, key_value) = (Value::Int(reference.number), Value::Int(key));
        for (column, value) in self.columns.iter_mut().chain(&mut self.conditions) {
            if *column == reference.column && *value == temporary {
                *value = key_value.clone();
            }
        }
        if let Some(after) = &mut self.after
            && after.values[reference.position] == temporary
        {
            Arc::make_mut(&mut after.values)[reference.position] = key_value;
        }
        if let Some(row) = &mut self.row {
            row.replace_key(reference.number, key);
        }
        if let Some(ties) = &mut self.ties {
            Arc::make_mut(ties).replace_key(reference.number, key);
        }
    }

    /// What is known of the row once the change is written, when `known` was known of it:
    /// `None` for a deleted row. Columns that were not certain stay so unless the change writes
    /// them.
    pub(crate) fn after(&self, known: Option<&KnownRow>) -> Option<KnownRow> {
        let mut after = self.after.clone()?;
        if let Some((generated, key)) = self.generated.zip(self.generated_key()) {
            Arc::make_mut(&mut after.values)[generated.position] = Value::Int(key);
        }
        if let (Kind::Update, Some(row), Some(known)) = (self.kind, &self.row, known) {
            let is_written = |position: usize| self.columns.iter().any(|(name, _)| *name == row.column(position));
            after.uncertain = known.uncertain.iter().copied().filter(|&position| !is_written(position)).collect();
        }
        Some(after)
    }

    /// The key the database generated for an insert, once a save has committed it.
    fn generated_key(&self) -> Option<i64> {
        self.returning_slot()?.get()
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

/// Whether an update or delete of an entity finds its row by the column at `position`.
fn is_condition<E: EntityValues>(position: usize) -> bool {
    E::KEY.contains(&position) || E::CONCURRENCY_TOKENS.contains(&position)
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
    /// The key in the insert: that of the entity, or the temporary one if something puts the real
    /// one in its place.
    queued: Option<i64>,
    references: Keys,
    _entity: PhantomData<fn() -> E>,
}

/// A type of key that has temporary ones, which [`temporary_key`](Added::temporary_key) returns: an
/// integer of 32 or 64 bits. Implement it for a type of your own that is made of one, when its
/// entity sets [`TEMPORARY_KEY`](EntityValues::TEMPORARY_KEY).
#[diagnostic::on_unimplemented(
    message = "a key of type `{Self}` has no temporary ones",
    label = "only a key of 32 or 64 bits that the database generates has a temporary one"
)]
pub trait TemporaryKey: TryFrom<i64> {}

impl TemporaryKey for i32 {}
impl TemporaryKey for u32 {}
impl TemporaryKey for i64 {}
impl TemporaryKey for u64 {}

/// The temporary keys that an entity has: the positions of their columns, and where the real ones
/// will be.
pub(crate) type Keys = Vec<(usize, KeySlot)>;

/// Writes the real keys into `entity`, those that there are, and returns whether there was one.
fn assign_keys<E: EntityValues>(entity: &mut E, keys: &Keys) -> bool {
    let mut assigned = false;
    for (position, key) in keys.iter().filter_map(|(position, slot)| Some((*position, slot.get()?))) {
        if E::GENERATED.contains(&position) {
            entity.set_generated_key(key);
        } else {
            entity.set_foreign_key(position, key);
        }
        assigned = true;
    }
    assigned
}

impl<E> Added<E> {
    pub(crate) fn new(change: &Change, references: Keys) -> Self {
        Added {
            key: change.returning_slot().cloned(),
            queued: change.queued_row().and_then(RowId::number),
            references,
            _entity: PhantomData,
        }
    }

    /// For a source that only queues `change`, without a tracker that knows temporary keys.
    pub(crate) fn untracked(change: &Change) -> Self {
        let mut added = Self::new(change, Vec::new());
        if change.temporary_key().is_some() {
            added.queued = None;
        }
        added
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
        self.key.as_ref()?.get()
    }

    /// The key with which other entities refer to this one before the database has generated it,
    /// so that one `save_changes` writes them all: the temporary value that Entity Framework gives
    /// such a key, `Entry(blog).Property(b => b.Id).CurrentValue`, and passes on through the
    /// navigations. `save_changes` puts the real key in its place in every foreign key to the table
    /// that the entities declare, and [`assign_key`](Self::assign_key) does so in the entities.
    ///
    /// It also finds the entity itself: `update`, `remove`, `detach` and `add` take a copy with this
    /// key, such as to correct the entity after a save that failed.
    ///
    /// It is a number far from the keys of a database, which only the context of the entity knows,
    /// so a query does not find it. Once `save_changes` committed the entity, this returns the real
    /// key, and the temporary one still stands for it until `discard_changes`. An entity that was
    /// added with a key has that one. It does not compile for an entity whose key the database does
    /// not generate, or whose key has less than 32 bits.
    ///
    /// # Panics
    ///
    /// Panics when the table is one of a source of your own that only queues changes, since nothing
    /// would put the real key in place of the temporary one.
    ///
    /// ```ignore
    /// let blog = db.blog.add(&Blog { id: 0, url: "https://example.com".into() });
    /// db.post.add(&Post { id: 0, blog_id: blog.temporary_key(), title: "First".into() });
    /// db.post.add(&Post { id: 0, blog_id: blog.temporary_key(), title: "Second".into() });
    /// assert_eq!(db.save_changes()?, 3);
    /// ```
    pub fn temporary_key(&self) -> E::Key
    where
        E::Key: TemporaryKey,
    {
        const {
            assert!(
                !E::GENERATED.is_empty() && temporary::is_first(E::TEMPORARY_KEY),
                "only a key that the database generates has a temporary one, not one that is a foreign key"
            );
        }
        let real = self.key.as_ref().and_then(|slot| slot.share());
        let queued = self.queued.expect("the source of the table only queues changes, so it has no temporary keys");
        let of_its_type = |key: i64| E::Key::try_from(key).ok();
        let key = real.and_then(of_its_type).or_else(|| of_its_type(queued));
        key.expect("`EntityValues::TEMPORARY_KEY` must be the one for the type of the key")
    }

    /// Writes the generated key into `entity`, as Entity Framework does after `SaveChanges`, and
    /// the real keys into its foreign keys that have the temporary ones of other entities. It
    /// returns whether there was a key to write.
    ///
    /// ```ignore
    /// let added = db.user.add(&finn);
    /// conn.save_changes()?;
    /// assert!(added.assign_key(&mut finn));
    /// ```
    pub fn assign_key(&self, entity: &mut E) -> bool {
        let assigned = assign_keys(entity, &self.references);
        match self.key() {
            Some(key) => {
                entity.set_generated_key(key);
                true
            }
            None => assigned,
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
    references: Keys,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Updated<E> {
    pub(crate) fn new(change: Option<&Change>, references: Keys) -> Self {
        Updated {
            version: change.and_then(Change::version_slot).cloned(),
            references,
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
        self.version.as_ref()?.get()
    }

    /// Writes the real keys into `entity` where it has the [`temporary_key`](Added::temporary_key)
    /// of an added one, once `save_changes` committed that one. A context that tracks the entity
    /// knows the real key already, so this only keeps `entity` itself up to date. It returns
    /// whether there was a key to write.
    ///
    /// ```ignore
    /// post.blog_id = blog.temporary_key();
    /// let updated = db.post.update(&post);
    /// conn.save_changes()?;
    /// updated.assign_key(&mut post);
    /// assert_eq!(Some(post.blog_id), blog.key());
    /// ```
    pub fn assign_key(&self, entity: &mut E) -> bool {
        assign_keys(entity, &self.references)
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
