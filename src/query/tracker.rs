//! The change tracker of a context, like the `ChangeTracker` of an Entity Framework `DbContext`:
//! the changes waiting for `save_changes`, and what the context knows of the rows it loaded and
//! wrote. It has no lock and no connection: a `SharedConnection` keeps one behind a mutex.

// Only the database drivers use the parts that save.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "_async")), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Weak};

use super::change::{Lineage, Returned, next_number};
use super::copies::{Before, Graphs, Others, Outcome, Severed};
use super::graph::Taken;
use super::navigation::is_unnumbered;
use super::order::{Ties, in_write_order};
use super::snapshot::{Generated, Given, KeySlot, Lists, Snapshot, Unset, address_of, next_time};
use super::temporary::Reference;
use super::value::{ValueKey, is_same};
use super::{Change, DeleteBehavior, EntityValues, QueryError, Sqlite, Value};

/// A row of a table as one entity type maps it. Two entity types on one table know a row by
/// their own columns, so each has its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowId {
    key: Vec<ValueKey>,
    key_columns: &'static [usize],
    table: &'static str,
    columns: &'static [&'static str],
}

impl RowId {
    /// The row that `values`, the values of an entity, are of. `None` for an entity without a
    /// key, which no context tracks.
    pub(crate) fn of<E: EntityValues>(values: &[Value]) -> Option<Self> {
        Self::new(E::TABLE, E::COLUMNS, E::KEY, values)
    }

    /// The same for a snapshot.
    pub(crate) fn of_snapshot(snapshot: &Snapshot) -> Option<Self> {
        Self::new(snapshot.entity.table, snapshot.entity.columns, snapshot.entity.key, &snapshot.values)
    }

    /// The row that a save has added for a snapshot, with the real keys.
    pub(crate) fn of_saved(snapshot: &Snapshot) -> Option<Self> {
        let key = snapshot.key();
        let row = Self::of_snapshot(snapshot)?;
        Some(RowId { key, ..row })
    }

    /// The values of its key.
    pub(crate) fn into_key(self) -> Vec<ValueKey> {
        self.key
    }

    /// The row of `table` with the `values` of the columns at the positions `key_columns`.
    pub(crate) fn new(table: &'static str, columns: &'static [&'static str], key_columns: &'static [usize], values: &[Value]) -> Option<Self> {
        let key: Vec<ValueKey> = key_columns.iter().map(|&position| ValueKey(values[position].clone())).collect();
        (!key.is_empty()).then_some(RowId { key, key_columns, table, columns })
    }

    /// The row that has the `values` in the columns at the positions `unique`, which are the key or
    /// a unique index. `None` when one is `NULL`: such a row is not the only one, and a foreign key
    /// with it refers to none.
    pub(crate) fn known_by<'a>(table: &'static str, columns: &'static [&'static str], unique: &'static [usize], values: impl Iterator<Item = &'a Value>) -> Option<Self> {
        let key = values.map(|value| (*value != Value::Null).then(|| ValueKey(value.clone()))).collect::<Option<Vec<_>>>()?;
        Some(RowId {
            key,
            key_columns: unique,
            table,
            columns,
        })
    }

    /// The key, when it is a single integer.
    pub(crate) fn number(&self) -> Option<i64> {
        match self.key.as_slice() {
            [ValueKey(Value::Int(number))] => Some(*number),
            _ => None,
        }
    }

    /// Puts the real `key` of a row in place of its `temporary` one.
    pub(crate) fn replace_key(&mut self, temporary: i64, key: i64) {
        for value in self.key.iter_mut().filter(|value| value.0 == Value::Int(temporary)) {
            value.0 = Value::Int(key);
        }
    }

    /// Whether the column at `position` is one of the key.
    pub(crate) fn is_key(&self, position: usize) -> bool {
        self.key_columns.contains(&position)
    }

    /// The position of the column named `name`.
    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|column| *column == name)
    }

    /// The name of the column at `position`.
    pub(crate) fn column(&self, position: usize) -> &'static str {
        self.columns[position]
    }
}

impl Hash for RowId {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // The columns tell entity types apart that share a table, which is rare: comparing them
        // is enough.
        self.key.hash(state);
        self.table.hash(state);
    }
}

/// What a context knows of a row: the values an entity was loaded with, or that a save wrote.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KnownRow {
    pub(crate) values: Arc<[Value]>,
    /// The columns that a later query found with other values, since another writer changed
    /// them. The caller then has two different copies of the entity, and the context cannot
    /// tell which one it is given, so an update always writes these columns.
    pub(crate) uncertain: Vec<usize>,
    /// The first and last row version that a copy of the row may have. A save of the context
    /// increases the version of the row, but not the one in the copy the caller keeps.
    pub(crate) versions: Option<(i64, i64)>,
    /// The columns that its insert has left to their defaults, in which the entity that was added may still have
    /// what stands for "not set".
    pub(crate) unset: Option<Unset>,
    /// The columns that an interceptor has set, in which the entity still has what it had before.
    pub(crate) given: Option<Unset>,
    /// Whether the context has added its entity, so that there can only be in the lists of that what the program
    /// has put into them.
    pub(crate) is_added: bool,
    /// Whether a query has returned its entity on its own, or a save has added it so, and not only in a navigation
    /// of another one.
    pub(crate) is_alone: bool,
}

impl KnownRow {
    /// Whether it has the same as `values` in the columns at the positions `columns`.
    pub(crate) fn has_same(&self, columns: &[usize], values: &[Value]) -> bool {
        columns.iter().all(|&column| is_same(&self.values[column], &values[column]))
    }

    /// Whether it refers to the entity with `key` with the foreign key in `columns`.
    fn refers(&self, columns: &[usize], key: &[Value]) -> bool {
        columns.iter().zip(key).all(|(&column, key)| is_same(&self.values[column], key))
    }

    /// A row with the `values` of an entity, whose row version is at the position `row_version`.
    pub(crate) fn new(values: impl Into<Arc<[Value]>>, row_version: Option<usize>) -> Self {
        let values = values.into();
        let versions = match row_version.map(|position| &values[position]) {
            Some(Value::Int(version)) => Some((*version, *version)),
            _ => None,
        };
        KnownRow {
            values,
            uncertain: Vec::new(),
            versions,
            unset: None,
            given: None,
            is_added: false,
            is_alone: false,
        }
    }

    /// What is known once a query loads the row again with `values`, or `None` when that
    /// changes nothing. The first values stay, as Entity Framework keeps a tracked entity when
    /// a query returns it again, so that its concurrency tokens are still checked. Another row
    /// version replaces them, since it tells the copies of an entity apart.
    fn reloaded(&self, values: &Arc<[Value]>, row_version: Option<usize>) -> Option<Self> {
        if row_version.is_some_and(|position| values[position] != self.values[position]) {
            return Some(KnownRow {
                is_alone: self.is_alone,
                ..KnownRow::new(Arc::clone(values), row_version)
            });
        }
        let other = (0..values.len()).filter(|position| values[*position] != self.values[*position] && !self.uncertain.contains(position));
        let other: Vec<usize> = other.collect();
        (!other.is_empty()).then(|| KnownRow {
            uncertain: [self.uncertain.as_slice(), &other].concat(),
            ..self.clone()
        })
    }

