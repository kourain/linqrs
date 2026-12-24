//! The way of `add` and `update` through the navigations of an entity, as Entity Framework goes through
//! a graph. New entities are added, and get the keys of those that they refer to. Of the others, what the
//! program has changed since the context last saw them is updated.
//!
//! The entities are copies, which nothing ties to the context. So it compares each one with what the same
//! place of the graph held before, and not with what it knows of the row: a copy from before a change
//! that another one made must not take that back. An entity without a key is one that waits in the queue
//! when the last call queued it at this place.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use super::change::{Lineage, is_written, next_number};
use super::copies::{Before, Graphs};
use super::entity::assert_key;
use super::navigation::{Link, RelatedVisitor};
use super::snapshot::{ByKey, ByValues, Distance, EntityType, Generated, Given, Key, KeySlot, Related, Slot, Snapshot, next_copy, next_time};
use super::tracker::{RowId, Standing, Tracker, is_unnumbered};
use super::value::{ValueKey, is_empty, is_same};
use super::{Added, Change, EntityValues, Updated, Value};

/// The `add` of a source that only queues changes, which this returns.
///
/// # Panics
///
/// Panics when an entity refers to a new one whose key the database generates: nothing would put the
/// real key in place of the temporary one.
pub(crate) fn untracked_add<E: EntityValues>(entity: &E) -> (Added<E>, Vec<Change>) {
    let mut tracker = Tracker::default();
    let mut added = tracker.add(entity);
    if is_unnumbered::<E>(&entity.values()) {
        added = added.without_temporary_key();
    }
    (added, untracked(tracker))
}

/// The same for `update`.
pub(crate) fn untracked_update<E: EntityValues>(entity: &E) -> (Updated<E>, Vec<Change>) {
    let mut tracker = Tracker::default();
    (tracker.update(entity), untracked(tracker))
}

fn untracked(tracker: Tracker) -> Vec<Change> {
    let refers_to_new = tracker.changes().iter().flat_map(Change::references).any(|reference| tracker.adds(reference));
    assert!(
        !refers_to_new,
        "the source of the table only queues changes, so it cannot give the key of a new entity to those that refer to it: add them once it has one"
    );
    tracker.into_changes()
}

// The way through a graph

impl Tracker {
    /// Queues an insert of `entity` and of the new entities in its navigations. With the temporary key of
    /// a row that waits to be added, it is that row, as Entity Framework has one entry for an entity, and
    /// takes its place with all that came with it.
    pub(crate) fn add<E: EntityValues>(&mut self, entity: &E) -> Added<E> {
        let given = self.values_of(entity);
        let replaced = self.replaced_insert::<E>(&given.values).filter(|number| *number != 0);
        if !has_navigations(entity) {
            let Given { values, keys, .. } = given;
            let lineage = Lineage {
                number: replaced.unwrap_or_else(next_number),
                ..Lineage::default()
            };
            let change = self.with_keys(Change::insert_values::<E>(values)).of(lineage);
            let (key, queued) = (change.returning_slot().cloned(), change.queued_row().and_then(RowId::number));
            let values = change.values().filter(|_| !keys.is_empty()).cloned();
            self.queue_with_keys(change);
            return Added::new(key, queued, values.map(|values| Arc::new(Snapshot::queued::<E>(values, keys))));
        }
        let row = RowId::of::<E>(&given.values).filter(|_| !is_unnumbered::<E>(&given.values));
        let mut pass = Pass::new(self, row);
        pass.again.extend(replaced);
        let inserted = pass.insert(entity, given, replaced, false, None);
        pass.finish();
        Added::new(inserted.key, inserted.queued, Some(inserted.snapshot))
    }

    /// Queues an update of `entity`: the columns that changed when the context knows its row, and nothing
    /// when none did, or else every column. The new entities in its navigations are added, and those that
    /// have changed are updated.
    pub(crate) fn update<E: EntityValues>(&mut self, entity: &E) -> Updated<E> {
        const { assert_key::<E>() };
        let mut given = self.values_of(entity);
        // One without its key has no row, which the save finds out.
        let is_alone = is_unnumbered::<E>(&given.values) || (self.graphs.is_empty() && !holds_others(entity));
        if is_alone || !has_navigations(entity) {
            self.graphs.closest_alone(entity, &mut given);
            let Given { values, keys, .. } = given;
            let snapshot = (!keys.is_empty()).then(|| Arc::new(Snapshot::queued::<E>(values.clone().into(), keys)));
            return Updated::new(self.update_to::<E>(values, None, Lineage::default()), snapshot);
        }
        complete_key(self, entity, &mut given, None);
        let before = self.graphs.closest_alone(entity, &mut given);
        let row = RowId::of::<E>(&given.values).expect("the entity has a key");
        let mut pass = Pass::new(self, Some(row.clone()));
        let (version, snapshot) = pass.update(entity, given, &row, before, None, false);
        pass.finish();
        Updated::new(version, Some(snapshot))
    }

    /// How the queue knows the entity of `row`.
    fn place_of<'a>(&self, row: &'a RowId) -> Place<'a> {
        match self.insert_number(row) {
            0 => Place::Row(row),
            number => Place::New(number),
        }
    }

    /// The number of the entity at `place`, `0` when it holds none that waits.
    fn number_of(&self, place: Place<'_>) -> u64 {
        match place {
            Place::New(number) => number,
            Place::Row(row) => self.graphs.number_of(row),
        }
    }

    /// The same for one that is about to hold one.
    fn number_for(&mut self, place: Place<'_>) -> u64 {
        match place {
            Place::New(number) => number,
            Place::Row(row) => self.graphs.number_for(row),
        }
    }
}

/// How the entities that wait to be added find the one that holds them.
#[derive(Clone, Copy, Hash)]
enum Place<'a> {
    /// It is new itself, and its insert has this number.
    New(u64),
    /// It has a row.
    Row(&'a RowId),
}

