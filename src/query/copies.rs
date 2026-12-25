//! What a context knows of the graphs of the program: the entities that hold others in their navigations,
//! as the program had them when the context last saw them.

// Only the database drivers use the parts that save.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::change::next_number;
use super::graph::Principal;
use super::snapshot::{Given, Related, Snapshot, next_time};
use super::tracker::RowId;
use super::value::{is_empty, is_same};
use super::{Change, EntityValues, QueryError, Value};

/// What a context knows of the entities that hold others in their navigations.
#[derive(Default)]
pub(crate) struct Graphs {
    /// Each as the program had it last: as a query returned it, or `add` or `update` was given it. The
    /// program can have more than one copy, so there are the last `MOST_COPIES`, in this order.
    seen: HashMap<RowId, Copies>,
    /// The rows of which the program has another copy, which is not among these: it held no others when a
    /// query returned it.
    unseen: HashSet<RowId>,
    /// The rows that changed otherwise since a snapshot of them may have been taken.
    resets: HashMap<RowId, Reset>,
    /// The numbers of those that have a row and hold entities that wait to be added. They stand for them in the
    /// lineage of these.
    holders: HashMap<RowId, u64>,
    /// The rows that the context deleted or no longer tracks. The graphs of the program may still have
    /// their entities.
    gone: HashSet<RowId>,
    /// The numbers of the entities without a key that saves have added, each with whether that was in the
    /// transaction that is open.
    written: HashMap<u64, bool>,
    /// The tables of entities without the key that a save generated for them, by the row of the entity
    /// that `add` or `update` was given.
    unassigned: HashMap<Option<RowId>, &'static str>,
}

const MOST_COPIES: usize = 4;

/// The copies of an entity that the program has.
struct Copies {
    last: Arc<Snapshot>,
    /// Those that it had before, the last one first.
    earlier: Vec<Arc<Snapshot>>,
    /// When a query last returned one of them.
    loaded: u64,
}

impl Copies {
    /// All of them, the last one first.
    fn iter(&self) -> impl Iterator<Item = &Arc<Snapshot>> {
        std::iter::once(&self.last).chain(&self.earlier)
    }

    /// Makes `snapshot` the last one, in place of the earlier ones of the same copy, which was `before`.
    fn push(&mut self, snapshot: Arc<Snapshot>, before: Option<&Snapshot>) {
        let copies = [Some(snapshot.copy), before.map(|before| before.copy)];
        let last = std::mem::replace(&mut self.last, snapshot);
        self.earlier.retain(|earlier| !copies.contains(&Some(earlier.copy)));
        if copies.contains(&Some(last.copy)) {
            return;
        }
        self.earlier.insert(0, last);
        if self.earlier.len() == MOST_COPIES {
            // The first one to go holds no others: what these were, nothing else tells.
            let alone = self.earlier.iter().rposition(|earlier| earlier.related.is_empty());
            self.earlier.remove(alone.unwrap_or(MOST_COPIES - 1));
        }
    }
}

/// What `reload` or a rollback made of a row. It counts instead of the snapshots from before.
struct Reset {
    time: u64,
    /// `None` when that is not known.
    values: Option<Arc<[Value]>>,
    is_rollback: bool,
}

impl Graphs {
    /// Whether no entity holds another one, as far as the context knows.
    pub(crate) fn is_empty(&self) -> bool {
        self.seen.is_empty() && self.holders.is_empty()
    }

    /// Whether the program has a graph.
    pub(crate) fn has_seen_any(&self) -> bool {
        !self.seen.is_empty()
    }

    /// Records the entity of `row`, which was `before` when the context last saw this copy.
    pub(crate) fn see(&mut self, row: RowId, snapshot: Arc<Snapshot>, before: Option<&Snapshot>) {
        self.record(row, snapshot, before);
    }

    /// Records that a query returned the entity of `row`.
    pub(crate) fn load(&mut self, row: RowId, snapshot: Arc<Snapshot>) {
        self.record(row, snapshot, None).loaded = next_time();
    }