    /// The row once it was read again with `values`, which replace those known. With the same row
    /// version, the caller's copies that a save made older are still copies of it. Another version
    /// is from another writer.
    fn replaced(&self, values: Vec<Value>, row_version: Option<usize>) -> Self {
        let mut row = KnownRow::new(values, row_version);
        if row_version.is_some_and(|position| row.values[position] == self.values[position]) {
            row.versions = self.versions;
        }
        (row.is_added, row.is_alone) = (self.is_added, self.is_alone);
        row
    }

    /// Adds the row versions that the caller's copies of this row may have now that a save made
    /// `written` of it, for a rollback that puts this row back. With another first version, the
    /// save wrote a copy of what another writer made of the row, not a copy of this one.
    fn add_versions_of(&mut self, written: &KnownRow) {
        if let (Some((first, last)), Some((written_first, reached))) = (&mut self.versions, written.versions)
            && *first == written_first
        {
            *last = reached.max(*last);
        }
    }

    /// Whether an entity with `values` may be a copy of this row. One with a row version that
    /// the context neither loaded nor replaced was read at another time, so its own version
    /// must be checked, not the one of this row.
    fn is_original_of(&self, values: &[Value], row_version: Option<usize>) -> bool {
        match (self.versions, row_version.map(|position| &values[position])) {
            (Some((first, last)), Some(Value::Int(version))) => (first..=last).contains(version),
            _ => true,
        }
    }
}

/// A transaction or a savepoint in it, to which a rollback returns.
#[derive(Default)]
struct Level {
    /// What the program calls a savepoint, and its number in the database.
    name: String,
    number: u64,
    /// What was known of each row before a save first wrote it since: `None` when it was not known, or was
    /// forgotten since.
    before: HashMap<RowId, Option<KnownRow>>,
}

/// What was known of the rows before the first of `levels`, of which each one is in the one before it.
fn before_all(levels: Vec<Level>) -> HashMap<RowId, Option<KnownRow>> {
    let mut levels = levels.into_iter().map(|level| level.before);
    let mut first = levels.next().unwrap_or_default();
    for (row, known) in levels.flatten() {
        first.entry(row).or_insert(known);
    }
    first
}

/// How a transaction ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransactionEnd {
    Committed,
    RolledBack,
    /// A commit was cancelled, so the database may have kept what the transaction wrote.
    Unknown,
}

/// The changes a save is writing. While it exists, the tracker leaves them in the queue.
pub(crate) struct Save {
    /// The changes in the order in which they are written.
    changes: Vec<Change>,
    /// The keys, row versions and other values the database returned for them. They reach the `Added` and
    /// `Updated` of the changes only once the save commits.
    returned: Vec<(KeySlot, Returned)>,
    /// The tables and the real keys of the rows it has added, by their temporary keys.
    keys: HashMap<i64, (&'static str, i64)>,
    /// Whether it writes in a transaction from `begin_transaction`.
    in_transaction: bool,
    _running: Arc<()>,
}

impl Save {
    /// The number of changes.
    pub(crate) fn len(&self) -> usize {
        self.changes.len()
    }

    /// The changes, for interceptors.
    pub(crate) fn changes_mut(&mut self) -> &mut [Change] {
        &mut self.changes
    }

    /// The change at `position`, once those before it are written: with the real keys of the rows
    /// that they added. Fails when it has a temporary key of another row.
    pub(crate) fn change(&mut self, position: usize) -> Result<&Change, QueryError> {
        let change = &mut self.changes[position];
        if !change.references().is_empty() {
            change.put_keys(|reference| {
                let (table, key) = self.keys.get(&reference.number)?;
                reference.can_have_key_of(table).then_some(*key)
            });
        }
        match change.references().first() {
            Some(reference) => Err(reference.error(change.table())),
            None => Ok(change),
        }
    }

    /// Records the `row` that the database returned for the change at `position`: the key of the
    /// row that it added, or its new row version, and what it made for other columns. Fails when the entity
    /// cannot hold that.
    pub(crate) fn record(&mut self, position: usize, row: Vec<Value>) -> Result<(), QueryError> {
        let change = &self.changes[position];
        let returned = change.read_returned(row)?;
        if let (Some((temporary, _)), Some(key)) = (change.temporary_key().filter(|(_, key)| key.is_shared()), returned.0) {
            self.keys.insert(temporary, (change.table(), key));
        }
        self.returned.extend(change.returning_slot().map(|slot| (Arc::clone(slot), returned)));
        Ok(())
    }

    /// How many changes from `position` on one `INSERT` can write, at most `most`. Those that refer to a row of the
    /// same statement wait for its key.
    #[cfg(feature = "_async")]
    pub(crate) fn insertable(&mut self, position: usize, most: usize) -> usize {
        let mut count = 1;
        while count < most && position + count < self.changes.len() && self.change(position + count).is_ok() && self.changes[position].goes_with(&self.changes[position + count]) {
            count += 1;
        }
        count
    }

    /// One `INSERT` for `count` changes from `position` on.
    #[cfg(feature = "_async")]
    pub(crate) fn insert_all<D: super::Dialect + ?Sized>(&self, position: usize, count: usize, dialect: &D) -> super::SqlQuery {
        Change::insert_all(&self.changes[position..position + count].iter().collect::<Vec<_>>(), dialect)
    }

    /// The error of the change at `position`, which found no row.
    pub(crate) fn not_found(&self, position: usize) -> QueryError {
        QueryError::RowNotFound {
            sql: self.changes[position].to_sql(&Sqlite).sql,
        }
    }
}

/// A row that the context adds and whose key the database generates.
struct AddedRow {
    table: &'static str,
    /// The columns of its entity type.
    columns: &'static [&'static str],
    key: KeySlot,
}

impl AddedRow {
    fn new(row: &RowId, key: &KeySlot) -> Self {
        AddedRow {
            table: row.table,
            columns: row.columns,
            key: Arc::clone(key),
        }
    }
}

/// Where the changes of a row that a save failed to write are in the queue, for the change that
/// takes their place.
#[derive(Clone, Copy)]
struct Failed {
    position: usize,
    /// Whether they insert the row, so that it does not exist yet.
    inserts: bool,
    /// That of the first one.
    lineage: Lineage,
}

/// What a context knows of an entity that it is given.
pub(crate) enum Standing {
    /// Nothing.
    Unknown,
    /// It waits to be added.
    Waiting(Lineage),
    /// It has a row, or will have one when the running save ends.
    Known,
    /// The pending changes delete its row.
    Deleted,
}

#[derive(Default)]
pub(crate) struct Tracker {
    /// The changes waiting for `save_changes`, in the order they were queued. A second change of
    /// a row is added after the first and starts from what the first leaves, so the queue
    /// always reads as if each change was saved on its own.
    changes: Vec<Change>,
    /// How many of the first changes the running save writes. The changes dropped meanwhile no
    /// longer count, so that the save removes no change that was queued after it started.
    writing: usize,
    /// How many of the first changes are from a save that failed. The next change of one of
    /// their rows replaces them, so that a save can be retried once an entity is corrected.
    failed: usize,
    /// The rows as the pending changes leave them, `None` for a deleted one.
    pending: HashMap<RowId, Option<KnownRow>>,
    /// How many of the first changes `pending` and `added` cover. After them, the inserts whose key
    /// the database generates are left out until an entity may have the temporary key of one: most
    /// new rows never need it.
    covered: usize,
    /// The rows that queries loaded and saves wrote.
    rows: HashMap<RowId, KnownRow>,
    /// The rows that the queue adds and whose key the database generates, by their temporary keys.
    /// Those that a save has written stay when an entity may still have the temporary key.
    added: HashMap<i64, AddedRow>,
    /// The transaction that is open, and then its savepoints, the last one created last.
    levels: Vec<Level>,
    /// The entities with others in their navigations.
    pub(crate) graphs: Graphs,
    /// The save that is running, if any: a cancelled one is dropped.
    saving: Weak<()>,
    /// The save that is committing. It stays here when it is cancelled, since the database may
    /// have kept what it wrote: the next use of the connection finds out. Its changes stay in
    /// front of the queue until then.
    committing: Option<Save>,
}