/// An entity on the way through the navigations.
struct Stop<'a> {
    table: &'static str,
    place: Place<'a>,
    /// The way to it, `None` for the entity that the call was given.
    step: Option<&'a Step<'a>>,
    /// Whether an entity with a key that the context does not know is new, as for `Add` of Entity
    /// Framework. For its `Update`, such an entity has a row.
    adds: bool,
    /// Whether it, or one on the way to it, has a row and was not at this place before. It may be a copy
    /// from before a save, which lacks the keys of what the save added below it.
    is_from_elsewhere: bool,
}

impl Stop<'_> {
    /// The stops from this one back to the entity that the call was given.
    fn back(&self) -> impl Iterator<Item = &Stop<'_>> {
        std::iter::successors(Some(self), |stop| stop.step.map(|step| step.holder))
    }

    /// What stands for the way that leads here, from each of these stops on. A graph can hold more than one
    /// copy of an entity with a row, and each has its own way.
    fn ways(&self) -> Vec<u64> {
        let mut hasher = DefaultHasher::new();
        let mut ways = Vec::new();
        for stop in self.back() {
            stop.place.hash(&mut hasher);
            ways.push(hasher.finish());
            stop.step.map(|step| step.navigation).hash(&mut hasher);
        }
        ways
    }
}

/// The way from one entity, the holder, over a navigation to the next one.
struct Step<'a> {
    holder: &'a Stop<'a>,
    navigation: usize,
    link: Link,
    /// The holder, when the next entity refers to it.
    principal: Option<Principal<'a>>,
}

impl Step<'_> {
    /// Whether the navigation with `link` to one `T`, from the entity to which this leads, is the other
    /// side of this one, so that it stands for the holder.
    fn is_back<T: EntityValues>(&self, link: Link) -> bool {
        let is_same_key = (link.entity, link.related) == (self.link.related, self.link.entity) && link.on_dependent != self.link.on_dependent;
        link.single && is_same_key && T::TABLE == self.holder.table
    }
}

/// An entity as those that refer to it need it.
#[derive(Clone, Copy)]
pub(crate) struct Principal<'a> {
    entity: &'static EntityType,
    values: &'a Arc<[Value]>,
    keys: &'a [Key],
}

impl<'a> Principal<'a> {
    fn new<E: EntityValues>(values: &'a Arc<[Value]>, keys: &'a [Key]) -> Self {
        Principal {
            entity: EntityType::of::<E>(),
            values,
            keys,
        }
    }

    fn of(snapshot: &'a Snapshot) -> Self {
        Principal {
            entity: snapshot.entity,
            values: &snapshot.values,
            keys: &snapshot.keys,
        }
    }

    /// Puts the key of this one into the foreign key of another one, in the columns at the positions
    /// `columns`.
    fn refer(&self, columns: &[usize], given: &mut Given) {
        if columns.iter().any(|column| given.holder_key.contains(column)) {
            given.holder_key = &[];
        }
        for (&column, &position) in columns.iter().zip(self.entity.key) {
            let generated = self.keys.iter().find(|key| key.position == position).and_then(|key| key.generated.clone());
            if let Some(generated) = &generated {
                generated.slot.share();
            }
            given.put(column, self.values[position].clone(), generated);
        }
    }

    /// Whether an entity with `values` has the same key.
    fn has_key(&self, values: &[Value]) -> bool {
        self.is_key(self.entity.key, values)
    }

    /// Whether `values` have its key in the columns at the positions `columns`.
    pub(crate) fn is_key(&self, columns: &[usize], values: &[Value]) -> bool {
        columns.iter().zip(self.entity.key).all(|(&column, &position)| is_same(&self.values[position], &values[column]))
    }

    /// The snapshot of a `T` with the values `given` that stands for this one, and gets the same keys when
    /// it is a copy.
    fn stand_in<T: EntityValues>(&self, given: Given) -> Arc<Snapshot> {
        let is_same = |(position, value)| self.keys.iter().any(|key| key.position == position) || is_same(value, &given.values[position]);
        let has_same_key = is_unnumbered::<T>(&given.values) || self.has_key(&given.values);
        if T::COLUMNS != self.entity.columns || !has_same_key || !self.values.iter().enumerate().all(is_same) {
            return only::<T>(given);
        }
        let keys = self.keys.iter().map(|key| Key {
            own: given.own(key.position).clone(),
            ..key.clone()
        });
        Arc::new(Snapshot::queued::<T>(Arc::clone(self.values), keys.collect()))
    }
}

/// A change in the queue of an entity that a navigation holds.
#[derive(Clone)]
struct Held {
    lineage: Lineage,
    /// The key of a new one that the database generates.
    generated: Option<Generated>,
    values: Arc<[Value]>,
    /// The row of one that moved to the new entity that holds it. `None` for a new one.
    moved: Option<RowId>,
    /// Whether the running save writes it.
    is_written: bool,
    /// What the last call was given of a new one at the same place.
    last: Option<Arc<Snapshot>>,
}

impl Held {
    fn of(change: &Change, is_written: bool) -> Option<Self> {
        Some(Held {
            lineage: change.lineage(),
            generated: change.generated(),
            values: Arc::clone(change.values()?),
            moved: if change.is_insert() { None } else { change.queued_row().cloned() },
            is_written,
            last: None,
        })
    }

    /// Its values, without the keys that it has got.
    fn own_values<T: EntityValues>(&self) -> Vec<ValueKey> {
        others_than_keys::<T>(|position| &self.values[position])
    }
}

/// The same for an entity that is given: only its keys tell it from one of the queue that is the same.
fn without_keys<T: EntityValues>(given: &Given) -> Vec<ValueKey> {
    others_than_keys::<T>(|position| given.own(position))
}

fn others_than_keys<'a, T: EntityValues>(value: impl Fn(usize) -> &'a Value) -> Vec<ValueKey> {
    let is_key = |position: usize| T::KEY.contains(&position) || T::FOREIGN_KEYS.iter().any(|key| key.columns.contains(&position));
    (0..T::COLUMNS.len()).map(|position| ValueKey(if is_key(position) { Value::Null } else { value(position).clone() })).collect()
}

/// How many pairs of new entities and those in the queue are compared to find out which is which.
const MOST_PAIRS: usize = 4096;

