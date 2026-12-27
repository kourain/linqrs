//! Writes that `save_changes` runs: the `Added`, `Modified` and `Deleted` entities of an
//! Entity Framework change tracker.

// Only the database drivers use the crate-private parts.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "_async")), allow(dead_code, unused_imports))]

use std::borrow::Cow;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::entity::assert_key;
use super::order::Ties;
use super::snapshot::{Generated, KeySlot, Snapshot, Unset};
use super::temporary::{self, Reference};
use super::tracker::{KnownRow, RowId};
use super::{Dialect, EntityValues, QueryError, SqlQuery, SqlValue, StoreType, Value, row::ColumnStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Insert,
    Update,
    Delete,
}

/// What `save_changes` does with the row of a [`Change`], like `EntityState` in Entity Framework.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityState {
    /// It inserts the row.
    Added,
    /// It updates the row.
    Modified,
    /// It deletes the row.
    Deleted,
}

/// An insert, update or delete of one entity, waiting for `save_changes`.
#[derive(Debug, Clone)]
pub struct Change {
    kind: Kind,
    table: &'static str,
    /// The columns of the table and what they hold.
    stores: (&'static [&'static str], &'static [ColumnStore]),
    /// The columns written: all but the generated ones for an insert, the changed ones for an
    /// update, none for a delete.
    columns: Vec<(&'static str, Value)>,
    /// What an update sets in the JSON documents of some of these columns, instead of the whole document: paths, each with
    /// the document that belongs there.
    parts: Vec<(&'static str, Vec<(String, Value)>)>,
    /// The column that the database numbers by itself, which an insert may have a key of the program for.
    numbered: Option<&'static str>,
    /// The row version an update increases by one.
    increment: Option<&'static str>,
    /// The columns that find the row of an update or delete, with the values they must have:
    /// the key, then the concurrency tokens.
    conditions: Vec<(&'static str, Value)>,
    /// What the statement reads back with `RETURNING`.
    returning: Option<Returning>,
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
    lineage: Lineage,
    /// Whether it deletes a row between two entities. That goes with either of them in the database, so it may
    /// be gone by now.
    is_between: bool,
}

/// How many earlier values of the columns that interceptors have set are remembered of a row.
const MOST_GIVEN: usize = 32;

/// The columns that a statement reads back, and where it puts them once `save_changes` commits.
#[derive(Debug, Clone)]
struct Returning {
    /// The generated key of an insert or the new row version of an update.
    number: Option<&'static str>,
    /// The columns that the database makes: defaults of an insert and computed ones, with their positions.
    made: Vec<(usize, &'static str)>,
    /// Reads such a value as the entity has it.
    read: fn(usize, Value) -> Result<Value, QueryError>,
    slot: KeySlot,
}

impl Returning {
    /// `None` when there is nothing to read.
    fn new<E: EntityValues>(number: Option<&'static str>, made: impl IntoIterator<Item = usize>) -> Option<Self> {
        let made: Vec<(usize, &'static str)> = made.into_iter().map(|position| (position, E::COLUMNS[position])).collect();
        (number.is_some() || !made.is_empty()).then(|| Returning {
            number,
            made,
            read: E::read_made,
            slot: KeySlot::default(),
        })
    }

    fn columns(&self) -> impl Iterator<Item = &'static str> {
        self.number.into_iter().chain(self.made.iter().map(|(_, column)| *column))
    }
}

/// What a statement has read back: a key or row version, and the values that the database made.
pub(crate) type Returned = (Option<i64>, Vec<(usize, Value)>);

/// The positions of the columns of `E` that the database calculates.
fn computed<E: EntityValues>() -> impl Iterator<Item = usize> {
    E::COMPUTED.iter().map(|(position, ..)| *position)
}

/// The place of a change among those of one `add` or `update`, which queues an entity with those that
/// its navigations hold. `0` stands for no entity.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Lineage {
    /// The number of the new entity that the change inserts, from `next_number`.
    pub(crate) number: u64,
    /// The number of the entity whose navigation holds it, and the position of the navigation. Without one,
    /// the entity only refers to it, as the one that held it has left the queue.
    pub(crate) holder: u64,
    pub(crate) navigation: Option<usize>,
}

/// The number of the next entity. No other one of the process has it, since a change can be queued in
/// another context.
pub(crate) fn next_number() -> u64 {
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    GIVEN.fetch_add(1, Ordering::Relaxed) + 1
}

/// Two changes are equal when they write the same.
impl PartialEq for Change {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.table == other.table
            && self.columns == other.columns
            && self.parts == other.parts
            && self.increment == other.increment
            && self.conditions == other.conditions
            && self.returning.iter().flat_map(Returning::columns).eq(other.returning.iter().flat_map(Returning::columns))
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
        let unset: Vec<usize> = E::DEFAULTS.iter().copied().filter(|&position| E::is_unset(position, &values[position])).collect();
        let columns = (0..E::COLUMNS.len())
            .filter(|&position| !is_left_out(position) && !unset.contains(&position) && computed::<E>().all(|computed| computed != position))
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
        let returning = Returning::new::<E>(E::GENERATED.first().map(|&position| E::COLUMNS[position]), unset.iter().copied().chain(computed::<E>()));
        let ties = Ties::of::<E>(None, Some(&without_made::<E>(&values, &unset)), |_| true);
        let left = unset.iter().map(|&position| (position, values[position].clone())).collect();
        let unset = returning.as_ref().filter(|_| !unset.is_empty()).map(|returning| Unset { slot: Arc::clone(&returning.slot), columns: left });
        Change {
            kind: Kind::Insert,
            table: E::TABLE,
            stores: (E::COLUMNS, E::COLUMN_STORES),
            columns,
            parts: Vec::new(),
            numbered: E::GENERATED.first().map(|&position| E::COLUMNS[position]),
            increment: None,
            conditions: Vec::new(),
            returning,
            row: RowId::of::<E>(&values),
            generated,
            references,
            ties,
            after: Some(KnownRow { unset, ..KnownRow::new(values, E::ROW_VERSION) }),
            lineage: Lineage::default(),
            is_between: false,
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
        Self::update_values::<E>(entity.values())
    }

    /// Updates every column of the row with the key in `values`, those of an entity that has one.
    pub(crate) fn update_values<E: EntityValues>(values: Vec<Value>) -> Self {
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
        const { assert_key::<E>() };
        assert_eq!(original.len(), E::COLUMNS.len(), "the original values must be one for each column of the entity");
        Self::update_known::<E>(&KnownRow::new(original.to_vec(), E::ROW_VERSION), entity.values(), &[])
    }

    /// Updates the columns of an entity with `values` that differ from what is known of its row,
    /// or that are not certain, apart from those at the positions `left_out`. `None` when there are
    /// none.
    pub(crate) fn update_known<E: EntityValues>(known: &KnownRow, values: Vec<Value>, left_out: &[usize]) -> Option<Self> {
        let is_changed = |position: usize| values[position] != known.values[position] || (known.uncertain.contains(&position) && !left_out.contains(&position));
        let changed: Vec<usize> = (0..E::COLUMNS.len()).filter(|&position| is_written::<E>(position) && is_changed(position)).collect();
        #[cfg(feature = "json")]
        let parts = {
            // One with a type of its own in the database may be no document there. Where another writer has changed the
            // document, the program may have either.
            let is_document = |position: &&usize| E::COLUMN_STORES.get(**position) == Some(&(StoreType::Json, false)) && !known.uncertain.contains(*position);
            let parts_of = |&position: &usize| match (&known.values[position], &values[position]) {
                (Value::Text(before), Value::Text(after)) => Some((E::COLUMNS[position], super::json::changed_parts(before, after))),
                _ => None,
            };
            changed.iter().filter(is_document).filter_map(parts_of).filter(|(_, parts)| !parts.is_empty()).collect()
        };
        #[cfg(not(feature = "json"))]
        let parts = Vec::new();
        (!changed.is_empty()).then(|| Change { parts, ..Self::update_columns::<E>(known, values, &changed) })
    }

    /// The update of the `written` columns to `values`, for the row whose key and concurrency
    /// tokens are those of `known`.
    fn update_columns<E: EntityValues>(known: &KnownRow, mut values: Vec<Value>, written: &[usize]) -> Self {
        let ties = Ties::of::<E>(Some(&without_made::<E>(&known.values, &[])), Some(&without_made::<E>(&values, &[])), |position| written.contains(&position));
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
            stores: (E::COLUMNS, E::COLUMN_STORES),
            columns,
            parts: Vec::new(),
            numbered: None,
            increment: row_version,
            conditions: conditions::<E>(&known.values),
            returning: Returning::new::<E>(row_version, computed::<E>()),
            row: RowId::of::<E>(&values),
            after: Some(KnownRow {
                values: values.into(),
                uncertain: Vec::new(),
                versions,
                unset: None,
                given: None,
                is_added: false,
                is_alone: false,
            }),
            generated: None,
            references,
            ties,
            lineage: Lineage::default(),
            is_between: false,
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
        Self::delete_known::<E>(original)
    }

    /// The same for an entity in a navigation, which compiles for one without a key too: that has no row.
    pub(crate) fn delete_known<E: EntityValues>(original: &[Value]) -> Self {
        Change {
            kind: Kind::Delete,
            table: E::TABLE,
            stores: (E::COLUMNS, E::COLUMN_STORES),
            columns: Vec::new(),
            parts: Vec::new(),
            numbered: None,
            increment: None,
            conditions: conditions::<E>(original),
            returning: None,
            row: RowId::of::<E>(original),
            after: None,
            generated: None,
            references: Reference::among::<E>(original, is_condition::<E>),
            ties: Ties::of::<E>(Some(original), None, |_| true),
            lineage: Lineage::default(),
            is_between: E::LINKS_TO.is_some(),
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

    /// Whether the change adds, updates or deletes its row, for an [`Interceptor`](super::Interceptor).
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::{Change, EntityState};
    ///
    /// assert_eq!(Change::delete(&User { id: 7, name: "Eve".into(), age: 26, email: None }).state(), EntityState::Deleted);
    /// ```
    pub fn state(&self) -> EntityState {
        match self.kind {
            Kind::Insert => EntityState::Added,
            Kind::Update => EntityState::Modified,
            Kind::Delete => EntityState::Deleted,
        }
    }

    /// What the change writes to `column`, `None` for a column that it does not write.
    ///
    /// ```ignore
    /// let name = change.value("name");
    /// ```
    pub fn value(&self, column: &str) -> Option<&Value> {
        self.columns.iter().find(|(name, _)| *name == column).map(|(_, value)| value)
    }

    /// Makes the change write `value` to `column` as well, for an [`Interceptor`](super::Interceptor) that
    /// fills a column such as `changed_at`. The entity of the program does not get it, and what that still
    /// has there is no change of its own. Returns whether it is written: not by a delete, not for a key, and
    /// not when the entity has no such column.
    ///
    /// ```ignore
    /// change.set("changed_at", now);
    /// ```
    pub fn set<T, V: SqlValue<T>>(&mut self, column: &str, value: V) -> bool {
        let position = self.row.as_ref().and_then(|row| row.position(column));
        let name = position.zip(self.row.as_ref()).map(|(position, row)| row.column(position)).or_else(|| self.columns.iter().map(|(name, _)| *name).find(|name| *name == column));
        let is_key = position.zip(self.row.as_ref()).is_some_and(|(position, row)| row.is_key(position));
        let Some(name) = name.filter(|name| self.kind != Kind::Delete && !is_key && Some(*name) != self.increment && !self.conditions.iter().any(|(key, _)| key == name)) else {
            return false;
        };
        let value = value.to_value();
        self.parts.retain(|(column, _)| *column != name);
        match self.columns.iter_mut().find(|(other, _)| *other == name) {
            Some((_, old)) => *old = value.clone(),
            None => self.columns.push((name, value.clone())),
        }
        if let Some(returning) = &mut self.returning {
            returning.made.retain(|(_, made)| *made != name);
        }
        if let Some((after, position)) = self.after.as_mut().zip(position) {
            after.unset = after.unset.take().and_then(|unset| unset.without(|other| other == position));
            let own = std::mem::replace(&mut Arc::make_mut(&mut after.values)[position], value);
            let given = after.given.get_or_insert_with(|| Unset { slot: KeySlot::default(), columns: Vec::new() });
            if !given.columns.iter().any(|(other, _)| *other == position) {
                given.columns.push((position, own));
            }
        }
        true
    }

    /// Makes a delete an update that sets `column` to `value`, for an [`Interceptor`](super::Interceptor) that
    /// keeps deleted rows. For the program, the entity is deleted: a query filter leaves its row out. What the
    /// foreign keys of other rows say about a delete does not happen. Nothing happens to another change.
    ///
    /// ```ignore
    /// change.update_instead("is_deleted", true);
    /// ```
    pub fn update_instead<T, V: SqlValue<T>>(&mut self, column: &'static str, value: V) {
        if self.kind == Kind::Delete {
            self.kind = Kind::Update;
            self.columns = vec![(column, value.to_value())];
        }
    }


    /// Whether the change must find its row: an update or delete that changes no row fails,
    /// as `DbUpdateConcurrencyException` does in Entity Framework.
    pub(crate) fn needs_row(&self) -> bool {
        self.kind != Kind::Insert && !self.is_between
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

    pub(crate) fn lineage(&self) -> Lineage {
        self.lineage
    }

    /// The change as one of those of an `add` or `update`.
    pub(crate) fn of(self, lineage: Lineage) -> Self {
        Change { lineage, ..self }
    }

    /// The values that the change leaves in its row, with the temporary key of a new one. `None` for
    /// a delete.
    pub(crate) fn values(&self) -> Option<&Arc<[Value]>> {
        self.after.as_ref().map(|after| &after.values)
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

    /// The same, for the entities that refer to the row.
    pub(crate) fn generated(&self) -> Option<Generated> {
        self.temporary_key().map(|(temporary, slot)| Generated {
            slot: Arc::clone(slot),
            temporary,
        })
    }

    /// The temporary keys that wait for the real ones.
    pub(crate) fn references(&self) -> &[Reference] {
        &self.references
    }

    /// The temporary key that an insert has as the key of its own row, which another insert was
    /// given before.
    pub(crate) fn own_reference(&self) -> Option<&Reference> {
        let column = self.returning.as_ref().filter(|_| self.is_insert())?.number?;
        self.references.iter().find(|reference| reference.column == column)
    }

    /// Makes an insert with the temporary key `own` one that leaves the key to the database, which
    /// `slot` receives.
    pub(crate) fn wait_for(&mut self, own: &Reference, slot: KeySlot) {
        self.columns.retain(|(column, _)| *column != own.column);
        self.references.retain(|reference| reference.position != own.position);
        if let Some(returning) = &mut self.returning {
            returning.number = Some(own.column);
            returning.slot = Arc::clone(&slot);
        }
        if let Some(unset) = self.after.as_mut().and_then(|after| after.unset.as_mut()) {
            unset.slot = slot;
        }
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
        for (position, value) in self.returning_slot().map_or(&[][..], |slot| slot.made()) {
            Arc::make_mut(&mut after.values)[*position] = value.clone();
        }
        if let (Kind::Update, Some(row), Some(known)) = (self.kind, &self.row, known) {
            let is_written = |position: usize| self.columns.iter().any(|(name, _)| *name == row.column(position));
            after.uncertain = known.uncertain.iter().copied().filter(|&position| !is_written(position)).collect();
            after.unset = known.unset.as_ref().and_then(|unset| unset.without(is_written));
            // The program may still have what any of its copies had before an interceptor set the column.
            let given_now: Vec<usize> = after.given.iter().flat_map(|given| &given.columns).map(|(position, _)| *position).collect();
            if let Some(earlier) = known.given.as_ref().and_then(|given| given.without(|position| is_written(position) && !given_now.contains(&position))) {
                let given = after.given.get_or_insert_with(|| Unset { slot: KeySlot::default(), columns: Vec::new() });
                let new: Vec<(usize, Value)> = earlier.columns.into_iter().filter(|column| !given.columns.contains(column)).take(MOST_GIVEN).collect();
                given.columns.extend(new);
            }
            // An update that was queued before the save of the insert did not know them.
            for (position, _) in after.unset.iter().flat_map(|unset| &unset.columns) {
                Arc::make_mut(&mut after.values)[*position] = known.values[*position].clone();
            }
        }
        (after.is_added, after.is_alone) = if self.is_insert() {
            (true, self.lineage.holder == 0)
        } else {
            known.map_or((false, false), |known| (known.is_added, known.is_alone))
        };
        Some(after)
    }

    /// The key the database generated for an insert, once a save has committed it.
    fn generated_key(&self) -> Option<i64> {
        self.returning_slot()?.get()
    }

    /// The columns that an insert leaves to their defaults.
    pub(crate) fn unset(&self) -> Option<&Unset> {
        self.after.as_ref()?.unset.as_ref()
    }

    /// Whether its statement returns a row.
    pub(crate) fn returns(&self) -> bool {
        self.returning.as_ref().is_some_and(|returning| returning.columns().next().is_some())
    }

    /// What the database makes for the change, if there is something else than a key or row version.
    pub(crate) fn made_slot(&self) -> Option<&KeySlot> {
        self.returning.as_ref().filter(|returning| !returning.made.is_empty()).map(|returning| &returning.slot)
    }

    /// Reads `row`, which the statement has returned. Fails for a value that the entity cannot hold.
    pub(crate) fn read_returned(&self, row: Vec<Value>) -> Result<Returned, QueryError> {
        let Some(returning) = &self.returning else {
            return Ok((None, Vec::new()));
        };
        let mut row = row.into_iter();
        let number = returning.number.and_then(|_| row.next()).and_then(|value| if let Value::Int(number) = value { Some(number) } else { None });
        let made = returning.made.iter().zip(row).map(|((position, _), value)| Ok((*position, (returning.read)(*position, value)?)));
        Ok((number, made.collect::<Result<_, QueryError>>()?))
    }

    /// The new row version, for an update of an entity with one, and what the database calculates.
    pub(crate) fn version_slot(&self) -> Option<&KeySlot> {
        self.returning_slot().filter(|_| self.kind == Kind::Update)
    }

    /// Where the statement puts what it reads back with `RETURNING`: the generated key of an insert or the new
    /// row version of an update, and the values that the database makes.
    pub(crate) fn returning_slot(&self) -> Option<&KeySlot> {
        self.returning.as_ref().map(|returning| &returning.slot)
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
        let returned: Vec<String> = self.returning.iter().filter(|_| self.returns() && dialect.supports_returning()).flat_map(Returning::columns).map(|column| dialect.quote_identifier(column)).collect();
        let output = if returned.is_empty() || !dialect.returns_before_rows() {
            String::new()
        } else {
            format!(" OUTPUT {}", returned.iter().map(|column| format!("INSERTED.{column}")).collect::<Vec<_>>().join(", "))
        };
        let mut bind = |name: &str, value: &Value| {
            if *value == Value::Null && !dialect.binds_null() {
                return "NULL".to_owned();
            }
            params.push(dialect.parameter(value.clone(), self.store_of(name)));
            dialect.placeholder(params.len())
        };
        let mut sql = match self.kind {
            Kind::Insert if self.columns.is_empty() => format!("INSERT INTO {table}{output} {}", dialect.default_values()),
            Kind::Insert => {
                let names: Vec<String> = self.columns.iter().map(|(name, _)| dialect.quote_identifier(name)).collect();
                let values: Vec<String> = self.columns.iter().map(|(name, value)| bind(name, value)).collect();
                let insert = format!("INSERT INTO {table} ({}){output} VALUES ({})", names.join(", "), values.join(", "));
                if self.chooses_key() { dialect.with_chosen_key(&table, insert) } else { insert }
            }
            Kind::Update => {
                let mut value_of = |name: &'static str, value: &Value| {
                    let parts = self.parts.iter().find(|(column, _)| *column == name).map(|(_, parts)| parts.as_slice()).unwrap_or_default();
                    // The dialect says whether it can before the first value has its place.
                    if parts.is_empty() || dialect.json_with_parts("", &[], "").is_none() {
                        return bind(name, value);
                    }
                    let paths: Vec<String> = parts.iter().map(|(path, _)| format!("'{path}'")).collect();
                    let values: Vec<String> = parts.iter().map(|(_, value)| bind(name, value)).collect();
                    let parts: Vec<(&str, &str)> = paths.iter().zip(&values).map(|(path, value)| (path.as_str(), value.as_str())).collect();
                    let whole = bind(name, value);
                    dialect.json_with_parts(&dialect.quote_identifier(name), &parts, &whole).unwrap_or(whole)
                };
                let mut set: Vec<String> = self.columns.iter().map(|(name, value)| format!("{} = {}", dialect.quote_identifier(name), value_of(name, value))).collect();
                if let Some(column) = self.increment {
                    let column = dialect.quote_identifier(column);
                    set.push(format!("{column} = {column} + 1"));
                }
                let conditions = self.render_conditions(dialect, &mut bind);
                format!("UPDATE {table} SET {}{output} WHERE {conditions}", set.join(", "))
            }
            Kind::Delete => {
                let conditions = self.render_conditions(dialect, &mut bind);
                format!("DELETE FROM {table} WHERE {conditions}")
            }
        };
        if !returned.is_empty() && output.is_empty() {
            sql.push_str(" RETURNING ");
            sql.push_str(&returned.join(", "));
        }
        SqlQuery { sql, params }
    }

    /// `"column" = ?` for each condition, or `"column" IS NULL` for a `NULL` token.
    /// Whether one `INSERT` can add the rows of this change and of `other`.
    #[cfg(feature = "_async")]
    pub(crate) fn goes_with(&self, other: &Change) -> bool {
        let returned = |change: &Change| change.returning.iter().flat_map(Returning::columns).collect::<Vec<_>>();
        self.is_insert()
            && other.is_insert()
            && self.table == other.table
            && !self.columns.is_empty()
            && self.columns.iter().map(|(name, _)| name).eq(other.columns.iter().map(|(name, _)| name))
            && returned(self) == returned(other)
    }

    /// The number of columns that it writes.
    #[cfg(feature = "_async")]
    pub(crate) fn width(&self) -> usize {
        self.columns.len()
    }

    /// Whether the database has calculated more than the key.
    #[cfg(feature = "_async")]
    pub(crate) fn is_made(&self) -> bool {
        self.made_slot().is_some()
    }

    /// One `INSERT` of the rows of several changes that [go together](Self::goes_with).
    #[cfg(feature = "_async")]
    pub(crate) fn insert_all<D: Dialect + ?Sized>(changes: &[&Change], dialect: &D) -> SqlQuery {
        if dialect.returns_before_rows() {
            return Self::merge_all(changes, dialect);
        }
        let mut query = changes[0].to_sql(dialect);
        let (start, returning) = query.sql.split_at(query.sql.rfind(" RETURNING ").filter(|_| dialect.supports_returning() && changes[0].returns()).unwrap_or(query.sql.len()));
        let mut sql = start.to_owned();
        for change in &changes[1..] {
            let row: Vec<String> = change
                .columns
                .iter()
                .map(|(name, value)| {
                    query.params.push(dialect.parameter(value.clone(), change.store_of(name)));
                    dialect.placeholder(query.params.len())
                })
                .collect();
            sql += &format!(", ({})", row.join(", "));
        }
        sql += returning;
        query.sql = sql;
        query
    }

    /// The same for SQL Server, as Entity Framework writes it: `OUTPUT` returns the rows in any order, so that each has its
    /// position at its end, and only a `MERGE` knows that.
    #[cfg(feature = "_async")]
    fn merge_all<D: Dialect + ?Sized>(changes: &[&Change], dialect: &D) -> SqlQuery {
        let first = changes[0];
        let mut params = Vec::new();
        let names: Vec<String> = first.columns.iter().map(|(name, _)| dialect.quote_identifier(name)).collect();
        let position = dialect.quote_identifier("_position");
        let returns = first.returns();
        let rows: Vec<String> = changes
            .iter()
            .enumerate()
            .map(|(row, change)| {
                let mut values: Vec<String> = change
                    .columns
                    .iter()
                    .map(|(name, value)| match (value, change.store_of(name)) {
                        // A column of the rows needs a type that becomes that of the table.
                        (Value::Null, StoreType::Blob) => "CAST(NULL AS VARBINARY(MAX))".to_owned(),
                        (Value::Null, _) => "CAST(NULL AS NVARCHAR(MAX))".to_owned(),
                        (value, store) => {
                            params.push(dialect.parameter(value.clone(), store));
                            dialect.placeholder(params.len())
                        }
                    })
                    .collect();
                values.extend(returns.then(|| row.to_string()));
                format!("({})", values.join(", "))
            })
            .collect();
        let (table, columns, rows) = (dialect.quote_identifier(first.table), names.join(", "), rows.join(", "));
        let sql = if returns {
            let values: Vec<String> = names.iter().map(|name| format!("i.{name}")).collect();
            let returned: Vec<String> = first.returning.iter().flat_map(Returning::columns).map(|column| format!("INSERTED.{}", dialect.quote_identifier(column))).collect();
            format!(
                "MERGE INTO {table} USING (VALUES {rows}) AS i ({columns}, {position}) ON 1 = 0 WHEN NOT MATCHED THEN INSERT ({columns}) VALUES ({}) OUTPUT {}, i.{position};",
                values.join(", "),
                returned.join(", ")
            )
        } else {
            format!("INSERT INTO {table} ({columns}) VALUES {rows}")
        };
        SqlQuery { sql: if first.chooses_key() { dialect.with_chosen_key(&table, sql) } else { sql }, params }
    }

    /// Whether an insert writes a key into the column that the database numbers by itself.
    fn chooses_key(&self) -> bool {
        self.numbered.is_some_and(|numbered| self.columns.iter().any(|(name, _)| *name == numbered))
    }

    /// What the column `name` holds.
    fn store_of(&self, name: &str) -> StoreType {
        let (names, stores) = self.stores;
        names.iter().position(|other| *other == name).and_then(|position| stores.get(position)).map_or(StoreType::Unknown, |(store, _)| *store)
    }

    /// The row that `INSERT ... RETURNING` would give but for what the database has calculated, where `key` is the last
    /// one that it has generated.
    #[cfg(feature = "_async")]
    pub(crate) fn known_number(&self, key: i64) -> Option<Value> {
        let number = self.returning.as_ref()?.number?;
        Some(match self.kind {
            // The update has increased the version that the change begins with.
            Kind::Update => self.after.as_ref().zip(self.row.as_ref()).and_then(|(after, row)| Some(after.values[row.position(number)?].clone())).unwrap_or(Value::Null),
            _ => self.value(number).cloned().unwrap_or(Value::Int(key)),
        })
    }

    /// The query for what the database has calculated for the row of the change, where `key` is the last one that it has
    /// generated, or `None` without such columns.
    #[cfg(feature = "_async")]
    pub(crate) fn select_made<D: Dialect + ?Sized>(&self, dialect: &D, key: i64) -> Option<SqlQuery> {
        let made = &self.returning.as_ref().filter(|returning| !returning.made.is_empty())?.made;
        let (row, after) = (self.row.as_ref()?, self.after.as_ref()?);
        let mut params = Vec::new();
        let conditions: Vec<String> = (0..after.values.len())
            .filter(|&position| row.is_key(position))
            .map(|position| {
                let name = row.column(position);
                let is_generated = self.is_insert() && self.generated.is_some_and(|generated| generated.position == position);
                let value = if is_generated { Value::Int(key) } else { after.values[position].clone() };
                params.push(dialect.parameter(value, self.store_of(name)));
                format!("{} = {}", dialect.quote_identifier(name), dialect.placeholder(params.len()))
            })
            .collect();
        let columns: Vec<String> = made.iter().map(|(_, column)| dialect.quote_identifier(column)).collect();
        let sql = format!("SELECT {} FROM {} WHERE {}", columns.join(", "), dialect.quote_identifier(self.table), conditions.join(" AND "));
        Some(SqlQuery { sql, params })
    }

    fn render_conditions<D: Dialect + ?Sized>(&self, dialect: &D, bind: &mut impl FnMut(&str, &Value) -> String) -> String {
        let conditions: Vec<String> = self
            .conditions
            .iter()
            .map(|(name, value)| match value {
                Value::Null => format!("{} IS NULL", dialect.quote_identifier(name)),
                value => format!("{} = {}", dialect.quote_identifier(name), bind(name, value)),
            })
            .collect();
        conditions.join(" AND ")
    }
}

/// Whether an update of an entity writes the column at `position`: any but the key, which finds
/// the row, and the row version and the computed ones, which the database makes.
pub(crate) fn is_written<E: EntityValues>(position: usize) -> bool {
    Some(position) != E::ROW_VERSION && !E::KEY.contains(&position) && computed::<E>().all(|computed| computed != position)
}

/// `values` with `NULL` for what the database makes, the columns `unset` and the computed ones, since nobody
/// knows it before.
fn without_made<'a, E: EntityValues>(values: &'a [Value], unset: &[usize]) -> Cow<'a, [Value]> {
    if unset.is_empty() && E::COMPUTED.is_empty() {
        return Cow::Borrowed(values);
    }
    let mut values = values.to_vec();
    unset.iter().copied().chain(computed::<E>()).for_each(|position| values[position] = Value::Null);
    Cow::Owned(values)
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
    /// The entity as it was queued, unless it gets no other key and holds no other entity.
    snapshot: Option<Arc<Snapshot>>,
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

impl<E> Added<E> {
    /// The entity whose insert has the key `queued`, and returns the real one in `key`.
    pub(crate) fn new(key: Option<KeySlot>, queued: Option<i64>, snapshot: Option<Arc<Snapshot>>) -> Self {
        Added {
            key,
            queued,
            snapshot,
            _entity: PhantomData,
        }
    }

    /// The same for a source without a tracker, which knows no temporary keys.
    pub(crate) fn without_temporary_key(self) -> Self {
        Added { queued: None, ..self }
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
    /// the real keys into its foreign keys that have the temporary ones of other entities. The
    /// entities in its navigations get theirs too, and so do the foreign keys between them. It
    /// returns whether the database generated one of these keys. The entities also get what the database
    /// has made for their columns with a default and calculated for the computed ones.
    ///
    /// Call it before you change the entities or their lists. It finds the entities of a list by
    /// their values, and one that it does not find keeps the keys that it has. So does a foreign key
    /// that you have changed since.
    ///
    /// ```ignore
    /// let added = db.blog.add(&blog);
    /// conn.save_changes()?;
    /// assert!(added.assign_key(&mut blog));
    /// assert_eq!(blog.posts[0].blog_id, blog.id);
    /// ```
    pub fn assign_key(&self, entity: &mut E) -> bool {
        let assigned = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.assign(entity));
        if let Some(slot) = &self.key {
            slot.assign_made(entity);
        }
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
    /// The entity as it was queued, unless it gets no key and holds no other entity.
    snapshot: Option<Arc<Snapshot>>,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Updated<E> {
    pub(crate) fn new(version: Option<KeySlot>, snapshot: Option<Arc<Snapshot>>) -> Self {
        Updated {
            version,
            snapshot,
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

    /// Writes the keys that `save_changes` committed into `entity` and the entities in its
    /// navigations, as Entity Framework does after `SaveChanges`: those of the new ones, and the
    /// foreign keys that lead to them or that a navigation gave, also in place of a
    /// [`temporary_key`](Added::temporary_key). The entities in the navigations get their new row
    /// versions too, and `entity` gets its own from [`assign_row_version`](Self::assign_row_version). All of
    /// them get what the database has calculated for their computed columns.
    /// It returns whether the database generated one of these keys.
    ///
    /// Call it before you change the entities or their lists: it finds those of a list by their
    /// values. The context knows the keys already. But an entity that it added needs its key to be
    /// told from a new one, when `update` is given it again.
    ///
    /// ```ignore
    /// blog.posts.push(Post { id: 0, blog_id: 0, title: "New".into() });
    /// let updated = db.blog.update(&blog);
    /// conn.save_changes()?;
    /// updated.assign_key(&mut blog);
    /// assert_eq!(blog.posts[0].blog_id, blog.id);
    /// ```
    pub fn assign_key(&self, entity: &mut E) -> bool {
        if let Some(slot) = &self.version {
            slot.assign_made(entity);
        }
        self.snapshot.as_ref().is_some_and(|snapshot| snapshot.assign(entity))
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