impl Tracker {
    pub(crate) fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub(crate) fn into_changes(self) -> Vec<Change> {
        self.changes
    }

    /// The number of rows that queries loaded and saves wrote.
    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// Forgets the pending changes and every row.
    pub(crate) fn clear(&mut self) {
        self.changes.clear();
        self.writing = 0;
        self.failed = 0;
        self.covered = 0;
        self.pending.clear();
        self.rows.clear();
        self.added.clear();
        self.graphs = Graphs::default();
        self.levels.iter_mut().flat_map(|level| level.before.values_mut()).for_each(|known| *known = None);
    }

    // Rows

    /// Records what a save made of `row`, `None` when it deleted it. A rollback puts back what was
    /// known before.
    fn record_write(&mut self, row: RowId, written: Option<KnownRow>) {
        let previous = self.rows.remove(&row);
        if let Some(last) = self.levels.last_mut() {
            last.before.entry(row.clone()).or_insert(previous);
        }
        for before in self.levels.iter_mut().filter_map(|level| level.before.get_mut(&row)?.as_mut()) {
            if let Some(written) = &written {
                before.add_versions_of(written);
            }
        }
        if let Some(written) = written {
            self.rows.insert(row, written);
        }
    }

    /// Records the entities that a query loaded. They stay known after a rollback, as in Entity
    /// Framework.
    pub(crate) fn load(&mut self, loaded: Vec<Snapshot>) {
        let mut changed_pending = false;
        for snapshot in loaded {
            changed_pending |= snapshot.related.iter().fold(false, |changed, related| self.load_graph(&related.snapshot) | changed);
            let Some(row) = RowId::of_snapshot(&snapshot) else {
                continue;
            };
            let row_version = snapshot.entity.row_version;
            if self.graphs.needs(&row, &snapshot) {
                changed_pending |= self.load_row(row.clone(), Arc::clone(&snapshot.values), row_version, true);
                self.graphs.load(row, Arc::new(Snapshot { time: next_time(), ..snapshot }));
            } else {
                changed_pending |= self.load_row(row, snapshot.values, row_version, true);
            }
        }
        if changed_pending {
            self.refresh_pending();
        }
    }

    /// Records an entity in a navigation, and those that its own ones hold. Returns whether pending changes
    /// start from one of their rows.
    pub(crate) fn load_graph(&mut self, snapshot: &Arc<Snapshot>) -> bool {
        let changed_pending = snapshot.related.iter().fold(false, |changed, related| self.load_graph(&related.snapshot) | changed);
        let Some(row) = RowId::of_snapshot(snapshot) else {
            return changed_pending;
        };
        let seen = self.graphs.needs(&row, snapshot).then(|| row.clone());
        let changed_pending = self.load_row(row, Arc::clone(&snapshot.values), snapshot.entity.row_version, false) | changed_pending;
        if let Some(row) = seen {
            self.graphs.load(row, Arc::clone(snapshot));
        }
        changed_pending
    }

    /// Records the row of an entity with `values`, and returns whether pending changes start from it. `is_alone`
    /// tells whether a query returned it on its own, and not in a navigation.
    fn load_row(&mut self, row: RowId, values: Arc<[Value]>, row_version: Option<usize>, is_alone: bool) -> bool {
        let known = match self.rows.get_mut(&row) {
            Some(known) => {
                self.graphs.repeat(&row);
                known.is_alone |= is_alone;
                if let Some(unset) = &known.unset {
                    unset.slot.load();
                }
                known.reloaded(&values, row_version)
            }
            None => Some(KnownRow {
                is_alone,
                ..KnownRow::new(values, row_version)
            }),
        };
        let Some(known) = known else {
            return false;
        };
        let changed_pending = self.pending.contains_key(&row);
        self.rows.insert(row, known);
        changed_pending
    }

    /// What the program had of `entity`, which has the row `row` and is at `address` in memory, when the
    /// context last saw that copy.
    pub(crate) fn closest<E: EntityValues>(&self, row: &RowId, entity: &E, address: usize) -> Option<Before> {
        self.graphs.closest(row, entity, address, &self.rows)
    }

    /// The same for an entity that is given on its own. It keeps the foreign key to its last holder, when the
    /// program has not received that.
    pub(crate) fn closest_alone<E: EntityValues>(&self, entity: &E, given: &mut Given) -> Option<Before> {
        if !self.graphs.has_seen_any() {
            return None;
        }
        let before = self.closest(&RowId::of::<E>(&given.values)?, entity, address_of(entity))?;
        before.keep(before.snapshot.holder_key, given);
        Some(before)
    }

    /// The copies that `entity` may be as well as the one that was `before`, if there are any.
    pub(crate) fn others<E: EntityValues>(&self, row: &RowId, entity: &E, before: &Before) -> Option<Others> {
        self.graphs.others(row, entity, before, &self.rows)
    }

    /// Whether the row of an entity with the values `given`, as far as it is saved, has the same foreign key in
    /// `columns` as the program has.
    pub(crate) fn has_saved<E: EntityValues>(&self, columns: &[usize], given: &Given) -> bool {
        let row = RowId::of::<E>(&given.values);
        row.and_then(|row| self.rows.get(&row)).is_some_and(|known| columns.iter().all(|&column| is_same(&known.values[column], given.own(column))))
    }

    /// Whether the program has got the entity of `row` on its own too, and not only with others. That is so for
    /// one that the context does not know.
    pub(crate) fn is_alone(&self, row: &RowId) -> bool {
        self.rows.get(row).is_none_or(|known| known.is_alone)
    }

    /// The lists that the program got as a whole of the entity of `row`, which was `before` when the context last saw
    /// this copy with others.
    pub(crate) fn whole_lists(&self, row: &RowId, before: Option<&Snapshot>) -> Lists {
        match before.filter(|before| !before.is_partial) {
            Some(before) => before.whole_lists(),
            None if self.rows.get(row).is_some_and(|known| known.is_added) => Lists::ALL,
            None => before.map_or_else(Lists::default, Snapshot::whole_lists),
        }
    }

    /// What is known of `row` once the pending changes are written.
    fn known(&self, row: &RowId) -> Option<&KnownRow> {
        match self.pending.get(row) {
            Some(known) => known.as_ref(),
            None => self.rows.get(row),
        }
    }

    /// Records what `change`, the next one of its row, leaves of it, and the row by its temporary
    /// key when it has one.
    fn cover(&mut self, change: &Change) {
        let Some(row) = change.row() else {
            return;
        };
        if let Some((temporary, key)) = change.temporary_key() {
            self.added.insert(temporary, AddedRow::new(&row, key));
        }
        let after = change.after(self.known(&row));
        self.pending.insert(row, after);
    }