/// How many entities are remembered that a list held at some time.
const MOST_EARLIER: usize = 1000;

/// What the context has found out about an entity of a navigation.
enum Found {
    /// It has no key, and nothing in the queue is it.
    New,
    /// It is new and waits in the queue.
    Waiting(Held),
    /// It has no key, but a save has added it.
    Saved(Arc<Snapshot>),
    /// It has no key, and it is not new either: its holder comes from elsewhere, where it was saved, or
    /// had it already when it came from there.
    Known(Arc<Snapshot>),
    /// The navigation held it before, and this is what the program had of it, when that still counts.
    Here(Option<Before>),
    /// The navigation did not hold it before.
    Elsewhere,
}

/// One call of `add` or `update`.
struct Pass<'t> {
    tracker: &'t mut Tracker,
    /// The row of the entity that the call was given, when that has a key.
    row: Option<RowId>,
    /// The first number of an entity that this call adds.
    first: u64,
    /// The number of changes that this call has found.
    changes: usize,
    /// What the queue has of the entities in navigations, by the numbers of those that hold them.
    held: HashMap<u64, Vec<Held>>,
    /// Whether that has those of earlier calls, which are looked up for the first one that needs them.
    has_earlier: bool,
    /// The numbers of the entities from earlier calls that this one was given again.
    again: HashSet<u64>,
    /// The numbers of those that the entities of the graph held before.
    before: Vec<u64>,
    /// The rows with an insert that takes the place of their earlier changes, and how many this call has
    /// queued of each.
    replaced: HashMap<RowId, usize>,
    /// What the call has seen of the entities with others, and what each was before.
    seen: Vec<(RowId, Arc<Snapshot>, Option<Arc<Snapshot>>)>,
}

struct Inserted {
    key: Option<KeySlot>,
    /// The key in the insert.
    queued: Option<i64>,
    snapshot: Arc<Snapshot>,
}

impl<'t> Pass<'t> {
    fn new(tracker: &'t mut Tracker, row: Option<RowId>) -> Self {
        tracker.graphs.forget_missing_key(&row);
        // Its snapshots are later than all others.
        next_time();
        Pass {
            tracker,
            row,
            first: next_number(),
            changes: 0,
            held: HashMap::new(),
            has_earlier: false,
            again: HashSet::new(),
            before: Vec::new(),
            replaced: HashMap::new(),
            seen: Vec::new(),
        }
    }

    /// Drops what the call has replaced, and what the entities no longer hold.
    fn finish(self) {
        let Pass { tracker, again, before, replaced, seen, .. } = self;
        tracker.drop_replaced(replaced);
        tracker.drop_entities(before.into_iter().filter(|number| !again.contains(number)).collect(), 0);
        for (row, snapshot, before) in seen {
            tracker.graphs.see(row, snapshot, before.as_deref());
        }
    }

    /// Queues the insert of `entity`: after the new entities to which it refers, and before those that
    /// refer to it. With `again`, it is the one with this number that waits to be added, whose place it
    /// takes, and `was_here` tells whether the holder held that already.
    fn insert<E: EntityValues>(&mut self, entity: &E, mut given: Given, again: Option<u64>, was_here: bool, step: Option<&Step<'_>>) -> Inserted {
        let number = again.unwrap_or_else(next_number);
        let stop = Stop {
            table: E::TABLE,
            place: Place::New(number),
            step,
            adds: step.is_none_or(|step| step.holder.adds),
            is_from_elsewhere: false,
        };
        self.changes += 1;
        // What the last call was given.
        let row = again.and_then(|_| RowId::of::<E>(&given.values));
        let before = row.and_then(|row| self.tracker.graphs.closest(&row, entity));
        let mut related = Vec::new();
        entity.visit_related(&mut Principals {
            pass: self,
            stop: &stop,
            given: &mut given,
            before: before.as_ref(),
            was_here,
            linked: &mut Vec::new(),
            related: &mut related,
        });

        let Given { values, mut keys, holder_key } = given;
        let lineage = self.lineage(number, step);
        let change = self.tracker.with_keys(Change::insert_values::<E>(values)).of(lineage);
        let (key, queued) = (change.returning_slot().cloned(), change.queued_row().and_then(RowId::number));
        if let Some((generated, &position)) = change.generated().zip(E::GENERATED.first())
            && !keys.iter().any(|key| key.position == position)
        {
            keys.push(Key {
                position,
                own: Value::Int(0),
                generated: Some(generated),
            });
        }
        let (row, values) = (change.queued_row().cloned(), Arc::clone(change.values().expect("an insert has values")));
        if let Some(step) = step {
            // Another copy of the holder may have the same one, unless that is new itself.
            if matches!(step.holder.place, Place::Row(_)) || self.held.contains_key(&lineage.holder) {
                self.held.entry(lineage.holder).or_default().extend(Held::of(&change, false));
            }
            if let Some(row) = &row {
                match (self.replaced.get_mut(row), again) {
                    // The database refuses two rows with one key.
                    (Some(inserts), None) => *inserts += 1,
                    (None, Some(_)) => drop(self.replaced.insert(row.clone(), 1)),
                    _ => {}
                }
            }
            self.tracker.append(change);
        } else {
            // When it takes the place of another one, it is queued there.
            self.tracker.queue_with_keys(change);
        }

        entity.visit_related(&mut Dependents {
            pass: self,
            stop: &stop,
            principal: Principal::new::<E>(&values, &keys),
            before: before.as_ref(),
            related: &mut related,
        });
        self.leave(&stop);
        let snapshot = Snapshot {
            holder_key,
            copy: before.as_ref().map_or_else(next_copy, Before::copy),
            number: if row.is_none() { number } else { 0 },
            related,
            ..Snapshot::queued::<E>(values, keys)
        };
        let snapshot = Arc::new(snapshot.with_principals_of(before.as_ref().map(|before| &*before.snapshot)));
        if !snapshot.related.is_empty() {
            self.seen.extend(row.map(|row| (row, Arc::clone(&snapshot), before.map(|before| before.snapshot))));
        }
        Inserted { key, queued, snapshot }
    }