    fn record(&mut self, row: RowId, snapshot: Arc<Snapshot>, before: Option<&Snapshot>) -> &mut Copies {
        match self.seen.entry(row) {
            Entry::Occupied(copies) => {
                let copies = copies.into_mut();
                copies.push(snapshot, before);
                copies
            }
            Entry::Vacant(entry) => entry.insert(Copies {
                last: snapshot,
                earlier: Vec::new(),
                loaded: 0,
            }),
        }
    }

    /// Whether a snapshot of the entity of `row` is of use: it holds others, or it is another copy of one
    /// that a graph has.
    pub(crate) fn needs(&self, row: &RowId, snapshot: &Snapshot) -> bool {
        !snapshot.related.is_empty() || (!self.is_empty() && (self.seen.contains_key(row) || self.holders.contains_key(row)))
    }

    /// Records that a query returned `row` once more, of which the program has a copy already.
    pub(crate) fn repeat(&mut self, row: &RowId) {
        if !self.seen.contains_key(row) && !self.unseen.contains(row) {
            self.unseen.insert(row.clone());
        }
    }

    /// Records that the context deleted `row`, or no longer tracks it.
    pub(crate) fn lose(&mut self, row: &RowId) {
        if !self.seen.is_empty() {
            self.gone.insert(row.clone());
        }
    }

    /// Records that `row` has `values` now, `None` when they are not known, whatever the program had.
    pub(crate) fn reset(&mut self, row: &RowId, values: Option<&Arc<[Value]>>, is_rollback: bool) {
        if !self.seen.is_empty() {
            let reset = Reset {
                time: next_time(),
                values: values.cloned(),
                is_rollback,
            };
            self.resets.insert(row.clone(), reset);
        }
    }

    /// Forgets the entity of `row`.
    pub(crate) fn forget(&mut self, row: &RowId) {
        self.seen.remove(row);
        self.holders.remove(row);
        if !self.unassigned.is_empty() {
            self.unassigned.remove(&Some(row.clone()));
        }
    }

    /// The number of the entity of `row`, which has one. `0` when it holds no entity that waits.
    pub(crate) fn number_of(&self, row: &RowId) -> u64 {
        self.holders.get(row).copied().unwrap_or(0)
    }

    /// The same for one that is about to hold an entity that waits.
    pub(crate) fn number_for(&mut self, row: &RowId) -> u64 {
        match self.holders.get(row) {
            Some(number) => *number,
            None => *self.holders.entry(row.clone()).insert_entry(next_number()).get(),
        }
    }

    /// Whether the context deleted `row`, or no longer tracks it.
    pub(crate) fn is_gone(&self, row: &RowId) -> bool {
        self.gone.contains(row)
    }

    /// Whether a save has added the entity without a key that has this number.
    pub(crate) fn is_written(&self, number: u64) -> bool {
        self.written.contains_key(&number)
    }

    /// Records that the graph of the entity of `row` has an entity of `table` without the key that a save
    /// generated for it, until `forget_missing_key`.
    pub(crate) fn miss_key(&mut self, row: Option<RowId>, table: &'static str) {
        self.unassigned.insert(row, table);
    }

    pub(crate) fn forget_missing_key(&mut self, row: &Option<RowId>) {
        if !self.unassigned.is_empty() {
            self.unassigned.remove(row);
        }
    }

    /// Fails when `add` or `update` was given an entity without the key that a save generated for it.
    pub(crate) fn check_keys(&self) -> Result<(), QueryError> {
        match self.unassigned.values().next() {
            Some(table) => Err(QueryError::KeyNotAssigned { table }),
            None => Ok(()),
        }
    }

    /// Records that a save has written the changes `saved`, while those `queued` came later.
    pub(crate) fn finish_save(&mut self, saved: &[Change], queued: &[Change], in_transaction: bool) {
        let in_use: HashSet<u64> = queued.iter().map(|change| change.lineage().holder).filter(|number| *number != 0).collect();
        self.holders.retain(|_, number| in_use.contains(number));
        if self.seen.is_empty() && in_use.is_empty() {
            return;
        }
        for change in saved {
            let (Some(queued), Some(row)) = (change.queued_row(), change.row()) else {
                self.written.insert(change.lineage().number, in_transaction);
                continue;
            };
            if change.is_delete() {
                self.lose(&row);
            }
            if !change.is_insert() {
                continue;
            }
            // Now it has a row, and its real key. Another entity may have had that before, which a delete or a
            // rollback has made free again.
            self.gone.remove(&row);
            let number = change.lineage().number;
            let holder = self.holders.remove(queued);
            let copies = self.seen.remove(queued);
            self.holders.remove(&row);
            self.seen.remove(&row);
            if number != 0 && in_use.contains(&number) {
                self.holders.insert(row.clone(), number);
            } else if let Some(holder) = holder {
                self.holders.insert(row.clone(), holder);
            }
            if let Some(copies) = copies {
                self.seen.insert(row, copies);
            }
        }
    }