    /// Computes how the pending changes leave `row`.
    fn refresh_row(&mut self, row: &RowId) {
        self.pending.remove(row);
        let changes = std::mem::take(&mut self.changes);
        let is_of_row = |change: &Change| change.writes(row) || (change.temporary_key().is_some() && change.row().as_ref() == Some(row));
        for (position, change) in changes.iter().enumerate().filter(|(_, change)| is_of_row(change)) {
            if position < self.covered || change.temporary_key().is_none() {
                self.cover(change);
            }
        }
        self.changes = changes;
    }

    /// Computes the rows as the pending changes leave them.
    pub(crate) fn refresh_pending(&mut self) {
        self.pending.clear();
        let changes = std::mem::take(&mut self.changes);
        for (position, change) in changes.iter().enumerate() {
            if position < self.covered || change.temporary_key().is_none() {
                self.cover(change);
            }
        }
        self.changes = changes;
    }

    /// Records the new rows of the queue by their temporary keys, for an entity that may have one.
    fn cover_added(&mut self) {
        let changes = std::mem::take(&mut self.changes);
        for change in changes[self.covered..].iter().filter(|change| change.temporary_key().is_some()) {
            self.cover(change);
        }
        self.covered = changes.len();
        self.changes = changes;
    }

    // Temporary keys

    /// The row whose temporary key `reference` is, if any.
    fn added_row(&self, reference: &Reference) -> Option<&AddedRow> {
        self.added.get(&reference.number).filter(|row| row.key.is_shared())
    }

    /// Whether `reference` is the temporary key of a row that the context adds.
    pub(crate) fn adds(&self, reference: &Reference) -> bool {
        self.added_row(reference).is_some()
    }

    /// The values of `entity`, with the real keys in place of the temporary ones of rows that a save
    /// has written since, and where the real keys of all its temporary ones are or will be.
    pub(crate) fn values_of<E: EntityValues>(&mut self, entity: &E) -> Given {
        let mut given = Given {
            values: entity.values(),
            keys: Vec::new(),
            holder_key: &[],
        };
        let references = Reference::among::<E>(&given.values, |_| true);
        if !references.is_empty() {
            self.cover_added();
        }
        for reference in references {
            if let Some(row) = self.added_row(&reference).filter(|row| reference.can_have_key_of(row.table)) {
                let generated = Generated {
                    slot: Arc::clone(&row.key),
                    temporary: reference.number,
                };
                given.put(reference.position, Value::Int(row.key.get().unwrap_or(reference.number)), Some(generated));
            }
        }
        given
    }

    /// The change with the real keys in place of the temporary ones of rows that a save has written.
    /// An insert with the temporary key of a row that still waits to be added becomes the one of that
    /// row.
    pub(crate) fn with_keys(&mut self, change: Change) -> Change {
        if change.references().is_empty() {
            return change;
        }
        self.cover_added();
        self.with_covered_keys(change)
    }

    /// The same for the temporary keys that `added` has by now.
    fn with_covered_keys(&self, mut change: Change) -> Change {
        change.put_keys(|reference| {
            let row = self.added_row(reference).filter(|row| reference.can_have_key_of(row.table))?;
            row.key.get()
        });
        if let Some((own, key)) = self.waiting(&change) {
            change.wait_for(&own, key);
        }
        change
    }

    /// The temporary key that the insert `change` has for its own row, when that row still waits to
    /// be added, with where the real one will be.
    fn waiting(&self, change: &Change) -> Option<(Reference, KeySlot)> {
        let (own, row) = (change.own_reference()?, change.queued_row()?);
        let added = self.added_row(own).filter(|added| (added.table, added.columns) == (row.table, row.columns))?;
        // The running save may write the row, also when its insert has left the queue since.
        let is_written = self.is_saving() && self.last_changes(row).is_none_or(|last| last.position < self.writing);
        (!is_written).then(|| (own.clone(), Arc::clone(&added.key)))
    }

    /// Leaves in `change`, which a save is to write, the temporary keys that need a real one. The
    /// others tie it to rows, for the order of the save, or are numbers that only look like them.
    fn check_references(&self, change: &mut Change) {
        change.retain_references(|reference| match self.added_row(reference) {
            _ if !reference.is_needed => false,
            Some(row) => {
                if !reference.can_have_key_of(row.table) {
                    reference.misplaced(row.table);
                }
                true
            }
            None => reference.is_certain(),
        });
    }

    // Entities that are added together

    /// What the context knows of the entity of `row`.
    pub(crate) fn standing(&self, row: &RowId) -> Standing {
        match self.pending.get(row) {
            Some(None) => Standing::Deleted,
            Some(Some(_)) => self.waiting_insert(row).map_or(Standing::Known, |insert| Standing::Waiting(insert.lineage)),
            None if self.rows.contains_key(row) => Standing::Known,
            None => Standing::Unknown,
        }
    }

    /// Whether the row of an entity that a save added is still there, as far as the context knows.
    pub(crate) fn has_row(&self, row: &RowId) -> bool {
        self.known(row).is_some()
    }

    /// Whether the row of `T` with `values` leaves the one to which it refers with the foreign key in `columns`: the
    /// pending changes delete it, or give it another one, or the next save finds that it cannot be without it.
    pub(crate) fn is_leaving<T: EntityValues>(&self, values: &[Value], columns: &[usize]) -> bool {
        self.is_row_leaving(RowId::of::<T>(values), values, columns)
    }

    /// The same for the `row` with these values.
    pub(crate) fn is_row_leaving(&self, row: Option<RowId>, values: &[Value], columns: &[usize]) -> bool {
        if self.pending.is_empty() && self.graphs.severed.is_empty() {
            return false;
        }
        row.is_some_and(|row| {
            let leaves = |known: &Option<KnownRow>| known.as_ref().is_none_or(|known| !known.has_same(columns, values));
            self.severed_from(&row) == Some(columns) || self.pending.get(&row).is_some_and(leaves)
        })
    }

    /// The values of `row` once the pending changes are written.
    pub(crate) fn values_of_row(&self, row: &RowId) -> Option<Arc<[Value]>> {
        self.known(row).map(|known| Arc::clone(&known.values))
    }

    /// The last changes of `row` when they insert it and the running save does not write them.
    fn waiting_insert(&self, row: &RowId) -> Option<Failed> {
        if !self.pending.contains_key(row) {
            return None;
        }
        self.last_changes(row).filter(|last| last.inserts && !(self.is_saving() && last.position < self.writing))
    }

    /// The number of the insert whose place another one of the row of an entity with `values` is about to
    /// take. `None` when it takes the place of none.
    pub(crate) fn replaced_insert<E: EntityValues>(&self, values: &[Value]) -> Option<u64> {
        let row = RowId::of::<E>(values).filter(|_| !is_unnumbered::<E>(values))?;
        let insert = self.waiting_insert(&row)?;
        let is_found_by_key = self.changes[insert.position].temporary_key().is_some_and(|(_, key)| key.is_shared());
        let is_deleted = matches!(self.pending.get(&row), Some(None));
        (is_found_by_key || (self.failed(&row).is_some() && !is_deleted)).then_some(insert.lineage.number)
    }