    /// Queues the insert of an entity to which `step` leads, and which does not wait to be added yet.
    fn insert_new<T: EntityValues>(&mut self, entity: &T, given: Given, step: &Step<'_>) -> Arc<Snapshot> {
        self.insert(entity, given, None, false, Some(step)).snapshot
    }

    /// Queues an update of `entity`, which has the row `row`, and goes through its navigations. Returns
    /// where its new row version will be, too. With `is_linked`, it refers to the holder from now on.
    fn update<E: EntityValues>(&mut self, entity: &E, mut given: Given, row: &RowId, before: Option<Before>, step: Option<&Step<'_>>, is_linked: bool) -> (Option<KeySlot>, Arc<Snapshot>) {
        let stop = Stop {
            table: E::TABLE,
            place: self.tracker.place_of(row),
            step,
            adds: false,
            is_from_elsewhere: step.is_some_and(|step| step.holder.is_from_elsewhere || before.as_ref().is_none_or(|before| before.here.is_none())),
        };
        let changes = self.changes;
        let mut related = Vec::new();
        let mut linked: Vec<usize> = step.filter(|_| is_linked).map_or(Vec::new(), |step| step.link.related.to_vec());
        entity.visit_related(&mut Principals {
            pass: self,
            stop: &stop,
            given: &mut given,
            before: before.as_ref(),
            was_here: before.as_ref().is_some_and(|before| before.here.is_some()),
            linked: &mut linked,
            related: &mut related,
        });

        // One that moves to a new entity stays where it is when that one is taken back.
        let lineage = match step {
            Some(step) if is_linked && matches!(step.holder.place, Place::New(_)) => self.lineage(next_number(), Some(step)),
            _ => Lineage::default(),
        };
        let changed = before.as_ref().filter(|before| before.here.is_some()).map(|before| {
            let is_changed = |position: &usize| is_written::<E>(*position) && (linked.contains(position) || !before.had(*position, &given));
            (0..E::COLUMNS.len()).filter(is_changed).collect::<Vec<_>>()
        });
        let version = match changed.as_deref() {
            Some([]) => None,
            changed => {
                let queued = self.tracker.changes().len();
                let version = self.tracker.update_to::<E>(given.values.clone(), changed, lineage);
                self.changes += usize::from(changed.is_some() || self.tracker.changes().len() != queued);
                version
            }
        };

        let (values, keys, holder_key): (Arc<[Value]>, _, _) = (given.values.into(), given.keys, given.holder_key);
        entity.visit_related(&mut Dependents {
            pass: self,
            stop: &stop,
            principal: Principal::new::<E>(&values, &keys),
            before: before.as_ref(),
            related: &mut related,
        });
        self.leave(&stop);
        let earlier = before.as_ref().filter(|before| before.reset.is_none()).and_then(|before| before.snapshot.version.clone());
        let snapshot = Snapshot {
            holder_key,
            version: version.clone().or(earlier),
            copy: before.as_ref().map_or_else(next_copy, Before::copy),
            related,
            ..Snapshot::queued::<E>(values, keys)
        };
        let snapshot = Arc::new(snapshot.with_principals_of(before.as_ref().map(|before| &*before.snapshot)));
        // A copy without changes says nothing, and one without others only something when it lacks a key or
        // a graph can have it. The entity that the call was given has all the others in its snapshot.
        let (has_changed, is_root) = (self.changes > changes, step.is_none());
        let is_new = match &before {
            // The place tells which copy it was that a call was given on its own.
            Some(before) => is_root || has_changed || before.snapshot.copy != snapshot.copy || before.snapshot.number_of_related() != snapshot.number_of_related(),
            None => !snapshot.related.is_empty() || !snapshot.keys.is_empty() || (is_root && has_changed && self.tracker.graphs.has_seen_any()),
        };
        if is_new {
            self.seen.push((row.clone(), Arc::clone(&snapshot), before.map(|before| before.snapshot)));
        }
        (version, snapshot)
    }

    /// Queues an entity to which `step` leads.
    fn related<T: EntityValues>(&mut self, entity: &T, mut given: Given, found: Found, step: &Step<'_>, is_linked: bool) -> Arc<Snapshot> {
        let here = match found {
            Found::New => return self.insert_new(entity, given, step),
            Found::Waiting(held) => {
                self.again.insert(held.lineage.number);
                if T::KEY.is_empty() || held.is_written {
                    // It is the same as it was.
                    return Arc::new(Snapshot {
                        number: held.lineage.number,
                        ..Snapshot::given::<T>(given)
                    });
                }
                if let Some(generated) = held.generated {
                    given.take_key(T::GENERATED[0], generated);
                }
                return self.insert(entity, given, Some(held.lineage.number), true, Some(step)).snapshot;
            }
            Found::Saved(saved) => {
                self.tracker.graphs.miss_key(self.row.clone(), T::TABLE);
                return saved;
            }
            Found::Known(known) => return known,
            Found::Here(before) => Some(before),
            Found::Elsewhere => None,
        };
        let Some(row) = RowId::of::<T>(&given.values) else {
            return self.insert_new(entity, given, step);
        };
        let refers = step.principal.is_some();
        match self.tracker.standing(&row) {
            // It is one that had a row, and what is left of it in the graph does not bring that back.
            Standing::Unknown if here.is_some() && self.tracker.graphs.is_gone(&row) => {}
            Standing::Unknown if step.holder.adds || T::GENERATED.is_empty() => return self.insert_new(entity, given, step),
            Standing::Waiting(insert) => {
                let is_held_here = insert.holder != 0 && insert.holder == self.tracker.number_of(step.holder.place);
                let is_given = self.is_given(insert.number);
                if !refers && (is_given || !is_held_here) {
                    return Arc::new(Snapshot::of_reference(entity, given));
                }
                let has_temporary_key = given.keys.iter().any(|key| T::GENERATED.contains(&key.position));
                if is_given && is_held_here && !has_temporary_key {
                    // The holder has two entities with a key that the program chose, which the database refuses.
                    return self.insert_new(entity, given, step);
                }
                if is_given {
                    // The last one counts, with what it holds.
                    self.tracker.drop_held(insert.number);
                    self.held.remove(&insert.number);
                }
                let number = if insert.number == 0 { next_number() } else { insert.number };
                self.again.insert(number);
                return self.insert(entity, given, Some(number), is_held_here, Some(step)).snapshot;
            }
            Standing::Deleted => return Arc::new(Snapshot::of_reference(entity, given)),
            // It comes from elsewhere, and only gives its key.
            Standing::Unknown | Standing::Known if here.is_none() && !refers => return Arc::new(Snapshot::of_reference(entity, given)),
            Standing::Unknown | Standing::Known => {}
        }
        // One that moved to a new holder before is still there.
        let moved = self.held(step.holder.place).iter().find(|held| held.moved.as_ref() == Some(&row)).map(|held| held.lineage.number);
        self.again.extend(moved);
        let before = here.flatten().or_else(|| self.tracker.graphs.closest(&row, entity));
        self.update(entity, given, &row, before, Some(step), is_linked).1
    }