    /// Records the end of a transaction, and whether the database kept what it wrote.
    pub(crate) fn end_transaction(&mut self, kept: bool) {
        self.written.retain(|_, in_transaction| kept || !*in_transaction);
        self.written.values_mut().for_each(|in_transaction| *in_transaction = false);
    }

    /// What the program had of `entity`, which has the row `row`: the copy that it is most like, and the
    /// last one of these. `None` when that is one that the context has not seen, as far as it can tell from
    /// the `values` that it knows of the row. `address` is where the entity is in memory when it was given on
    /// its own. In a list it moves, so that this tells nothing, and is `0`.
    pub(crate) fn closest<E: EntityValues>(&self, row: &RowId, entity: &E, address: usize, values: Option<&Arc<[Value]>>) -> Option<Before> {
        let copies = self.seen.get(row)?;
        let unseen = values.filter(|_| self.unseen.contains(row));
        if copies.earlier.is_empty() && unseen.is_none() {
            return self.before(&copies.last, row);
        }
        // One that was given at another address in memory must have moved, which counts as much as if all its
        // columns had changed, while the entities of a list often move. Of those that are as close, one comes
        // first that was at the same address, unless a query has returned another one since, which may be there
        // instead. Then one comes last that has new entities which are not here: these are not to be lost when
        // it is not certain that the program has taken them out. When nothing else tells, the address does all
        // the same.
        let rank = |snapshot: &Snapshot, moving: usize| {
            let distance = snapshot.distance(entity);
            let is_told = address != 0 && snapshot.address != 0;
            let was_there = is_told && snapshot.address == address;
            let moved = if is_told && !was_there && snapshot.is_alone { moving } else { 0 };
            let is_there = was_there && snapshot.time > copies.loaded;
            (distance.changes() + distance.new + moved, !is_there, distance.gone, !was_there)
        };
        let snapshot = copies.iter().min_by_key(|snapshot| rank(snapshot, E::COLUMNS.len()))?;
        let is_unseen = unseen.is_some_and(|values| rank(&Snapshot::queued::<E>(Arc::clone(values), Vec::new()), 0) < rank(snapshot, 0));
        self.before(snapshot, row).filter(|_| !is_unseen)
    }

    /// The same for an entity at the place `here` of a graph. It may have been given on its own or in another
    /// place since, so that a later snapshot is what the program had last. `address` is where it is in memory,
    /// `0` when that does not tell.
    pub(crate) fn closest_here<E: EntityValues>(&self, here: &Related, row: &RowId, entity: &E, address: usize) -> Option<Before> {
        let first = &here.snapshot;
        let later = self.seen.get(row).into_iter().flat_map(Copies::iter).filter(|later| later.time > first.time);
        let later: Vec<&Arc<Snapshot>> = later.collect();
        let closest = if later.is_empty() {
            first
        } else {
            // New entities only tell between those that are the same otherwise, since the program adds them. Of
            // those that are as close, what was here comes after the same copy, and after where the entity was
            // before it came back. What the entity does not hold tells the least, as another copy may never have
            // had that.
            let rank = |snapshot: &Arc<Snapshot>| {
                let distance = snapshot.distance(entity);
                let is_this = here.is_earlier || (address != 0 && snapshot.address == address && snapshot.is_alone);
                let place = if Arc::ptr_eq(snapshot, first) { 1 } else if is_this { 0 } else { 2 };
                (distance.own + distance.changed, distance.new, place, distance.left + distance.gone)
            };
            later.into_iter().chain([first]).min_by_key(|snapshot| rank(snapshot))?
        };
        Some(Before {
            here: Some(here.clone()),
            ..self.before(closest, row)?
        })
    }

