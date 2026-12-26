//! What a context knows of the graphs of the program: the entities that hold others in their navigations,
//! as the program had them when the context last saw them.

// Only the database drivers use the parts that save.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::change::next_number;
use super::distance::Distance;
use super::graph::Principal;
use super::navigation::{Link, Memory, RelatedVisitor, RowKey};
use super::snapshot::{Given, KeySlot, Lists, Related, Snapshot, Spot, next_copy, next_time};
use super::tracker::{KnownRow, RowId};
use super::value::{is_empty, is_same};
use super::{Change, EntityValues, QueryError, Value};

/// An entity that a call was given without what a save has made for it.
struct Missing {
    table: &'static str,
    /// Where the defaults are that it lacks. `None` when it lacks its key.
    defaults: Option<KeySlot>,
}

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
    /// The rows that the context deleted or no longer tracks, and since when. The graphs of the program may
    /// still have their entities.
    gone: HashMap<RowId, u64>,
    /// The numbers of the entities without a key that saves have added, each with how many levels were open: `0`
    /// without a transaction, `1` in one, and one more for each savepoint.
    written: HashMap<u64, usize>,
    /// The tables of entities without the key that a save generated for them, by the row of the entity
    /// that `add` or `update` was given.
    unassigned: HashMap<Option<RowId>, Missing>,
    /// The keys of the entities that `load` has put into others without a row since the last save, by the navigation
    /// and by where the other one was in memory. Nothing else tells that the program has not put them there.
    pub(crate) loaded_into_new: HashMap<(usize, usize), RowKey>,
    /// The rows whose entities the program has taken out of a navigation, until a save has written that.
    pub(crate) severed: HashMap<RowId, Severed>,
    /// The rows of entities that have come into another list since the last save, while the list of the one to
    /// which they refer in the database still had them when the context last saw it. With the columns of that
    /// foreign key. The program may have put them back, so that they are there once they leave the other one.
    pub(crate) held: HashMap<RowId, &'static [usize]>,
}

/// What a context knows of all rows, and of the entities that it was given.
#[derive(Clone, Copy)]
pub(crate) struct Overview<'a> {
    pub(crate) rows: &'a HashMap<RowId, KnownRow>,
    seen: &'a HashMap<RowId, Copies>,
}

impl Overview<'_> {
    /// `snapshot`, which was taken of `entity` in a graph, with what `load` has put into the copies of its row since.
    pub(crate) fn with_loads<E: EntityValues>(&self, entity: &E, snapshot: &Snapshot) -> impl Iterator<Item = Snapshot> {
        let copies = RowId::of::<E>(&entity.values()).and_then(|row| self.seen.get(&row));
        copies.into_iter().flat_map(Copies::iter).filter_map(|later| snapshot.with_loads_of(later))
    }
}

/// What becomes of an entity that the program has taken out of a navigation.
pub(crate) struct Severed {
    /// The columns of its foreign key to the one that held it, and the key of that.
    pub(crate) columns: &'static [usize],
    pub(crate) holder: Vec<Value>,
    pub(crate) outcome: Outcome,
}

pub(crate) enum Outcome {
    /// The change with this number deletes its row.
    Deleted(u64),
    /// The change with this number puts `NULL` into its foreign key.
    Unlinked(u64),
    /// Neither is possible for one of `table`, which refers to `principal`.
    Refused { table: &'static str, principal: &'static str },
}

const MOST_COPIES: usize = 4;

/// The copies of an entity that the program has.
struct Copies {
    last: Arc<Snapshot>,
    /// Those that it had before, the last one first.
    earlier: Vec<Arc<Snapshot>>,
    /// The numbers of those into which `load` has put more since. Only a clone is still as they were.
    past: Vec<u64>,
    /// Those in whose place another one came that has none of their lists: it was a clone, and the program may still
    /// have the one that a query has returned. The memory of its lists tells when that comes again.
    originals: Vec<Arc<Snapshot>>,
    /// When a query last returned one of them, and when one with lists.
    loaded: u64,
    filled: u64,
    /// What is left of those that were on their own and are no longer here.
    forgotten: Forgotten,
}