    /// Goes through the entities of the navigation of `step`, with what is found out about each, and returns
    /// those that it no longer holds. `before` is what the program had of the holder.
    fn each<'e, T: EntityValues + 'e>(&mut self, step: &Step<'_>, before: Option<&Before>, entities: impl Iterator<Item = &'e T>, mut visit: impl FnMut(&mut Self, &'e T, Given, Found)) -> Vec<Related> {
        let mut candidates = Candidates::of(before, step.navigation);
        // One without a key that waits in the queue is found there.
        candidates.held.related.retain(|Related { snapshot, .. }| snapshot.number == 0 || self.tracker.graphs.is_written(snapshot.number));
        let is_old_copy = step.holder.is_from_elsewhere && !candidates.held.related.is_empty();
        if !is_old_copy && self.held(step.holder.place).is_empty() {
            for entity in entities {
                let (given, found) = self.find(entity, step, &mut candidates);
                visit(self, entity, given, found);
            }
            return self.left(&candidates);
        }
        let mut items: Vec<(&T, Given, Found)> = Vec::new();
        for entity in entities {
            let (given, found) = self.find(entity, step, &mut candidates);
            items.push((entity, given, found));
        }
        self.find_held(step, &mut items, &mut candidates);
        for (_, given, found) in items.iter_mut().filter(|_| is_old_copy) {
            let saved = match found {
                Found::Saved(saved) => Some(&*saved),
                Found::New => candidates.saved_before(given).filter(|saved| self.is_saved(saved)),
                _ => None,
            };
            if let Some(saved) = saved {
                *found = Found::Known(Arc::clone(saved));
            }
        }
        for (entity, given, found) in items {
            visit(self, entity, given, found);
        }
        self.left(&candidates)
    }

    /// Those of `candidates` that were not found. A new one that has no row, or no longer, is not there at
    /// all.
    fn left(&self, candidates: &Candidates<'_>) -> Vec<Related> {
        let related = &candidates.held.related;
        if candidates.found.len() == related.len() {
            return Vec::new();
        }
        let is_saved = |snapshot: &Snapshot| snapshot.generated_key().is_none_or(|key| key.slot.get().is_some() && self.is_saved(snapshot));
        let is_left = |(position, related): &(usize, &&Related)| !candidates.found.contains(position) && (related.is_earlier || is_saved(&related.snapshot));
        let left = related.iter().enumerate().filter(is_left).map(|(_, related)| Related { is_earlier: true, ..(*related).clone() });
        // Those that have left now are the first ones.
        let held = related.iter().filter(|related| !related.is_earlier).count();
        left.take(held.max(MOST_EARLIER)).collect()
    }

    /// The values of an entity to which `step` leads, and what the navigation knows of it.
    fn find<T: EntityValues>(&mut self, entity: &T, step: &Step<'_>, candidates: &mut Candidates<'_>) -> (Given, Found) {
        let mut given = self.tracker.values_of(entity);
        if let Some(principal) = &step.principal
            && step.link.related.iter().any(|column| T::KEY.contains(column))
        {
            principal.refer(step.link.related, &mut given);
        }
        let found = if complete_key(self.tracker, entity, &mut given, Some(step)) {
            candidates.find(entity, &given, &self.tracker.graphs)
        } else {
            match candidates.unassigned(&given).filter(|saved| self.is_saved(saved)) {
                Some(saved) => Found::Saved(Arc::clone(saved)),
                None => candidates.ignored(&given).map_or(Found::New, |ignored| Found::Known(Arc::clone(ignored))),
            }
        };
        (given, found)
    }

    /// Finds the new ones among `items`, the entities of the navigation of `step`, in the queue: first
    /// those with the same values, and then those that have changed or taken the places of others.
    fn find_held<T: EntityValues>(&mut self, step: &Step<'_>, items: &mut [(&T, Given, Found)], candidates: &mut Candidates<'_>) {
        let held = self.held(step.holder.place).iter().filter(|held| held.lineage.navigation == Some(step.navigation) && held.moved.is_none());
        let mut held: Vec<Option<Held>> = held.cloned().map(Some).collect();
        // Those that the program has given their temporary keys are found by these.
        let keys: HashSet<i64> = items.iter().filter_map(|(_, given, _)| given.generated_at(*T::GENERATED.first()?)).map(|generated| generated.temporary).collect();
        for held in &mut held {
            held.take_if(|held| held.generated.as_ref().is_some_and(|generated| keys.contains(&generated.temporary)));
        }
        let snapshots = candidates.held.related.iter().map(|related| &related.snapshot);
        let last: HashMap<*const Slot, &Arc<Snapshot>> = snapshots.filter_map(|snapshot| Some((Arc::as_ptr(&snapshot.generated_key()?.slot), snapshot))).collect();
        for held in held.iter_mut().flatten() {
            held.last = held.generated.as_ref().and_then(|generated| last.get(&Arc::as_ptr(&generated.slot))).map(|last| Arc::clone(last));
        }
        let is_missing = |found: &Found| matches!(found, Found::New) || (T::KEY.is_empty() && matches!(found, Found::Elsewhere));
        let mut next = 0;
        let mut by_values: Option<ByValues> = None;
        for (_, given, found) in items.iter_mut().filter(|(.., found)| is_missing(found)) {
            // A list mostly keeps its order.
            let is_like = |held: &Held| held.last.as_ref().map_or_else(|| held.own_values::<T>() == without_keys::<T>(given), |last| last.is_like(given));
            let position = if held.get(next).is_some_and(|held| held.as_ref().is_some_and(is_like)) {
                Some(next)
            } else {
                let values = |held: &Held| held.last.as_ref().map_or_else(|| held.own_values::<T>(), |last| last.own_values());
                let by_values = by_values.get_or_insert_with(|| held.iter().enumerate().filter_map(|(position, held)| Some((values(held.as_ref()?), position))).collect());
                let is_left = |position: usize| held[position].is_some();
                by_values.take(&given.own_values(), is_left).or_else(|| by_values.take(&without_keys::<T>(given), is_left))
            };
            if let Some(position) = position {
                *found = held[position].take().map_or(Found::New, Found::Waiting);
                next = position + 1;
            }
        }
        let is_replaced = |held: &Held| held.generated.is_some() && !self.is_given(held.lineage.number) && self.is_same_copy(step.holder, held);
        let mut rest: Vec<Option<Held>> = held.into_iter().flatten().filter(is_replaced).map(Some).collect();
        let new: Vec<usize> = (0..items.len()).filter(|&position| matches!(items[position].2, Found::New)).collect();
        // Each is the one that it is most like, and of those that are alike, the first one. Of many, only
        // their order tells.
        let mut pairs: Vec<((usize, usize), usize, usize)> = if rest.len() * new.len() > MOST_PAIRS {
            (0..rest.len()).zip(new).map(|(held, item)| ((0, 0), held, item)).collect()
        } else {
            let distance = |held: &Option<Held>, item: usize| {
                let Distance { changed, new, gone } = held.as_ref().and_then(|held| held.last.as_ref()).map_or_else(Distance::default, |last| last.distance(items[item].0));
                (changed + gone, new)
            };
            let pairs = rest.iter().enumerate().flat_map(|(position, held)| new.iter().map(move |&item| (position, held, item)));
            pairs.map(|(position, held, item)| (distance(held, item), position, item)).collect()
        };
        pairs.sort_unstable();
        for (_, held, item) in pairs {
            if matches!(items[item].2, Found::New)
                && let Some(held) = rest[held].take()
            {
                items[item].2 = Found::Waiting(held);
            }
        }
        // What has changed since of one that the running save writes is an update.
        for (entity, given, found) in items {
            if let Found::Waiting(Held {
                generated: Some(generated),
                lineage,
                is_written: true,
                ..
            }) = found
            {
                self.again.insert(lineage.number);
                given.take_key(T::GENERATED[0], generated.clone());
                *found = candidates.find(*entity, given, &self.tracker.graphs);
            }
        }
    }

    /// What the queue has of the entities that the one at `place` holds.
    fn held(&mut self, place: Place<'_>) -> &[Held] {
        let number = self.tracker.number_of(place);
        if number != 0 && number < self.first && !self.has_earlier {
            self.has_earlier = true;
            self.held.retain(|holder, _| *holder >= self.first);
            for (change, is_written) in self.tracker.queued().filter(|(change, _)| (1..self.first).contains(&change.lineage().holder)) {
                self.held.entry(change.lineage().holder).or_default().extend(Held::of(change, is_written));
            }
        }
        self.held.get(&number).map_or(&[], Vec::as_slice)
    }

    /// Records what the entity at `stop` held before, once this call has gone through its navigations.
    fn leave(&mut self, stop: &Stop<'_>) {
        let first = self.first;
        let held = self.held(stop.place).iter().filter(|held| !held.is_written && held.lineage.number < first);
        let held: Vec<Held> = held.cloned().collect();
        let left: Vec<u64> = held.iter().filter(|held| self.is_same_copy(stop, held)).map(|held| held.lineage.number).collect();
        self.before.extend(left);
    }

    /// Whether the entity at `stop` is the copy that brought `held` into the queue: the one that the call
    /// was given, or the one at the same place of its graph. The program can have others of an entity with a
    /// row, which need not hold the same.
    fn is_same_copy(&self, stop: &Stop<'_>, held: &Held) -> bool {
        if matches!(stop.place, Place::New(_)) {
            return true;
        }
        // Once a query has returned the entity again, the call may have been given that one.
        if self.row.as_ref().is_some_and(|row| self.tracker.graphs.is_loaded(row)) {
            return false;
        }
        // This call may have been given an entity of the graph of that one. When it is the other way around,
        // the entity may be another copy.
        stop.step.is_none() || stop.ways().last().is_some_and(|way| self.tracker.graphs.has_way(held.lineage.number, *way))
    }

    /// Whether this call was given the entity with this number already.
    fn is_given(&self, number: u64) -> bool {
        number >= self.first || self.again.contains(&number)
    }

    /// Whether the row of an entity that a save has added is still there.
    fn is_saved(&self, snapshot: &Snapshot) -> bool {
        RowId::of_saved(snapshot).is_some_and(|row| self.tracker.has_row(&row))
    }

    /// The lineage of an entity with this number, to which `step` leads.
    fn lineage(&mut self, number: u64, step: Option<&Step<'_>>) -> Lineage {
        let Some(step) = step else {
            return Lineage { number, ..Lineage::default() };
        };
        if let Place::Row(_) = step.holder.place {
            let rows = step.holder.back().filter_map(|stop| match stop.place {
                Place::Row(row) => Some(row),
                Place::New(_) => None,
            });
            self.tracker.graphs.add_way(number, step.holder.ways(), rows);
        }
        Lineage {
            number,
            holder: self.tracker.number_for(step.holder.place),
            navigation: Some(step.navigation),
        }
    }
}

/// The snapshot of an entity that this call does not go through.
fn only<E: EntityValues>(given: Given) -> Arc<Snapshot> {
    Arc::new(Snapshot::given::<E>(given))
}

/// The entities that a navigation held when the context last saw it.
struct Candidates<'a> {
    held: ByKey<'a>,
    /// The positions of those that were found.
    found: HashSet<usize>,
    /// Those that a save has added, and whose key no entity has yet.
    unassigned: Option<Vec<&'a Arc<Snapshot>>>,
    /// The positions of those without a key that no call has queued.
    ignored: Option<VecDeque<usize>>,
    /// The positions of all by their values, for one that has no other identity.
    by_values: Option<ByValues>,
}