    /// The number of the entity whose insert in the queue adds `row`, `0` when there is none.
    pub(crate) fn insert_number(&self, row: &RowId) -> u64 {
        if !self.pending.contains_key(row) {
            return 0;
        }
        self.last_changes(row).filter(|last| last.inserts).map_or(0, |insert| insert.lineage.number)
    }

    /// The changes in the queue, each with whether the running save writes it.
    pub(crate) fn queued(&self) -> impl Iterator<Item = (&Change, bool)> {
        let written = if self.is_saving() { self.writing } else { 0 };
        self.changes.iter().enumerate().map(move |(position, change)| (change, position < written))
    }

    /// Drops what the entity with this number holds, as `drop_entities` does.
    pub(crate) fn drop_held(&mut self, number: u64) {
        if number != 0 {
            let held = self.changes.iter().map(Change::lineage).filter(|lineage| lineage.holder == number).map(|lineage| lineage.number);
            self.drop_entities(held.collect(), number);
        }
    }

    /// Drops the changes with these numbers and those of the entities that their navigations hold, those
    /// in theirs, and so on. A new row stays, with what it holds, when another change refers to it, such
    /// as a tag that two posts have, other than the one with the number `leaving`, which goes too.
    pub(crate) fn drop_entities(&mut self, first: HashSet<u64>, leaving: u64) {
        let mut dropped = first.clone();
        let mut holders = first.clone();
        while !holders.is_empty() {
            let held = self.changes.iter().map(Change::lineage).filter(|lineage| holders.contains(&lineage.holder) && !dropped.contains(&lineage.number));
            holders = held.map(|lineage| lineage.number).collect();
            dropped.extend(&holders);
        }
        while !dropped.is_empty() {
            let is_dropped = |change: &&Change| dropped.contains(&change.lineage().number);
            let others = self.changes.iter().filter(|change| !is_dropped(change) && (leaving == 0 || change.lineage().number != leaving));
            let needed: HashSet<&RowId> = others.filter_map(Change::ties).flat_map(Ties::refers_to).collect();
            let stays = |change: &&Change| {
                let Lineage { number, holder, .. } = change.lineage();
                let is_needed = change.is_insert() && change.queued_row().is_some_and(|row| needed.contains(row));
                is_needed || (!first.contains(&number) && !dropped.contains(&holder))
            };
            let staying: Vec<u64> = self.changes.iter().filter(is_dropped).filter(stays).map(|change| change.lineage().number).collect();
            if staying.is_empty() {
                break;
            }
            for number in staying {
                dropped.remove(&number);
            }
        }
        if !dropped.is_empty() {
            self.hand_over(&dropped);
            self.drop_where(|_, change| dropped.contains(&change.lineage().number));
        }
    }

    /// Gives the new entities that stay without their holder, which is among those `dropped`, to a change
    /// that needs them, so that they leave the queue with it.
    fn hand_over(&mut self, dropped: &HashSet<u64>) {
        let is_left = |change: &Change| dropped.contains(&change.lineage().holder) && !dropped.contains(&change.lineage().number);
        if !self.changes.iter().any(is_left) {
            return;
        }
        let mut holders: HashMap<u64, u64> = HashMap::new();
        let mut needed_by: HashMap<RowId, Vec<u64>> = HashMap::new();
        for change in &self.changes {
            let Lineage { number, holder, .. } = change.lineage();
            if holder != 0 {
                holders.insert(number, holder);
            }
            for row in change.ties().into_iter().flat_map(Ties::refers_to).filter(|_| number != 0 && !dropped.contains(&number)) {
                needed_by.entry(row.clone()).or_default().push(number);
            }
        }
        for change in self.changes.iter_mut().filter(|change| is_left(change)) {
            let lineage = change.lineage();
            // Those that it holds itself need it as well.
            let is_held = |number: &&u64| std::iter::successors(Some(**number), |number| holders.get(number).copied()).any(|holder| holder == lineage.number);
            let others = change.queued_row().and_then(|row| needed_by.get(row));
            if let Some(&holder) = others.and_then(|others| others.iter().find(|number| !is_held(number))) {
                *change = change.clone().of(Lineage { holder, navigation: None, ..lineage });
                holders.insert(lineage.number, holder);
            }
        }
    }

    /// Drops the changes of `rows` that the last inserts of each have replaced, as many as `rows` says.
    pub(crate) fn drop_replaced(&mut self, mut rows: HashMap<RowId, usize>) {
        if rows.is_empty() {
            return;
        }
        let mut replaced = HashSet::new();
        for (position, change) in self.changes.iter().enumerate().rev() {
            match change.queued_row().and_then(|row| rows.get_mut(row)) {
                Some(0) => drop(replaced.insert(position)),
                Some(inserts) => *inserts -= usize::from(change.is_insert()),
                None => {}
            }
        }
        self.drop_where(|position, _| replaced.contains(&position));
    }

    /// Queues `change` after the others.
    pub(crate) fn append(&mut self, change: Change) {
        self.place(change, None);
    }

    // Queueing

    /// Queues `change`. It takes the place of the changes of its row that a save failed to
    /// write, unless it is an insert and they are not, or the other way around. An insert of a row
    /// that waits to be added always takes the place of its changes.
    pub(crate) fn queue(&mut self, change: Change) {
        let change = self.with_keys(change);
        self.queue_with_keys(change);
    }

    /// The same for a change that has the real keys already.
    pub(crate) fn queue_with_keys(&mut self, change: Change) {
        let replaced = change.row().and_then(|row| {
            if change.temporary_key().is_some_and(|(_, key)| key.is_shared()) {
                return Some(self.take_out(&row, self.last_changes(&row)?));
            }
            let failed = self.failed(&row)?;
            let deleted = matches!(self.pending.get(&row), Some(None));
            let replaced = if change.is_insert() { failed.inserts && !deleted } else { !failed.inserts };
            replaced.then(|| self.take_out(&row, failed))
        });
        self.place(change, replaced);
    }