struct Forgotten {
    /// When the last one of them was taken.
    time: u64,
    /// The lists that were whole in all of them.
    whole: Lists,
    /// Whether one of them held others in a list that was not whole.
    is_partial: bool,
}

impl Copies {
    /// All of them, the last one first.
    fn iter(&self) -> impl Iterator<Item = &Arc<Snapshot>> {
        std::iter::once(&self.last).chain(&self.earlier)
    }

    /// Whether `load` has put more into the one of `snapshot` since.
    fn is_past(&self, snapshot: &Snapshot) -> bool {
        self.past.contains(&snapshot.copy)
    }

    /// Those that can be at `address`: where `load` was given one, that is none from before.
    fn at(&self, address: usize) -> impl Iterator<Item = &Arc<Snapshot>> {
        let is_loaded = address != 0 && self.iter().any(|copy| copy.loaded_at == address);
        self.iter().filter(move |copy| !is_loaded || !self.is_past(copy))
    }

    /// Makes `snapshot` the last one, in place of the earlier ones of the same copy, which was `before`.
    fn push(&mut self, snapshot: Arc<Snapshot>, before: Option<&Snapshot>) {
        let copies = [Some(snapshot.copy), before.map(|before| before.copy)];
        let is_same = |copy: u64| copies.contains(&Some(copy));
        self.originals.retain(|original| !is_same(original.copy));
        let replaced = self.iter().filter(|copy| is_same(copy.copy) && copy.has_lists_elsewhere(&snapshot));
        let originals: Vec<_> = replaced.map(|copy| Arc::new(Snapshot { copy: next_copy(), ..Snapshot::clone(copy) })).collect();
        self.originals.splice(0..0, originals);
        self.originals.truncate(MOST_COPIES);
        let last = std::mem::replace(&mut self.last, snapshot);
        self.earlier.retain(|earlier| !is_same(earlier.copy));
        self.past.retain(|past| !is_same(*past));
        if is_same(last.copy) {
            return;
        }
        self.earlier.insert(0, last);
        // Those from before a load are as many again, since the program need not have them.
        for is_past in [false, true] {
            let is_one = |earlier: &Arc<Snapshot>| self.is_past(earlier) == is_past;
            if self.earlier.iter().filter(|earlier| is_one(earlier)).count() < MOST_COPIES {
                continue;
            }
            // The first one to go holds no others: what these were, nothing else tells.
            let alone = self.earlier.iter().rposition(|earlier| is_one(earlier) && earlier.related.is_empty());
            let last = alone.or_else(|| self.earlier.iter().rposition(is_one)).map(|position| self.earlier.remove(position)).expect("there are some");
            self.past.retain(|past| *past != last.copy);
            if last.is_alone {
                self.forgotten = Forgotten {
                    time: self.forgotten.time.max(last.time),
                    whole: self.forgotten.whole.and(last.whole),
                    is_partial: self.forgotten.is_partial || last.related.iter().any(|related| related.foreign_key.is_none() && !last.whole.contains(related.navigation)),
                };
            }
        }
    }
}

/// A list that the program got as a whole, as it has it now.
pub(crate) struct List {
    /// The position of the navigation.
    pub(crate) position: usize,
    /// Whether it is in the memory in which a query returned it, with room for more. A list that the program
    /// makes itself has as much as it needs, and one that grows may get the memory of another one.
    pub(crate) is_loaded: bool,
    /// Whether one of those that were in it before is still there, and whether all are.
    pub(crate) has_kept: bool,
    pub(crate) is_complete: bool,
}

/// The copies that an entity may be as well as the one that it seems to be. Where the program has put some of
/// the entities into the list of such a copy, the others seem to be taken out.
pub(crate) struct Others {
    copies: Vec<Other>,
    /// The lists that were whole in all those that the context no longer knows, if nobody knows either what was
    /// in them.
    forgotten: Lists,
}