impl<'a> Candidates<'a> {
    fn of(before: Option<&'a Before>, navigation: usize) -> Self {
        let related = before.into_iter().flat_map(|before| &before.snapshot.related);
        Candidates {
            held: ByKey::new(related.filter(|related| related.navigation == navigation).collect()),
            found: HashSet::new(),
            unassigned: None,
            ignored: None,
            by_values: None,
        }
    }

    /// Finds `entity`, which has the values `given`, by its key when it has one.
    fn find<T: EntityValues>(&mut self, entity: &T, given: &Given, graphs: &Graphs) -> Found {
        if T::KEY.is_empty() {
            // Another one with the same values is another entity.
            let next = self.held.find(&given.values).filter(|&next| !self.found.contains(&next) && self.held.related[next].snapshot.is_like(given));
            let known = next.map(|next| self.take(next)).or_else(|| self.saved_before(given));
            return known.map_or(Found::Elsewhere, |known| Found::Known(Arc::clone(known)));
        }
        let Some(position) = self.held.find(&given.values) else {
            return Found::Elsewhere;
        };
        self.found.insert(position);
        Found::Here(RowId::of::<T>(&given.values).and_then(|row| graphs.closest_here(self.held.related[position], &row, entity)))
    }

    /// The entity that was like `given` before a save added it, unless it was found already. One without a
    /// key can have got the foreign keys.
    fn saved_before(&mut self, given: &Given) -> Option<&'a Arc<Snapshot>> {
        let by_values = self.by_values.get_or_insert_with(|| {
            let snapshots = self.held.related.iter().map(|related| &related.snapshot).enumerate();
            let values = snapshots.flat_map(|(position, snapshot)| {
                let current = (snapshot.entity.key.is_empty() && !snapshot.keys.is_empty()).then(|| snapshot.current_values());
                [Some(snapshot.own_values()), current].into_iter().flatten().map(move |values| (values, position))
            });
            values.collect()
        });
        let position = by_values.take(&given.own_values(), |position| !self.found.contains(&position))?;
        Some(self.take(position))
    }

    /// The entity with the values `given` that has no key, and that no call has queued.
    fn ignored(&mut self, given: &Given) -> Option<&'a Arc<Snapshot>> {
        let related = &self.held.related;
        let ignored = self.ignored.get_or_insert_with(|| (0..related.len()).filter(|&position| related[position].snapshot.is_ignored()).collect());
        let index = ignored.iter().position(|&position| related[position].snapshot.is_like(given))?;
        let position = ignored.remove(index)?;
        Some(self.take(position))
    }

    fn take(&mut self, position: usize) -> &'a Arc<Snapshot> {
        self.found.insert(position);
        &self.held.related[position].snapshot
    }

    /// The entity that a save has added, when `given` are the values of the same one without its key.
    fn unassigned(&mut self, given: &Given) -> Option<&'a Arc<Snapshot>> {
        let snapshots = self.held.related.iter().map(|related| &related.snapshot);
        let unassigned = self.unassigned.get_or_insert_with(|| snapshots.filter(|snapshot| snapshot.has_unassigned_key()).collect());
        unassigned.iter().copied().find(|snapshot| snapshot.is_like(given))
    }
}