    /// Queues an update of an entity with a key and `values`: the columns that changed when the context
    /// knows its row, and nothing when none did, or else every column. Returns where its new row version
    /// will be.
    ///
    /// With `changed`, the program has changed the columns at these positions only. The others may have
    /// values from before a later change, so they stay as the context knows them.
    pub(crate) fn update_to<E: EntityValues>(&mut self, mut values: Vec<Value>, changed: Option<&[usize]>, lineage: Lineage) -> Option<KeySlot> {
        let row = RowId::of::<E>(&values);
        let mut left_out = Vec::new();
        if let Some(changed) = changed
            && let Some(known) = self.original::<E>(row.as_ref(), &values)
        {
            for (position, latest) in known.values.iter().enumerate() {
                // The row version tells from which state of the row the entity is.
                if !changed.contains(&position) && Some(position) != E::ROW_VERSION {
                    values[position] = latest.clone();
                }
            }
            left_out.extend(known.uncertain.iter().filter(|position| !changed.contains(position)));
        }
        if let Some(row) = &row {
            // Once the program has set a column, it is one like any other, also when it was set to the default.
            for known in self.pending.get_mut(row).and_then(Option::as_mut).into_iter().chain(self.rows.get_mut(row)) {
                known.unset = known.unset.take().and_then(|unset| unset.without(|position| !unset.is_left(position, &values[position])));
                known.given = known.given.take().and_then(|given| given.without(|position| !given.is_left(position, &values[position])));
            }
        }
        // The entity that was added still says "not set" where the row has a default by now.
        let mut unclear = None;
        if changed.is_none()
            && let Some(known) = self.original::<E>(row.as_ref(), &values)
            && let Some(unset) = &known.unset
        {
            for &(position, _) in &unset.columns {
                if unset.made(position).is_some() && unset.is_left(position, &values[position]) {
                    // It may also be one that a query has returned, and that the program has set to this. That is
                    // so when the database has generated the key, which `assign_key` writes with the defaults.
                    if unset.slot.is_loaded() && !is_same(&values[position], &known.values[position]) {
                        if !E::GENERATED.is_empty() {
                            continue;
                        }
                        unclear = Some(Arc::clone(&unset.slot));
                    }
                    values[position] = known.values[position].clone();
                    left_out.push(position);
                }
            }
        }
        if let Some(known) = self.original::<E>(row.as_ref(), &values).filter(|_| changed.is_none())
            && let Some(given) = &known.given
        {
            let left: Vec<usize> = given.columns.iter().map(|(position, _)| *position).filter(|&position| given.is_left(position, &values[position])).collect();
            for position in left {
                values[position] = known.values[position].clone();
                left_out.push(position);
            }
        }
        match unclear {
            Some(slot) => self.graphs.miss_defaults(row.clone(), E::TABLE, slot),
            None => self.graphs.forget_missing_defaults(&row),
        }
        let replaced = row.as_ref().and_then(|row| {
            // An update of an entity that is to be deleted keeps it, as the last call decides
            // the state of an entity in Entity Framework.
            let failed = self.failed(row).or_else(|| self.deleted(row))?;
            Some(self.take_out(row, failed))
        });
        let change = match self.original::<E>(row.as_ref(), &values) {
            // The entity was not inserted, so it still needs an insert, with its new values.
            _ if replaced.is_some_and(|replaced| replaced.inserts) => Change::insert_values::<E>(values),
            Some(known) => Change::update_known::<E>(known, values, &left_out)?,
            None => Change::update_values::<E>(values),
        };
        let version = change.version_slot().cloned();
        let change = self.with_keys(change.of(lineage));
        self.place(change, replaced);
        version
    }

    /// Queues a delete of `entity`, unless the pending changes delete it already or its insert
    /// failed. The new entities that it holds are not added, as they could not be saved without it, and
    /// one that waits to be added with others leaves the queue with them.
    pub(crate) fn remove<E: EntityValues>(&mut self, entity: &E) {
        let values = self.values_of(entity).values;
        let row = RowId::of::<E>(&values);
        if let Some(row) = &row {
            // Now it stays deleted, wherever it is.
            self.graphs.severed.remove(row);
            let number = self.waiting_insert(row).map(|insert| insert.lineage.number);
            if number.is_some_and(|number| self.holds(number)) {
                self.drop_held(number.unwrap_or_default());
                if let Some(insert) = self.last_changes(row) {
                    self.take_out(row, insert);
                }
                return;
            }
            self.drop_held(self.graphs.number_of(row));
            self.graphs.forget(row);
        }
        self.delete_row::<E>(row.as_ref(), &values, Lineage::default());
    }

    /// Queues a delete of `row`, that of an entity with `values`, unless the pending changes delete it
    /// already or its insert failed.
    fn delete_row<E: EntityValues>(&mut self, row: Option<&RowId>, values: &[Value], lineage: Lineage) {
        let replaced = row.and_then(|row| Some(self.take_out(row, self.failed(row)?)));
        let deleted = row.is_some_and(|row| matches!(self.pending.get(row), Some(None)));
        if deleted || replaced.is_some_and(|replaced| replaced.inserts) {
            return;
        }
        let change = match self.original::<E>(row, values) {
            Some(known) => Change::delete_known::<E>(&known.values),
            None => Change::delete_known::<E>(values),
        };
        self.place(change.of(lineage), replaced);
    }

    /// Makes `entity` what the database has, `loaded`, and tracks it as that, like `Reload`: the
    /// changes of its row leave the queue. Without a row, the context forgets the entity, unless it
    /// waits to be added. Returns whether there is a row.
    pub(crate) fn reload<E: EntityValues>(&mut self, entity: &mut E, loaded: Option<E>) -> bool {
        let row = RowId::of::<E>(&self.values_of(entity).values);
        let Some(loaded) = loaded else {
            if let Some(row) = row.filter(|row| !self.is_added(row)) {
                self.graphs.lose(&row);
                self.forget(&row);
            }
            return false;
        };
        let mut old = std::mem::replace(entity, loaded);
        entity.take_related(&mut old);
        let values = entity.values();
        // The database may write the key in another way, in a column that ignores case.
        let stored = RowId::of::<E>(&values);
        let known = match stored.as_ref().and_then(|stored| self.rows.get(stored)) {
            Some(known) => known.replaced(values, E::ROW_VERSION),
            None => KnownRow::new(values, E::ROW_VERSION),
        };
        for row in row.iter().chain(&stored) {
            self.forget(row);
        }
        if let Some(stored) = stored {
            self.graphs.reset(&stored, Some(&known.values), false);
            self.rows.insert(stored, known);
        }
        true
    }

    /// Deletes the row of `taken`, a `T` that the program has taken out of a navigation, or puts `NULL` into
    /// its foreign key when that can have it, as Entity Framework does. Nothing happens when the row is gone, or
    /// refers to another one by now.
    pub(crate) fn sever<T: EntityValues>(&mut self, taken: &Taken) {
        let Taken { row, snapshot, columns, holder, optional, .. } = taken;
        if !self.known(row).is_some_and(|known| known.refers(columns, holder)) {
            return;
        }
        let mut values = snapshot.latest_values();
        if self.graphs.held.get(row) == Some(columns)
            && let Some(saved) = self.rows.get(row).filter(|saved| !saved.refers(columns, holder))
        {
            columns.iter().for_each(|&column| values[column] = saved.values[column].clone());
            self.update_to::<T>(values, Some(columns), Lineage::default());
            return;
        }
        let lineage = Lineage {
            number: next_number(),
            ..Lineage::default()
        };
        let key = T::FOREIGN_KEYS.iter().find(|key| key.columns == *columns);
        let outcome = if !optional.is_empty() {
            optional.iter().for_each(|&column| values[column] = Value::Null);
            self.update_to::<T>(values, Some(optional), lineage);
            Outcome::Unlinked(lineage.number)
        } else if let Some(key) = key.filter(|key| !matches!(key.on_delete, None | Some(DeleteBehavior::Cascade))) {
            Outcome::Refused {
                table: T::TABLE,
                principal: key.principal.table,
            }
        } else {
            self.drop_held(self.graphs.number_of(row));
            self.delete_row::<T>(Some(row), &values, lineage);
            Outcome::Deleted(lineage.number)
        };
        let severed = Severed {
            columns,
            holder: holder.clone(),
            outcome,
        };
        self.graphs.severed.insert(row.clone(), severed);
    }