impl Others {
    /// Finds out which of them the program can have made into the entity, whose `lists` are whole. Its
    /// navigations still hold those `kept`, each with whether the program has got it on its own too, and not only
    /// with others.
    pub(crate) fn compare(&mut self, lists: &[List], kept: impl FnOnce() -> Vec<(Spot, bool)>) {
        let are_loaded = lists.iter().all(|list| list.is_loaded);
        self.copies.retain(|other| other.is_here || !are_loaded);
        if self.copies.is_empty() {
            return;
        }
        let kept = kept();
        for other in &mut self.copies {
            let had = other.snapshot.had_spots();
            let mut lacked = kept.iter().filter(|(spot, _)| !had.contains(spot)).map(|(_, is_alone)| *is_alone).peekable();
            other.lacks_one = lacked.peek().is_some();
            other.can_have = lacked.all(|is_alone| is_alone);
            other.held = other.snapshot.held_spots();
        }
    }

    /// Whether the program has taken the entity at `spot` out of `list` whichever copy it is.
    pub(crate) fn had(&self, list: &List, spot: &Spot) -> bool {
        self.is_whole(list) && self.those_of(list).filter(|other| other.may_be_of(list)).all(|other| other.held.contains(spot))
    }

    /// Whether the program got `list` as a whole whichever copy it is.
    pub(crate) fn is_whole(&self, list: &List) -> bool {
        let is_known = list.is_loaded || self.forgotten.contains(list.position);
        is_known && self.those_of(list).all(|other| other.snapshot.whole.contains(list.position))
    }

    /// The copies that can have `list`.
    fn those_of<'a>(&'a self, list: &'a List) -> impl Iterator<Item = &'a Other> {
        self.copies.iter().filter(|other| other.is_here || (!list.is_loaded && other.can_have))
    }
}

struct Other {
    snapshot: Arc<Snapshot>,
    /// Whether it was at the place of the entity in the graph.
    is_here: bool,
    /// Whether the entity is as much like it, or its own columns are even more.
    is_as_close: bool,
    /// Whether it lacks one of those in the navigations of the entity, and whether the program can have put all
    /// of these into it.
    lacks_one: bool,
    can_have: bool,
    /// What was in its navigations, where that matters.
    held: HashSet<Spot>,
}

impl Other {
    fn new(snapshot: Arc<Snapshot>, is_as_close: bool) -> Self {
        Other {
            snapshot,
            is_here: false,
            is_as_close,
            lacks_one: false,
            can_have: false,
            held: HashSet::new(),
        }
    }

    /// Whether `list` may be one of this copy, which has lost nothing then that it never held. What is still in
    /// the list tells that it is not, when the entity is less like this copy and the program has put nothing into it.
    fn may_be_of(&self, list: &List) -> bool {
        self.is_here || self.is_as_close || self.lacks_one || !list.has_kept
    }
}

/// Those entities in the navigations of another one that the program only got with others, and that were in one of
/// its copies.
struct Came<'a> {
    rows: &'a HashMap<RowId, KnownRow>,
    /// The values of the other one.
    values: Vec<Value>,
    had: HashMap<Spot, Vec<&'a Snapshot>>,
    entities: HashSet<Spot>,
}

impl<'a> Came<'a> {
    fn of<E: EntityValues>(entity: &E, copies: &'a Copies, rows: &'a HashMap<RowId, KnownRow>) -> Self {
        let mut had: HashMap<Spot, Vec<&Snapshot>> = HashMap::new();
        for related in copies.iter().flat_map(|copy| &copy.related) {
            had.entry(related.spot()).or_default().push(&*related.snapshot);
        }
        let mut came = Came {
            rows,
            values: entity.values(),
            had,
            entities: HashSet::new(),
        };
        entity.visit_related(&mut came);
        came
    }

    /// How many of them `snapshot` never had.
    fn missing_in(&self, snapshot: &Snapshot) -> usize {
        if self.entities.is_empty() { 0 } else { self.entities.difference(&snapshot.had_spots()).count() }
    }
}