/// Queues the entities to which the one at `stop` refers, and gives it their keys.
struct Principals<'a, 't> {
    pass: &'a mut Pass<'t>,
    stop: &'a Stop<'a>,
    given: &'a mut Given,
    before: Option<&'a Before>,
    /// Whether its holder held it before.
    was_here: bool,
    /// The columns whose foreign key comes from a navigation that has changed.
    linked: &'a mut Vec<usize>,
    related: &'a mut Vec<Related>,
}

impl RelatedVisitor for Principals<'_, '_> {
    /// As in Entity Framework, a navigation counts and not the foreign key beside it, unless only that
    /// has changed.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, entities: impl Iterator<Item = &'e T>) {
        if !link.on_dependent {
            return;
        }
        let (pass, stop, own, before) = (&mut *self.pass, self.stop, &mut *self.given, self.before);
        let (linked, related) = (&mut *self.linked, &mut *self.related);
        let mut entities = entities.peekable();
        if entities.peek().is_none() {
            // Without the entity from which it came, the foreign key is the one that the program has.
            if before.is_some_and(|before| before.lacks(link.entity)) {
                linked.extend(link.entity);
            }
            return;
        }
        let holder = stop.step.filter(|step| step.is_back::<T>(link)).and_then(|step| step.principal);
        if let Some(holder) = holder.filter(|_| !self.was_here) {
            // The entity refers to its holder from now on. This is a copy of that, or another one, which
            // does not count.
            let given = entities.next().map(|entity| pass.tracker.values_of(entity));
            related.extend(given.map(|given| Related::new(position, link, holder.stand_in::<T>(given))));
            return;
        }
        let step = Step {
            holder: stop,
            navigation: position,
            link,
            principal: None,
        };
        pass.each(&step, before, entities.take(1), |pass, entity, given, found| {
            // The holder itself, or what stood for it when the last call was given it.
            let is_holder = |holder: &Principal<'_>| match &found {
                Found::Here(_) | Found::Elsewhere if holder.has_key(&given.values) => true,
                Found::Here(_) => before.is_some_and(|before| !before.refers_to_related(position)),
                Found::New => before.is_some_and(|before| before.snapshot.related_at(position).any(|related| related.is_like(&given))),
                Found::Elsewhere | Found::Waiting(_) | Found::Saved(_) | Found::Known(_) => false,
            };
            if let Some(holder) = holder.filter(is_holder) {
                related.push(Related::new(position, link, holder.stand_in::<T>(given)));
                return;
            }
            let has_foreign_key = || link.entity.iter().all(|&column| !is_empty(&own.values[column]));
            if link.required && has_foreign_key() && is_blank(entity, &given.values) {
                return;
            }
            let was_here = match &found {
                Found::Here(_) | Found::Saved(_) | Found::Known(_) => true,
                // The last call was given it too, as it is.
                Found::Waiting(held) => held.last.as_ref().is_some_and(|last| last.is_like(&given)),
                Found::New | Found::Elsewhere => false,
            };
            let before = before.filter(|_| was_here);
            let snapshot = pass.related(entity, given, found, &step, false);
            let principal = Principal::of(&snapshot);
            match before.filter(|before| !before.is_undone(link.entity, &principal, own)) {
                Some(before) => before.keep(link.entity, own),
                None => {
                    principal.refer(link.entity, own);
                    linked.extend(link.entity);
                }
            }
            related.push(Related::new(position, link, snapshot));
        });
    }
}