    /// What the program had of the entity of `row`, of which `snapshot` was taken. `None` when that no
    /// longer counts.
    fn before(&self, snapshot: &Arc<Snapshot>, row: &RowId) -> Option<Before> {
        let reset = self.resets.get(row).filter(|reset| reset.time > snapshot.time);
        Some(Before {
            snapshot: Arc::clone(snapshot),
            reset: match reset {
                Some(reset) => Some(Arc::clone(reset.values.as_ref()?)),
                None => None,
            },
            is_rolled_back: reset.is_some_and(|reset| reset.is_rollback),
            here: None,
        })
    }
}

/// What the program had of an entity when the context last saw it.
pub(crate) struct Before {
    pub(crate) snapshot: Arc<Snapshot>,
    /// What the row has since then, which counts instead.
    pub(crate) reset: Option<Arc<[Value]>>,
    /// Whether that is so because a rollback took back what was written.
    pub(crate) is_rolled_back: bool,
    /// The entity at the same place of the same graph, so that only what is different has changed. `None`
    /// when it was another copy.
    pub(crate) here: Option<Related>,
}

impl Before {
    /// The number of the copy, which its place in the graph tells when it has one.
    pub(crate) fn copy(&self) -> u64 {
        self.here.as_ref().map_or(self.snapshot.copy, |here| here.snapshot.copy)
    }

    /// Whether the program has not changed the column at `position`.
    pub(crate) fn had(&self, position: usize, given: &Given) -> bool {
        match &self.reset {
            Some(values) => is_same(&values[position], given.own(position)) || is_same(&values[position], &given.values[position]),
            None => self.snapshot.had(position, given.own(position)),
        }
    }

    /// Whether the entity comes back to a list, to whose entity it refers with the foreign key in `columns`:
    /// the list did not have it when the context last saw that, or another one had it since.
    pub(crate) fn comes_back(&self, columns: &[usize], given: &Given) -> bool {
        let had = |snapshot: &Snapshot| columns.iter().all(|&column| snapshot.had(column, given.own(column)));
        let was_elsewhere = |here: &Related| self.snapshot.holder_key == columns && had(&self.snapshot) && !had(&here.snapshot);
        self.here.as_ref().is_some_and(|here| here.is_earlier || was_elsewhere(here))
    }

    /// Whether the entity referred to the one in the navigation at `position`.
    pub(crate) fn refers_to_related(&self, position: usize) -> bool {
        self.snapshot.related.iter().any(|related| related.navigation == position && self.snapshot.is_related_to(related))
    }

    /// Whether the entity referred to `principal` with the foreign key in `columns`, which a rollback took
    /// back. The program need not have it: it may have the one from before that, or none.
    pub(crate) fn is_undone(&self, columns: &[usize], principal: &Principal<'_>, given: &Given) -> bool {
        let Some(values) = self.reset.as_ref().filter(|_| self.is_rolled_back) else {
            return false;
        };
        let is_unchanged = |&column: &usize| {
            let own = given.own(column);
            is_same(&values[column], own) || is_empty(own) || self.snapshot.key_in_place_of(column, own).is_some()
        };
        columns.iter().all(is_unchanged) && principal.is_key(columns, &self.snapshot.values) && !principal.is_key(columns, values)
    }

    /// Whether the entity got the foreign key in `columns` from a navigation, and the program has not
    /// received it.
    pub(crate) fn lacks(&self, columns: &[usize]) -> bool {
        self.reset.is_none() && columns.iter().any(|&column| self.snapshot.lacks(column))
    }

    /// Puts the foreign key into `columns` that the entity got from a navigation, where the program has
    /// neither received nor changed it.
    pub(crate) fn keep(&self, columns: &[usize], given: &mut Given) {
        // What `reload` returned has all keys.
        for &column in columns.iter().filter(|_| self.reset.is_none() || self.is_rolled_back) {
            if let Some((key, generated)) = self.snapshot.key_in_place_of(column, given.own(column)) {
                given.put(column, key, generated);
            }
        }
        let is_of_holder = *columns == *self.snapshot.holder_key && columns.iter().all(|&column| self.snapshot.is_current(column, &given.values[column]));
        if is_of_holder {
            given.holder_key = self.snapshot.holder_key;
        }
    }
}