impl RelatedVisitor for Came<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, _: Memory, entities: impl Iterator<Item = &'e T>) {
        for values in entities.map(EntityValues::values) {
            let Some(row) = RowId::of::<T>(&values).filter(|row| self.rows.get(row).is_some_and(|known| !known.is_alone)) else {
                continue;
            };
            let spot = (position, row.into_key());
            // One with another foreign key than its holder comes from elsewhere, unless it was already so.
            let is_linked = link.entity.iter().zip(link.related).all(|(&own, &other)| is_same(&self.values[own], &values[other]));
            if self.had.get(&spot).is_some_and(|had| is_linked || had.iter().any(|had| had.own_distance(&[], &values) == 0)) {
                self.entities.insert(spot);
            }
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
        let (time, has_lists) = (snapshot.time, snapshot.whole != Lists::default());
        let copies = self.record(row, snapshot, None);
        copies.loaded = time;
        if has_lists {
            copies.filled = time;
        }
    }

    /// Records that `load` has put more into the entity of `row`, which is as `snapshot` now. It was the copy with the
    /// number `before`, `None` when that is not known. The program may still have a clone of that.
    pub(crate) fn load_more(&mut self, row: RowId, snapshot: Snapshot, before: Option<u64>) {
        if let Some(copies) = self.seen.get_mut(&row) {
            copies.past.extend(before);
        } else {
            self.unseen.insert(row.clone());
        }
        self.record(row, Arc::new(snapshot), None);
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
                past: Vec::new(),
                originals: Vec::new(),
                loaded: 0,
                filled: 0,
                forgotten: Forgotten {
                    time: 0,
                    whole: Lists::ALL,
                    is_partial: false,
                },
            }),
        }
    }

    /// Whether a snapshot of the entity of `row` is of use: it holds others, or could in its lists, or it is
    /// another copy of one that a graph has.
    pub(crate) fn needs(&self, row: &RowId, snapshot: &Snapshot) -> bool {
        !snapshot.related.is_empty() || !snapshot.places.is_empty() || (!self.is_empty() && (self.seen.contains_key(row) || self.holders.contains_key(row)))
    }

    /// Whether the entity of `row` was given on its own at another place in memory than that of `snapshot`, the
    /// same copy.
    pub(crate) fn has_moved(&self, row: &RowId, snapshot: &Snapshot) -> bool {
        let is_elsewhere = |seen: &Arc<Snapshot>| seen.copy == snapshot.copy && seen.is_alone && seen.address != 0 && seen.address != snapshot.address;
        self.seen.get(row).is_some_and(|copies| copies.iter().any(is_elsewhere))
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
            self.gone.insert(row.clone(), next_time());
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

    /// Whether the context deleted the row of the entity that was `before`, or no longer tracks it. A new one
    /// with the same key that came later is not gone, also when it does not wait in the queue any more.
    pub(crate) fn is_gone(&self, row: &RowId, before: Option<&Before>) -> bool {
        let is_old = |since: &u64| before.is_none_or(|before| before.snapshot.number == 0 || before.snapshot.since < *since);
        self.gone.get(row).is_some_and(is_old)
    }

    /// Whether a save has added the entity without a key that has this number.
    pub(crate) fn is_written(&self, number: u64) -> bool {
        self.written.contains_key(&number)
    }

    /// Records that the graph of the entity of `row` has an entity of `table` without the key that a save
    /// generated for it, until `forget_missing_key`.
    pub(crate) fn miss_key(&mut self, row: Option<RowId>, table: &'static str) {
        self.unassigned.insert(row, Missing { table, defaults: None });
    }

    /// Records the same of an entity of `table` that may be without the defaults that its row has got.
    pub(crate) fn miss_defaults(&mut self, row: Option<RowId>, table: &'static str, defaults: KeySlot) {
        self.unassigned.insert(row, Missing { table, defaults: Some(defaults) });
    }

    /// Records that the last call was given the entity of `row` with its defaults.
    pub(crate) fn forget_missing_defaults(&mut self, row: &Option<RowId>) {
        if self.unassigned.get(row).is_some_and(|missing| missing.defaults.is_some()) {
            self.unassigned.remove(row);
        }
    }

    pub(crate) fn forget_missing_key(&mut self, row: &Option<RowId>) {
        if !self.unassigned.is_empty() {
            self.unassigned.remove(row);
        }
    }

    /// Fails when `add` or `update` was given an entity without the key that a save generated for it, or
    /// `update` one without another that cannot be without it.
    pub(crate) fn check(&self) -> Result<(), QueryError> {
        // `assign_key` tells that the entity was the one that was added, so it had not changed there.
        let is_missing = |missing: &&Missing| missing.defaults.as_ref().is_none_or(|slot| !slot.is_assigned());
        if let Some(Missing { table, defaults }) = self.unassigned.values().find(is_missing) {
            return Err(if defaults.is_none() { QueryError::KeyNotAssigned { table } } else { QueryError::DefaultsNotAssigned { table } });
        }
        let refused = self.severed.values().find_map(|severed| match severed.outcome {
            Outcome::Refused { table, principal } => Some(QueryError::Severed { table, principal }),
            Outcome::Deleted(_) | Outcome::Unlinked(_) => None,
        });
        refused.map_or(Ok(()), Err)
    }

    /// Whether a rollback has put `row` back since `time`.
    pub(crate) fn is_put_back(&self, row: &RowId, time: u64) -> bool {
        self.resets.get(row).is_some_and(|reset| reset.is_rollback && reset.time > time)
    }

    /// Records that a save has written the changes `saved`, while those `queued` came later.
    pub(crate) fn finish_save(&mut self, saved: &[Change], queued: &[Change], levels: usize) {
        let in_use: HashSet<u64> = queued.iter().map(|change| change.lineage().holder).filter(|number| *number != 0).collect();
        self.holders.retain(|_, number| in_use.contains(number));
        self.held.clear();
        self.loaded_into_new.clear();
        self.severed.retain(|_, severed| match severed.outcome {
            Outcome::Deleted(number) | Outcome::Unlinked(number) => queued.iter().any(|change| change.lineage().number == number),
            Outcome::Refused { .. } => true,
        });
        if self.seen.is_empty() && in_use.is_empty() {
            return;
        }
        for change in saved {
            let (Some(queued), Some(row)) = (change.queued_row(), change.row()) else {
                self.written.insert(change.lineage().number, levels);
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

    /// Records the end of the level with this number and those in it, the transaction being the first, and
    /// whether the database kept what was written since.
    pub(crate) fn end_levels(&mut self, first: usize, kept: bool) {
        self.written.retain(|_, level| kept || *level < first);
        self.written.values_mut().for_each(|level| *level = (*level).min(first - 1));
    }

    /// What the program had of `entity`, which has the row `row`: the copy that it is most like, and the
    /// last one of these. `None` when that is one that the context has not seen, as far as it can tell from
    /// what is `known` of the row. `address` is where the entity is in memory when it was given on its own. In
    /// a list it moves, so that this tells nothing, and is `0`.
    pub(crate) fn closest<E: EntityValues>(&self, row: &RowId, entity: &E, address: usize, rows: &HashMap<RowId, KnownRow>) -> Option<Before> {
        let copies = self.seen.get(row)?;
        let unseen = self.unseen_copy::<E>(row, rows.get(row));
        if copies.earlier.is_empty() && copies.originals.is_empty() && unseen.is_none() {
            return self.before(&copies.last, row);
        }
        // The memory in which a query returned a list tells the most, wherever the entity is by now. When several
        // have been there, it is the last one. Then what is in the navigations of the entity, if it only came with
        // one of them: one comes last that never had it. Then what has changed. One that was given at another
        // address must have moved, which counts as much as if all its columns had changed, while the entities of a
        // list often move, and the memory of a list tells that it has. Of those that are as close, one comes first
        // with a list in the same memory, and then one that was at the same address, unless a query has returned
        // another one since. Then one comes last that has new entities which are not here: these are not to be lost
        // when it is not certain that the program has taken them out. When nothing else tells, the address does all
        // the same.
        let is_told = |snapshot: &Snapshot| address != 0 && snapshot.address != 0;
        let is_there = |snapshot: &Snapshot| is_told(snapshot) && snapshot.address == address && snapshot.time > copies.loaded;
        let overview = Overview { rows, seen: &self.seen };
        // The one that the program has reloaded has the values of that.
        let values = entity.values();
        let reset = self.resets.get(row).and_then(|reset| Some((reset.time, reset.values.as_ref()?.iter().zip(&values).filter(|(one, other)| !is_same(one, other)).count())));
        let distance = |snapshot: &Snapshot| {
            let distance = snapshot.distance_among(entity, overview);
            let own = reset.filter(|(time, _)| *time > snapshot.since).map_or(distance.own, |(_, own)| distance.own.min(own));
            Distance { own, ..distance }
        };
        let originals = copies.originals.iter().map(|snapshot| (snapshot, distance(snapshot))).filter(|(_, distance)| distance.loaded > 0);
        let known: Vec<(&Arc<Snapshot>, Distance)> = copies.at(address).map(|snapshot| (snapshot, distance(snapshot))).chain(originals).collect();
        let last_loaded = known.iter().filter(|(_, distance)| distance.loaded > 0).map(|(snapshot, _)| snapshot.time).max();
        // Where the program's copy is known to have been, one from before a load was not.
        let is_any_told = copies.iter().any(|snapshot| is_told(snapshot) && !copies.is_past(snapshot));
        let rank = |snapshot: &Snapshot, distance: &Distance, moving: usize, came: Option<&Came<'_>>| {
            let is_loaded = distance.loaded > 0 && Some(snapshot.time) == last_loaded;
            let is_in_place = distance.is_full || (distance.is_in_place && snapshot.time >= copies.filled);
            let missing = came.map_or(0, |came| came.missing_in(snapshot));
            let was_there = is_told(snapshot) && snapshot.address == address;
            let has_moved = if copies.is_past(snapshot) { is_any_told } else { is_told(snapshot) && !was_there };
            let moved = if has_moved && snapshot.is_alone && !is_in_place { moving } else { 0 };
            (!is_loaded, missing, distance.doubt() + moved, !is_in_place, !is_there(snapshot), distance.gone, !was_there)
        };
        // It has not come to the address of another one by itself.
        let unseen = unseen.filter(|_| !copies.iter().any(|snapshot| is_there(snapshot))).map(|unseen| (unseen.distance_among(entity, overview), unseen));
        // The closest one, and whether that is one that the context has not seen.
        let closest = |came: Option<&Came<'_>>| {
            let (snapshot, distance) = known.iter().min_by_key(|(snapshot, distance)| rank(snapshot, distance, E::COLUMNS.len(), came))?;
            let is_unseen = unseen.as_ref().is_some_and(|(unlike, unseen)| rank(unseen, unlike, 0, came) < rank(snapshot, distance, 0, came));
            Some((*snapshot, is_unseen, distance.foreign))
        };
        let (mut snapshot, mut is_unseen, foreign) = closest(None)?;
        if is_unseen || foreign > 0 {
            // It holds one that this copy never had.
            (snapshot, is_unseen, _) = closest(Some(&Came::of(entity, copies, rows)))?;
        }
        self.before(snapshot, row).filter(|_| !is_unseen)
    }

    /// The copies that `entity`, which has the row `row`, may be as well as the one that it seems to be, and
    /// that was `before`. `None` when there is no other one.
    pub(crate) fn others<E: EntityValues>(&self, row: &RowId, entity: &E, before: &Before, rows: &HashMap<RowId, KnownRow>) -> Option<Others> {
        let known = rows.get(row);
        let is_same_copy = |other: &Snapshot| other.copy == before.snapshot.copy || other.copy == before.copy();
        // Its place in a graph tells the most: only a later copy may have come there.
        let here = before.here.as_ref().map(|here| &here.snapshot);
        let is_here = before.is_same_place || here.is_some_and(|here| [before.snapshot.copy, before.snapshot.origin].contains(&here.copy));
        let overview = Overview { rows, seen: &self.seen };
        let mut distance = None;
        let mut distance = || *distance.get_or_insert_with(|| before.snapshot.distance_among(entity, overview));
        // A list that was not loaded there, or later, has only got what the program has put into it.
        let was_here = here.filter(|_| !is_here).map(|here| here.with_loads_of(&before.snapshot).map_or_else(|| Arc::clone(here), Arc::new));
        let was_here = was_here.filter(|here| !before.snapshot.whole.are_in(here.whole) || here.distance_among(entity, overview).doubt() <= distance().doubt());
        let was_here = was_here.map(|here| Other {
            is_here: true,
            ..Other::new(here, true)
        });
        let mut others: Vec<Other> = was_here.into_iter().collect();
        let mut forgotten_lists = Lists::ALL;
        let time = before.snapshot.time;
        if let Some(copies) = self.seen.get(row) {
            for other in copies.iter().filter(|other| other.is_alone && !is_same_copy(other)) {
                // One that was given just before a query has the same time as the entities in the lists of that.
                if is_here && other.time <= time {
                    continue;
                }
                let (unlike, distance) = (other.distance_among(entity, overview), distance());
                // The program does not change the row version, so that the entity cannot be one with another one.
                if !unlike.has_other_version() || distance.has_other_version() {
                    let is_as_close = unlike.doubt() <= distance.doubt() || unlike.own < distance.own;
                    others.push(Other::new(Arc::clone(other), is_as_close));
                }
            }
            // Nothing tells the columns of those that the context has only counted.
            let unseen = self.unseen_copy::<E>(row, known).filter(|_| !is_here);
            others.extend(unseen.map(|unseen| Other::new(Arc::new(unseen), true)));
            let forgotten = Some(&copies.forgotten).filter(|forgotten| forgotten.time > if is_here { time } else { 0 });
            if let Some((forgotten, known)) = forgotten.zip(known) {
                if forgotten.is_partial {
                    forgotten_lists = forgotten.whole;
                }
                let other = Snapshot {
                    whole: forgotten.whole,
                    ..Snapshot::queued::<E>(Arc::clone(&known.values), Vec::new())
                };
                others.push(Other::new(Arc::new(other), true));
            }
        }
        (!others.is_empty()).then_some(Others {
            copies: others,
            forgotten: forgotten_lists,
        })
    }

    /// The entities that the navigation at `position` held in one of the copies of the entity of `row`.
    pub(crate) fn held_at(&self, row: &RowId, position: usize) -> Vec<Related> {
        let related = self.seen.get(row).into_iter().flat_map(Copies::iter).flat_map(|copy| &copy.related);
        related.filter(|related| related.navigation == position && !related.is_earlier).cloned().collect()
    }

    /// A copy of the entity of `row` that held no others when a query returned it, if there is one.
    fn unseen_copy<E: EntityValues>(&self, row: &RowId, known: Option<&KnownRow>) -> Option<Snapshot> {
        let known = known.filter(|_| self.unseen.contains(row))?;
        Some(Snapshot::queued::<E>(Arc::clone(&known.values), Vec::new()))
    }

    /// The same for an entity at the place `here` of a graph. It may have been given on its own or in another
    /// place since, so that a later snapshot is what the program had last. `address` is where it is in memory,
    /// `0` when that does not tell.
    pub(crate) fn closest_here<E: EntityValues>(&self, here: &Related, row: &RowId, entity: &E, address: usize) -> Option<Before> {
        let first = &here.snapshot;
        let mut all: Vec<Arc<Snapshot>> = Vec::new();
        for later in self.seen.get(row).into_iter().flat_map(Copies::iter).filter(|later| later.time > first.time) {
            all.push(Arc::clone(later));
            // `load` was only given the entity on its own, and did not see that it was here.
            all.extend(first.with_loads_of(later).map(|loaded| Arc::new(Snapshot { copy: later.copy, ..loaded })));
        }
        let closest = if all.is_empty() {
            Arc::clone(first)
        } else {
            // The memory of the lists that queries have returned tells the most. New entities only tell between
            // those that are the same otherwise, since the program adds them. Of those that are as close, what was
            // here comes after the same copy, and after where the entity was before it came back. What the entity
            // does not hold tells the least, as another copy may never have had that.
            let rank = |snapshot: &Arc<Snapshot>| {
                let distance = snapshot.distance(entity);
                let is_this = here.is_earlier || (address != 0 && snapshot.address == address && snapshot.is_alone);
                let place = if Arc::ptr_eq(snapshot, first) { 1 } else if is_this { 0 } else { 2 };
                (Reverse(distance.loaded), distance.own + distance.changed, distance.new, place, distance.left + distance.gone)
            };
            // What was here before a load is not, when that was given the entity here.
            if !all.iter().any(|later| later.loaded_at == address && address != 0) {
                all.push(Arc::clone(first));
            }
            all.into_iter().filter(|snapshot| !snapshot.is_partial).min_by_key(rank)?
        };
        if closest.is_partial {
            return None;
        }
        Some(Before {
            here: Some(here.clone()),
            is_same_place: address != 0 && closest.address == address && closest.is_alone,
            ..self.before(&closest, row)?
        })
    }

    /// What the program had of the entity of `row`, of which `snapshot` was taken. `None` when that no
    /// longer counts.
    fn before(&self, snapshot: &Arc<Snapshot>, row: &RowId) -> Option<Before> {
        let reset = self.resets.get(row).filter(|reset| reset.time > snapshot.since);
        Some(Before {
            snapshot: Arc::clone(snapshot),
            reset: match reset {
                Some(reset) => Some(Arc::clone(reset.values.as_ref()?)),
                None => None,
            },
            is_rolled_back: reset.is_some_and(|reset| reset.is_rollback),
            here: None,
            is_same_place: false,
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
    /// Whether the program has given the entity on its own since then, from the same place in memory.
    pub(crate) is_same_place: bool,
}

impl Before {
    /// The number of the copy, which its place in the graph tells when it has one.
    pub(crate) fn copy(&self) -> u64 {
        self.here.as_ref().map_or(self.snapshot.copy, |here| here.snapshot.copy)
    }

    /// The number that it had before `load` put something into it, which its place tells as well.
    pub(crate) fn origin(&self) -> u64 {
        self.here.as_ref().map_or(self.snapshot.origin, |here| here.snapshot.copy)
    }

    /// The values that the program had, with the keys that it got. It has received those of `reload`, but not what a
    /// rollback has made of the row.
    pub(crate) fn values(&self) -> Arc<[Value]> {
        let reloaded = self.reset.as_ref().filter(|_| !self.is_rolled_back);
        Arc::clone(reloaded.unwrap_or(&self.snapshot.values))
    }

    /// Whether the program has not changed the column at `position`.
    pub(crate) fn had(&self, position: usize, given: &Given) -> bool {
        match &self.reset {
            Some(values) => is_same(&values[position], given.own(position)) || is_same(&values[position], &given.values[position]),
            None => self.snapshot.had(position, given.own(position)),
        }
    }

    /// Whether the entity comes back to a list, to whose entity it refers with the foreign key in `columns`:
    /// the list did not have it when the context last saw that, or another one had it since. It comes from
    /// elsewhere too when it refers to another entity as its row does, which `is_saved` tells.
    pub(crate) fn comes_back(&self, columns: &[usize], given: &Given, is_saved: impl FnOnce() -> bool) -> bool {
        let had = |snapshot: &Snapshot| columns.iter().all(|&column| snapshot.had(column, given.own(column)));
        let was_elsewhere = || (self.snapshot.holder_key == columns && had(&self.snapshot)) || is_saved();
        self.here.as_ref().is_some_and(|here| here.is_earlier || (!had(&here.snapshot) && was_elsewhere()))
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