/// Queues the entities that refer to the one at `stop`, which is their `principal`.
struct Dependents<'a, 't> {
    pass: &'a mut Pass<'t>,
    stop: &'a Stop<'a>,
    principal: Principal<'a>,
    before: Option<&'a Before>,
    related: &'a mut Vec<Related>,
}

impl RelatedVisitor for Dependents<'_, '_> {
    /// An entity that the navigation did not hold before, or that comes back to it, refers to its holder
    /// from now on. The foreign key of another one counts when the program has changed that.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, entities: impl Iterator<Item = &'e T>) {
        if link.on_dependent || self.stop.step.is_some_and(|step| step.is_back::<T>(link)) {
            return;
        }
        let Dependents { pass, stop, principal, before, related } = self;
        let step = Step {
            holder: stop,
            navigation: position,
            link,
            principal: Some(*principal),
        };
        let left = pass.each(&step, *before, entities, |pass, entity, mut given, found| {
            // Without a key in it, the foreign key is none that the program has set.
            let is_unset = |before: &Before| link.related.iter().all(|&column| matches!(given.own(column), Value::Int(0)) && !before.had(column, &given));
            let is_moved = |before: &Before| before.comes_back(link.related, &given) || before.is_undone(link.related, principal, &given);
            let has_other_key = |held: &Held| held.last.as_ref().is_some_and(|last| last.has_other_key(link.related, &given));
            let is_linked = match &found {
                Found::Here(Some(before)) if !is_moved(before) && !is_unset(before) => {
                    before.keep(link.related, &mut given);
                    false
                }
                Found::Waiting(held) if has_other_key(held) => false,
                _ => {
                    principal.refer(link.related, &mut given);
                    given.holder_key = link.related;
                    true
                }
            };
            related.push(Related::new(position, link, pass.related(entity, given, found, &step, is_linked)));
        });
        // They may come back, or only not have been loaded.
        related.extend(left);
    }
}

/// Puts the keys of the entities to which one refers into its own key, where that is made of them, and
/// returns whether it has a key then. `step` leads to the entity.
fn complete_key<E: EntityValues>(tracker: &mut Tracker, entity: &E, given: &mut Given, step: Option<&Step<'_>>) -> bool {
    let mut parts = KeyParts {
        tracker,
        has_key: !is_unnumbered::<E>(&given.values),
        given,
        key: E::KEY,
        step,
    };
    if E::FOREIGN_KEYS.iter().any(|key| key.columns.iter().any(|column| E::KEY.contains(column))) {
        entity.visit_related(&mut parts);
    }
    parts.has_key
}

struct KeyParts<'a> {
    tracker: &'a mut Tracker,
    given: &'a mut Given,
    key: &'static [usize],
    step: Option<&'a Step<'a>>,
    has_key: bool,
}

impl RelatedVisitor for KeyParts<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, link: Link, mut entities: impl Iterator<Item = &'e T>) {
        let is_part = link.on_dependent && link.entity.iter().any(|column| self.key.contains(column));
        if !is_part || self.step.is_some_and(|step| step.is_back::<T>(link)) {
            return;
        }
        let Some(entity) = entities.next() else {
            return;
        };
        let given = self.tracker.values_of(entity);
        if !is_unnumbered::<T>(&given.values) {
            Principal::of(&only::<T>(given)).refer(link.entity, self.given);
        } else if !(link.required && is_blank(entity, &given.values)) {
            // The one to which it refers is new, and so is the entity.
            self.has_key = false;
        }
    }
}

/// Whether an entity has neither a key nor other values, and holds none that has: one that only fills a
/// field without `Option`, such as `Blog::default()` beside the `blog_id` that counts.
fn is_blank<E: EntityValues>(entity: &E, values: &[Value]) -> bool {
    struct Blank(bool);

    impl RelatedVisitor for Blank {
        fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, mut entities: impl Iterator<Item = &'e T>) {
            self.0 = self.0 && entities.all(|entity| is_blank(entity, &entity.values()));
        }
    }

    let mut related = Blank(values.iter().all(is_empty));
    if related.0 {
        entity.visit_related(&mut related);
    }
    related.0
}

/// Counts the navigations of an entity, and those that hold another one.
#[derive(Default)]
struct Count {
    all: usize,
    filled: usize,
}

impl RelatedVisitor for Count {
    fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, mut entities: impl Iterator<Item = &'e T>) {
        self.all += 1;
        self.filled += usize::from(entities.next().is_some());
    }
}

impl Count {
    fn of<E: EntityValues>(entity: &E) -> Self {
        let mut count = Count::default();
        entity.visit_related(&mut count);
        count
    }
}

/// Whether the type of `entity` has a navigation.
fn has_navigations<E: EntityValues>(entity: &E) -> bool {
    Count::of(entity).all > 0
}

/// Whether `entity` holds another one.
fn holds_others<E: EntityValues>(entity: &E) -> bool {
    Count::of(entity).filled > 0
}
