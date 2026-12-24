//! The change tracker of a context, like the `ChangeTracker` of an Entity Framework `DbContext`:
//! the changes waiting for `save_changes`, and what the context knows of the rows it loaded and
//! wrote. It has no lock and no connection: a `SharedConnection` keeps one behind a mutex.

// Only the database drivers use the parts that save.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{Ordering, fence};
use std::sync::{Arc, Weak};

use super::change::{KeySlot, KeySource, Keys, Lineage};
use super::entity::assert_key;
use super::order::{Ties, in_write_order};
use super::temporary::Reference;
use super::value::ValueKey;
use super::{Change, EntityValues, QueryError, Snapshot, Sqlite, Updated, Value};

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
}

impl KnownRow {
    /// A row with the `values` of an entity, whose row version is at the position `row_version`.
    pub(crate) fn new(values: Vec<Value>, row_version: Option<usize>) -> Self {
        let versions = match row_version.map(|position| &values[position]) {
            Some(Value::Int(version)) => Some((*version, *version)),
            _ => None,
        };
        KnownRow {
            values: values.into(),
            uncertain: Vec::new(),
            versions,
        }
    }

    /// What is known once a query loads the row again with `values`, or `None` when that
    /// changes nothing. The first values stay, as Entity Framework keeps a tracked entity when
    /// a query returns it again, so that its concurrency tokens are still checked. Another row
    /// version replaces them, since it tells the copies of an entity apart.
    fn reloaded(&self, values: Vec<Value>, row_version: Option<usize>) -> Option<Self> {
        if row_version.is_some_and(|position| values[position] != self.values[position]) {
            return Some(KnownRow::new(values, row_version));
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
    /// The keys and row versions the database returned for them. They reach the `Added` and
    /// `Updated` of the changes only once the save commits.
    returned: Vec<(KeySlot, i64)>,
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

    /// Records the `value` that the database returned for the change at `position`: the key of the
    /// row that it added, or its new row version.
    pub(crate) fn record(&mut self, position: usize, value: i64) {
        let change = &self.changes[position];
        if let Some((temporary, _)) = change.temporary_key().filter(|(_, key)| key.is_shared()) {
            self.keys.insert(temporary, (change.table(), value));
        }
        self.returned.extend(change.returning_slot().map(|slot| (Arc::clone(slot), value)));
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
    /// Nothing, so the entity is new.
    New,
    /// It waits to be added.
    Waiting(Lineage),
    /// It has a row, or will have one when the running save ends.
    Known,
    /// The pending changes delete its row.
    Deleted,
}

/// Whether the database has yet to generate the key of an entity with `values`.
pub(crate) fn is_unnumbered<E: EntityValues>(values: &[Value]) -> bool {
    E::GENERATED.first().is_some_and(|&key| values[key] == Value::Int(0))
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
    /// While a transaction is open, what was known of each row before a save of the transaction
    /// first wrote it, for a rollback: `None` when it was not known, or was forgotten since.
    before: Option<HashMap<RowId, Option<KnownRow>>>,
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
        if let Some(before) = &mut self.before {
            before.values_mut().for_each(|known| *known = None);
        }
    }

    // Rows

    /// Records what a save made of `row`, `None` when it deleted it. A rollback puts back what was
    /// known before.
    fn record_write(&mut self, row: RowId, written: Option<KnownRow>) {
        let previous = self.rows.remove(&row);
        if let Some(before) = &mut self.before {
            let before = before.entry(row.clone()).or_insert(previous);
            if let (Some(before), Some(written)) = (before, &written) {
                before.add_versions_of(written);
            }
        }
        if let Some(written) = written {
            self.rows.insert(row, written);
        }
    }

    /// Records the rows that a query loaded. They stay known after a rollback, as in Entity
    /// Framework.
    pub(crate) fn load(&mut self, loaded: Vec<Snapshot>) {
        let mut changed_pending = false;
        for snapshot in loaded {
            let Some(row) = RowId::new(snapshot.table, snapshot.columns, snapshot.key, &snapshot.values) else {
                continue;
            };
            let known = match self.rows.get(&row) {
                Some(known) => known.reloaded(snapshot.values, snapshot.row_version),
                None => Some(KnownRow::new(snapshot.values, snapshot.row_version)),
            };
            if let Some(known) = known {
                changed_pending |= self.pending.contains_key(&row);
                self.rows.insert(row, known);
            }
        }
        if changed_pending {
            self.refresh_pending();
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

    /// Computes the rows as the pending changes leave them.
    fn refresh_pending(&mut self) {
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
    pub(crate) fn values_of<E: EntityValues>(&mut self, entity: &E) -> (Vec<Value>, Keys) {
        let mut values = entity.values();
        let mut keys = Vec::new();
        let references = Reference::among::<E>(&values, |_| true);
        if !references.is_empty() {
            self.cover_added();
        }
        for reference in references {
            if let Some(row) = self.added_row(&reference).filter(|row| reference.can_have_key_of(row.table)) {
                if let Some(key) = row.key.get() {
                    values[reference.position] = Value::Int(key);
                }
                keys.push((reference.position, KeySource::Generated(Arc::clone(&row.key), reference.number)));
            }
        }
        (values, keys)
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

    /// Whether the context knows an entity with `values`, also one that it adds or deletes.
    pub(crate) fn knows<E: EntityValues>(&self, values: &[Value]) -> bool {
        !is_unnumbered::<E>(values) && RowId::of::<E>(values).is_some_and(|row| self.pending.contains_key(&row) || self.rows.contains_key(&row))
    }

    /// What the context knows of an entity with `values`.
    pub(crate) fn standing<E: EntityValues>(&self, values: &[Value]) -> Standing {
        let Some(row) = RowId::of::<E>(values).filter(|_| !is_unnumbered::<E>(values)) else {
            return Standing::New;
        };
        match self.pending.get(&row) {
            Some(None) => Standing::Deleted,
            Some(Some(_)) => self.waiting_insert(&row).map_or(Standing::Known, |insert| Standing::Waiting(insert.lineage)),
            None if self.rows.contains_key(&row) => Standing::Known,
            None => Standing::New,
        }
    }

    /// The last changes of `row` when they insert it and the running save does not write them.
    fn waiting_insert(&self, row: &RowId) -> Option<Failed> {
        if !self.pending.contains_key(row) {
            return None;
        }
        self.last_changes(row).filter(|last| last.inserts && !(self.is_saving() && last.position < self.writing))
    }

    /// Drops what `add` queued with the insert of the row of an entity with `values`, when another one
    /// is about to take the place of that insert.
    pub(crate) fn drop_replaced<E: EntityValues>(&mut self, values: &[Value]) {
        let Some(row) = RowId::of::<E>(values).filter(|_| !is_unnumbered::<E>(values)) else {
            return;
        };
        let Some(insert) = self.waiting_insert(&row) else {
            return;
        };
        let is_found_by_key = self.changes[insert.position].temporary_key().is_some_and(|(_, key)| key.is_shared());
        let is_deleted = matches!(self.pending.get(&row), Some(None));
        if is_found_by_key || (self.failed(&row).is_some() && !is_deleted) {
            self.drop_held(insert.lineage.number);
        }
    }

    /// Drops what `add` queued with the change of this number: the entities that the navigations of
    /// its entity hold, those in theirs, and so on. A new row stays, with what it holds, when another
    /// change refers to it, such as a tag that two posts have.
    pub(crate) fn drop_held(&mut self, number: u64) {
        if !self.holds(number) {
            return;
        }
        let mut dropped: HashSet<u64> = HashSet::new();
        let mut holders = HashSet::from([number]);
        while !holders.is_empty() {
            let held = self.changes.iter().map(Change::lineage).filter(|lineage| holders.contains(&lineage.holder) && !dropped.contains(&lineage.number));
            holders = held.map(|lineage| lineage.number).collect();
            dropped.extend(&holders);
        }
        loop {
            let is_dropped = |change: &&Change| dropped.contains(&change.lineage().number);
            let others = self.changes.iter().filter(|change| !is_dropped(change) && change.lineage().number != number);
            let needed: HashSet<&RowId> = others.filter_map(Change::ties).flat_map(Ties::refers_to).collect();
            let stays = |change: &&Change| {
                let holder = change.lineage().holder;
                let is_needed = change.is_insert() && change.queued_row().is_some_and(|row| needed.contains(row));
                is_needed || (holder != number && !dropped.contains(&holder))
            };
            let staying: Vec<u64> = self.changes.iter().filter(is_dropped).filter(stays).map(|change| change.lineage().number).collect();
            if staying.is_empty() {
                break;
            }
            for number in staying {
                dropped.remove(&number);
            }
        }
        self.drop_where(|_, change| dropped.contains(&change.lineage().number));
    }

    /// Whether the queue has changes of entities that the navigations of another one hold, whose change
    /// has this number.
    fn holds(&self, number: u64) -> bool {
        number != 0 && self.changes.iter().any(|change| change.lineage().holder == number)
    }

    /// Queues `change`, an insert of `add`. With `again`, the row waits to be added already, and the
    /// insert takes the place of its changes.
    pub(crate) fn queue_insert(&mut self, change: Change, again: bool) {
        if !again {
            return self.queue_with_keys(change);
        }
        let replaced = change.row().and_then(|row| Some(self.take_out(&row, self.last_changes(&row)?)));
        self.place(change, replaced);
    }

    // Queueing

    /// Queues `change`. It takes the place of the changes of its row that a save failed to
    /// write, unless it is an insert and they are not, or the other way around. An insert of a row
    /// that waits to be added always takes the place of its changes.
    pub(crate) fn queue(&mut self, change: Change) {
        let change = self.with_keys(change);
        self.queue_with_keys(change);
    }

    fn queue_with_keys(&mut self, change: Change) {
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

    /// Queues an update of `entity`: the columns that changed when the context knows its row,
    /// and nothing when none did, or else every column.
    pub(crate) fn update<E: EntityValues>(&mut self, entity: &E) -> Updated<E> {
        const { assert_key::<E>() };
        let (values, keys) = self.values_of(entity);
        Updated::new(self.update_to::<E>(values, Lineage::default()), keys)
    }

    /// Queues the same for an entity with a key and `values`, and returns where its new row version
    /// will be.
    pub(crate) fn update_to<E: EntityValues>(&mut self, values: Vec<Value>, lineage: Lineage) -> Option<KeySlot> {
        let row = RowId::of::<E>(&values);
        let replaced = row.as_ref().and_then(|row| {
            // An update of an entity that is to be deleted keeps it, as the last call decides
            // the state of an entity in Entity Framework.
            let failed = self.failed(row).or_else(|| self.deleted(row))?;
            Some(self.take_out(row, failed))
        });
        let change = match self.original::<E>(row.as_ref(), &values) {
            // The entity was not inserted, so it still needs an insert, with its new values.
            _ if replaced.is_some_and(|replaced| replaced.inserts) => Change::insert_values::<E>(values),
            Some(known) => Change::update_known::<E>(known, values)?,
            None => Change::update_values::<E>(values),
        };
        let version = change.version_slot().cloned();
        let change = self.with_keys(change.of(lineage));
        self.place(change, replaced);
        version
    }

    /// Queues a delete of `entity`, unless the pending changes delete it already or its insert
    /// failed. One that waits to be added with others leaves the queue with them, as they could not
    /// be saved without it.
    pub(crate) fn remove<E: EntityValues>(&mut self, entity: &E) {
        let (values, _) = self.values_of(entity);
        let row = RowId::of::<E>(&values);
        if let Some(row) = &row
            && let Some(insert) = self.waiting_insert(row)
            && self.holds(insert.lineage.number)
        {
            self.drop_held(insert.lineage.number);
            if let Some(insert) = self.last_changes(row) {
                self.take_out(row, insert);
            }
            return;
        }
        let replaced = row.as_ref().and_then(|row| Some(self.take_out(row, self.failed(row)?)));
        let deleted = row.as_ref().is_some_and(|row| matches!(self.pending.get(row), Some(None)));
        if deleted || replaced.is_some_and(|replaced| replaced.inserts) {
            return;
        }
        let change = match self.original::<E>(row.as_ref(), &values) {
            Some(known) => Change::delete_from::<E>(&known.values),
            None => Change::delete_from::<E>(&values),
        };
        self.place(change, replaced);
    }

    /// Makes `entity` what the database has, `loaded`, and tracks it as that, like `Reload`: the
    /// changes of its row leave the queue. Without a row, the context forgets the entity, unless it
    /// waits to be added. Returns whether there is a row.
    pub(crate) fn reload<E: EntityValues>(&mut self, entity: &mut E, loaded: Option<E>) -> bool {
        let row = RowId::of::<E>(&self.values_of(entity).0);
        let Some(loaded) = loaded else {
            if let Some(row) = row.filter(|row| !self.is_added(row)) {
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
            self.rows.insert(stored, known);
        }
        true
    }

    /// Drops the queued changes of the row of `entity` and stops tracking it, also after the
    /// rollback of a transaction that wrote it. What `add` queued with its insert goes too. A save
    /// that is running still writes its changes.
    pub(crate) fn detach<E: EntityValues>(&mut self, entity: &E) {
        if let Some(row) = RowId::of::<E>(&self.values_of(entity).0) {
            if self.pending.contains_key(&row)
                && let Some(insert) = self.last_changes(&row).filter(|last| last.inserts)
            {
                self.drop_held(insert.lineage.number);
            }
            self.forget(&row);
            if let Some(known) = self.before.as_mut().and_then(|before| before.get_mut(&row)) {
                *known = None;
            }
        }
    }

    /// Drops the queued changes of `row` and what is known of it.
    fn forget(&mut self, row: &RowId) {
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
        // What `add` queued with an insert goes on to belong to the one that corrects it.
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
        self.changes.retain(|change| {
            let dropped = is_dropped(position, change);
            self.failed -= usize::from(dropped && position < failed);
            self.writing -= usize::from(dropped && position < writing);
            self.covered -= usize::from(dropped && position < covered);
            position += 1;
            !dropped
        });
        self.refresh_pending();
    }

    // Saving

    /// The pending changes, for a save to write. The save holds the connection, so that two
    /// saves never write the same change.
    pub(crate) fn start_save(&mut self) -> Save {
        let running = Arc::new(());
        self.saving = Arc::downgrade(&running);
        self.writing = self.changes.len();
        if self.changes.iter().any(|change| !change.references().is_empty()) {
            self.cover_added();
        }
        let mut changes = in_write_order(&self.changes);
        changes.iter_mut().for_each(|change| self.check_references(change));
        Save {
            changes,
            returned: Vec::new(),
            keys: HashMap::new(),
            in_transaction: self.before.is_some(),
            _running: running,
        }
    }

    /// Records that `save` was written: its changes leave the queue, and what the database
    /// returned reaches their entities. Changes queued meanwhile stay queued.
    pub(crate) fn finish_save(&mut self, save: Save) {
        for (slot, value) in save.returned {
            slot.set(value);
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
        // A transaction that was dropped while the save ran rolls back what the save wrote.
        let rolled_back = save.in_transaction && self.before.is_none();
        for change in save.changes.iter().filter(|_| !rolled_back) {
            if let Some(row) = change.row() {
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
    #[cfg(feature = "db-sqlite-async")]
    pub(crate) fn start_commit(&mut self, save: Save) {
        self.committing = Some(save);
    }

    /// Whether a save is committing, or was cancelled while it did.
    #[cfg(feature = "db-sqlite-async")]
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
        self.before = Some(HashMap::new());
    }

    /// Records the end of the transaction. A rollback puts back what was known of the rows before
    /// it, so that an entity it saved is written again by the next update. The changes still
    /// pending may start from rows that were rolled back, so the next change of a row replaces
    /// them.
    pub(crate) fn end_transaction(&mut self, end: TransactionEnd) {
        let Some(before) = self.before.take() else {
            return;
        };
        if end == TransactionEnd::Committed {
            return;
        }
        // A save that was cancelled while it committed is rolled back with the transaction.
        self.end_commit(false);
        for (row, known) in before {
            match known.filter(|_| end == TransactionEnd::RolledBack) {
                Some(known) => self.rows.insert(row, known),
                None => self.rows.remove(&row),
            };
        }
        self.failed = self.changes.len();
        self.refresh_pending();
    }
}