    /// Whether the entity with `values` has left the list of another one than that with the key `holder`, which
    /// has it in its own, and to which it refers in the database with the foreign key in `columns`. Nobody knows
    /// then whether that has only kept it: the program may have put it back. As long as the other one has it,
    /// this only records that.
    pub(crate) fn is_put_back<T: EntityValues>(&mut self, columns: &'static [usize], holder: &[Value], values: &[Value]) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        let Some(row) = RowId::of::<T>(values).filter(|row| self.rows.get(row).is_some_and(|saved| saved.refers(columns, holder))) else {
            return false;
        };
        let severed = self.graphs.severed.get(&row).filter(|severed| severed.columns == columns);
        if let Some(severed) = severed {
            return !severed.holder.iter().zip(holder).all(|(one, other)| is_same(one, other));
        }
        if self.pending.get(&row).is_some_and(|known| known.as_ref().is_some_and(|known| !known.refers(columns, holder))) {
            self.graphs.held.insert(row, columns);
        }
        false
    }

    /// The columns of the foreign key to the one out of whose navigation the program has taken the entity of
    /// `row`, until a save has written that.
    pub(crate) fn severed_from(&self, row: &RowId) -> Option<&'static [usize]> {
        self.graphs.severed.get(row).map(|severed| severed.columns)
    }

    /// Takes back what `sever` did with `rows`: the program gives their entities on their own, or to one to
    /// which they refer with the foreign key in `columns`. One that lost its author stays without when it gets
    /// another blog. Returns those for which it is too late, as a save is writing the delete.
    pub(crate) fn keep(&mut self, rows: impl IntoIterator<Item = RowId>, columns: Option<&[usize]>) -> Vec<RowId> {
        let is_kept = |severed: &Severed| !matches!(severed.outcome, Outcome::Unlinked(_)) || columns.is_none_or(|columns| columns == severed.columns);
        let mut numbers: HashMap<RowId, u64> = HashMap::new();
        for row in rows {
            if self.graphs.severed.get(&row).is_some_and(is_kept)
                && let Some(Severed { outcome: Outcome::Deleted(number) | Outcome::Unlinked(number), .. }) = self.graphs.severed.remove(&row)
            {
                numbers.insert(row, number);
            }
        }
        if numbers.is_empty() {
            return Vec::new();
        }
        // The row may have changed again since.
        let written = if self.is_saving() { self.writing } else { 0 };
        let mut dropped = HashSet::new();
        let mut late: HashMap<RowId, u64> = numbers.clone();
        for (position, change) in self.changes.iter().enumerate().skip(written).rev() {
            if let Some(row) = change.queued_row()
                && let Some(number) = numbers.remove(row)
                && change.lineage().number == number
            {
                late.remove(row);
                dropped.insert(position);
            }
        }
        self.drop_where(|position, _| dropped.contains(&position));
        late.into_keys().filter(|row| matches!(self.pending.get(row), Some(None))).collect()
    }

    /// Drops the queued changes of the row of `entity` and stops tracking it, also after the
    /// rollback of a transaction that wrote it. The new entities that it holds are not added. A save
    /// that is running still writes its changes.
    pub(crate) fn detach<E: EntityValues>(&mut self, entity: &E) {
        if let Some(row) = RowId::of::<E>(&self.values_of(entity).values) {
            if self.pending.contains_key(&row)
                && let Some(insert) = self.last_changes(&row).filter(|last| last.inserts)
            {
                self.drop_held(insert.lineage.number);
            }
            self.drop_held(self.graphs.number_of(&row));
            self.graphs.forget(&row);
            self.graphs.lose(&row);
            self.forget(&row);
            self.levels.iter_mut().filter_map(|level| level.before.get_mut(&row)).for_each(|known| *known = None);
        }
    }

    /// Whether the queue has changes of entities that the navigations of the one with this number hold.
    fn holds(&self, number: u64) -> bool {
        number != 0 && self.changes.iter().any(|change| change.lineage().holder == number)
    }

    /// Drops the queued changes of `row` and what is known of it.
    fn forget(&mut self, row: &RowId) {
        self.graphs.severed.remove(row);
        if self.pending.contains_key(row) {
            self.drop_changes(row, 0);
        }
        self.rows.remove(row);
    }

    /// Whether the queue inserts `row`, so that it need not exist yet, like `EntityState.Added`.
    fn is_added(&self, row: &RowId) -> bool {
        matches!(self.pending.get(row), Some(Some(_))) && self.last_changes(row).is_some_and(|last| last.inserts)
    }

    /// What is known of the row of an entity with `values`, when the entity may be a copy of it.
    fn original<E: EntityValues>(&self, row: Option<&RowId>, values: &[Value]) -> Option<&KnownRow> {
        self.known(row?).filter(|known| known.is_original_of(values, E::ROW_VERSION))
    }

    /// Adds `change` to the queue, at the place of the changes it replaces or at the end.
    fn place(&mut self, change: Change, replaced: Option<Failed>) {
        let position = replaced.map_or(self.changes.len(), |replaced| replaced.position);
        // What came with an insert goes on to belong to the one that corrects it.
        let lineage = replaced.filter(|replaced| replaced.inserts && change.is_insert() && change.lineage().number == 0).map(|replaced| replaced.lineage);
        let change = match lineage {
            Some(lineage) => change.of(lineage),
            None => change,
        };
        if position < self.covered || change.temporary_key().is_none() {
            self.cover(&change);
        }
        self.covered += usize::from(position < self.covered);
        self.failed += usize::from(position < self.failed);
        self.changes.insert(position, change);
    }

    /// The changes of the entity that `row` holds last: from its insert on, or every change of a
    /// row that exists.
    fn last_changes(&self, row: &RowId) -> Option<Failed> {
        let mut last = None;
        for (position, change) in self.changes.iter().enumerate().rev().filter(|(_, change)| change.writes(row)) {
            let inserts = change.is_insert();
            last = Some(Failed {
                position,
                inserts,
                lineage: change.lineage(),
            });
            if inserts {
                break;
            }
        }
        last
    }

    /// Whether a save is running, which leaves its changes in the queue.
    fn is_saving(&self) -> bool {
        self.saving.strong_count() > 0
    }

    /// The last changes of `row` when a save failed to write one of them and none is running.
    fn failed(&self, row: &RowId) -> Option<Failed> {
        if self.failed == 0 || self.is_saving() || !self.pending.contains_key(row) {
            return None;
        }
        self.last_changes(row).filter(|last| last.position < self.failed)
    }

    /// The last changes of `row` when they delete it and no save is running.
    fn deleted(&self, row: &RowId) -> Option<Failed> {
        if self.is_saving() || !matches!(self.pending.get(row), Some(None)) {
            return None;
        }
        self.last_changes(row)
    }

    /// Takes `changes`, those of `row`, out of the queue.
    fn take_out(&mut self, row: &RowId, changes: Failed) -> Failed {
        self.drop_changes(row, changes.position);
        changes
    }

    /// Drops the changes of `row` from the one at `first` on.
    fn drop_changes(&mut self, row: &RowId, first: usize) {
        self.drop_where(|position, change| position >= first && change.writes(row));
    }

    /// Drops the changes that `is_dropped` accepts, by their positions in the queue.
    fn drop_where(&mut self, is_dropped: impl Fn(usize, &Change) -> bool) {
        let (failed, writing, covered) = (self.failed, self.writing, self.covered);
        let mut position = 0;
        let (mut rows, mut count) = (Vec::new(), 0);
        self.changes.retain(|change| {
            let dropped = is_dropped(position, change);
            self.failed -= usize::from(dropped && position < failed);
            self.writing -= usize::from(dropped && position < writing);
            self.covered -= usize::from(dropped && position < covered);
            position += 1;
            if dropped {
                count += 1;
                rows.extend(change.row().filter(|_| count == 1));
            }
            !dropped
        });
        match rows.first() {
            Some(row) if count == 1 => self.refresh_row(row),
            _ => self.refresh_pending(),
        }
    }

    // Saving

    /// The pending changes, for a save to write. The save holds the connection, so that two
    /// saves never write the same change. Fails when `add` or `update` was given an entity without the
    /// key that an earlier save generated for it.
    pub(crate) fn start_save(&mut self) -> Result<Save, QueryError> {
        self.graphs.check()?;
        let running = Arc::new(());
        self.saving = Arc::downgrade(&running);
        self.writing = self.changes.len();
        if self.changes.iter().any(|change| !change.references().is_empty()) {
            self.cover_added();
        }
        let mut changes = in_write_order(&self.changes);
        changes.iter_mut().for_each(|change| self.check_references(change));
        Ok(Save {
            changes,
            returned: Vec::new(),
            keys: HashMap::new(),
            in_transaction: !self.levels.is_empty(),
            _running: running,
        })
    }

    /// Records that `save` was written: its changes leave the queue, and what the database
    /// returned reaches their entities. Changes queued meanwhile stay queued.
    pub(crate) fn finish_save(&mut self, save: Save) {
        for (slot, (number, made)) in save.returned {
            slot.set_made(made);
            if let Some(number) = number {
                slot.set(number);
            }
        }
        // Who asks for a temporary key from now on gets the real one.
        fence(Ordering::SeqCst);
        for (row, (temporary, key)) in save.changes.iter().filter_map(|change| change.queued_row().zip(change.temporary_key())) {
            if key.is_shared() {
                self.added.entry(temporary).or_insert_with(|| AddedRow::new(row, key));
            } else {
                // No entity has it.
                self.added.remove(&temporary);
            }
        }

        self.changes.drain(..self.writing);
        self.covered = self.covered.saturating_sub(self.writing);
        self.writing = 0;
        self.failed = 0;
        // The changes queued since the save started may have the temporary keys of its rows.
        let changes = std::mem::take(&mut self.changes);
        self.changes = changes.into_iter().map(|change| self.with_covered_keys(change)).collect();
        self.graphs.finish_save(&save.changes, &self.changes, if save.in_transaction { self.levels.len().max(1) } else { 0 });
        // A transaction that was dropped while the save ran rolls back what the save wrote.
        let rolled_back = save.in_transaction && self.levels.is_empty();
        if rolled_back {
            self.graphs.end_levels(1, false);
        }
        for change in &save.changes {
            let Some(row) = change.row() else {
                continue;
            };
            if rolled_back {
                self.graphs.reset(&row, self.rows.get(&row).map(|known| &known.values), true);
            } else {
                let after = change.after(self.rows.get(&row));
                self.record_write(row, after);
            }
        }
        self.refresh_pending();
    }

    /// Records that `save` failed and wrote nothing. The row of `conflict`, a change that did not
    /// find its row, is not as the context knows it, so that loading the entity again tracks it
    /// afresh.
    pub(crate) fn fail_save(&mut self, save: Save, conflict: Option<usize>) {
        self.failed = self.writing;
        if let Some(row) = conflict.and_then(|position| save.changes[position].row()) {
            self.rows.remove(&row);
            self.refresh_pending();
        }
    }

    /// Records that the statement that commits `save` is about to run.
    #[cfg(feature = "_async")]
    pub(crate) fn start_commit(&mut self, save: Save) {
        self.committing = Some(save);
    }

    /// Whether a save is committing, or was cancelled while it did.
    #[cfg(feature = "_async")]
    pub(crate) fn is_committing(&self) -> bool {
        self.committing.is_some()
    }

    /// Records whether the database kept what the committing save wrote. Otherwise its changes
    /// wait for the next save.
    pub(crate) fn end_commit(&mut self, kept: bool) {
        match self.committing.take() {
            Some(save) if kept => self.finish_save(save),
            Some(save) => self.fail_save(save, None),
            None => {}
        }
    }

    // Transactions

    pub(crate) fn begin_transaction(&mut self) {
        self.levels = vec![Level::default()];
    }

    /// The number of the last savepoint that the program has named `name`. Names have no case, as in SQLite.
    pub(crate) fn savepoint(&self, name: &str) -> Option<u64> {
        self.levels.iter().skip(1).rev().find(|level| level.name.eq_ignore_ascii_case(name)).map(|level| level.number)
    }

    /// Whether there is a savepoint with this number.
    #[cfg(feature = "_async")]
    pub(crate) fn has_savepoint(&self, number: u64) -> bool {
        self.levels.iter().skip(1).any(|level| level.number == number)
    }

    pub(crate) fn create_savepoint(&mut self, name: &str, number: u64) {
        self.levels.push(Level { name: name.to_owned(), number, before: HashMap::new() });
    }

    /// Takes the savepoint with this number and those in it off the levels, with how many levels there were
    /// before it.
    fn take_savepoint(&mut self, number: u64) -> Option<(usize, Vec<Level>)> {
        let position = self.levels.iter().skip(1).position(|level| level.number == number)? + 1;
        Some((position, self.levels.split_off(position)))
    }

    /// Records that the database is as it was when the savepoint was created, which stays. What was known of the
    /// rows then is known again, as after the rollback of a transaction.
    pub(crate) fn rollback_to_savepoint(&mut self, number: u64) {
        let Some((position, levels)) = self.take_savepoint(number) else {
            return;
        };
        let name = levels[0].name.clone();
        self.graphs.end_levels(position + 1, false);
        self.put_back(before_all(levels), true);
        self.create_savepoint(&name, number);
    }

    /// Records that the savepoint and those in it are gone, while what was written since stays, as a part of the
    /// level around it.
    pub(crate) fn release_savepoint(&mut self, number: u64) {
        let Some((position, levels)) = self.take_savepoint(number) else {
            return;
        };
        self.graphs.end_levels(position + 1, true);
        let outer = &mut self.levels[position - 1].before;
        for (row, known) in before_all(levels) {
            outer.entry(row).or_insert(known);
        }
    }

    /// Makes each row what was known `before`, unless that `is_certain` no more. The changes still pending may
    /// start from rows that were rolled back, so the next change of a row replaces them.
    fn put_back(&mut self, before: HashMap<RowId, Option<KnownRow>>, is_certain: bool) {
        for (row, known) in before {
            let known = known.filter(|_| is_certain);
            self.graphs.reset(&row, known.as_ref().map(|known| &known.values), true);
            match known {
                Some(known) => self.rows.insert(row, known),
                None => self.rows.remove(&row),
            };
        }
        self.failed = self.changes.len();
        self.refresh_pending();
    }

    /// Records the end of the transaction. A rollback puts back what was known of the rows before
    /// it, so that an entity it saved is written again by the next update.
    pub(crate) fn end_transaction(&mut self, end: TransactionEnd) {
        if self.levels.is_empty() {
            return;
        }
        let levels = std::mem::take(&mut self.levels);
        self.graphs.end_levels(1, end == TransactionEnd::Committed);
        if end == TransactionEnd::Committed {
            return;
        }
        // A save that was cancelled while it committed is rolled back with the transaction.
        self.end_commit(false);
        self.put_back(before_all(levels), end == TransactionEnd::RolledBack);
    }
}
