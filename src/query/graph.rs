//! The way of `add` and `update` through the navigations of an entity, as Entity Framework goes through
//! a graph. New entities are added, and get the keys of those that they refer to. Of the others, what the
//! program has changed since the context last saw them is updated.
//!
//! The entities are copies, which nothing ties to the context. So it compares each one with what the same
//! place of the graph held before, and not with what it knows of the row: a copy from before a change
//! that another one made must not take that back. An entity without a key is one that waits in the queue
//! when the last call queued it at this place.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;

use std::sync::Arc;

use super::change::{Lineage, is_written, next_number};
use super::copies::{Before, Graphs, List};
use super::distance::Distance;
use super::entity::assert_key;
use super::matching::closest_pairs;
use super::navigation::{Link, Memory, RelatedVisitor, is_blank, is_unnumbered};
use super::snapshot::{ByKey, ByValues, EntityType, Generated, Given, Key, KeySlot, ListPlace, Lists, Related, Snapshot, Spot, address_of, next_copy, next_time};
use super::tracker::{RowId, Standing, Tracker};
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
        let mut pass = Pass::new(self, entity, row);
        pass.again.extend(replaced);
        let again = replaced.map(|number| Again {
            number,
            values: pass.row.as_ref().and_then(|row| pass.tracker.values_of_row(row)),
        });
        let inserted = pass.insert(entity, given, again, false, None);
        pass.finish();
        Added::new(inserted.key, inserted.queued, Some(inserted.snapshot))
    }

    /// Queues an update of `entity`: the columns that changed when the context knows its row, and nothing
    /// when none did, or else every column. The new entities in its navigations are added, and those that
    /// have changed are updated.
    pub(crate) fn update<E: EntityValues>(&mut self, entity: &E) -> Updated<E> {
        const { assert_key::<E>() };
        let mut given = self.values_of(entity);
        if !self.graphs.severed.is_empty() {
            self.keep(RowId::of::<E>(&given.values), None);
        }
        // One without its key has no row, which the save finds out.
        let is_alone = is_unnumbered::<E>(&given.values) || (self.graphs.is_empty() && !holds_others(entity));
        if is_alone || !has_navigations(entity) {
            self.closest_alone(entity, &mut given);
            let Given { values, keys, .. } = given;
            let snapshot = (!keys.is_empty()).then(|| Arc::new(Snapshot::queued::<E>(values.clone().into(), keys)));
            return Updated::new(self.update_to::<E>(values, None, Lineage::default()), snapshot);
        }
        complete_key(self, entity, &mut given, None);
        let before = self.closest_alone(entity, &mut given);
        let row = RowId::of::<E>(&given.values).expect("the entity has a key");
        let mut pass = Pass::new(self, entity, Some(row.clone()));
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
#[derive(Clone, Copy)]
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

    /// Whether the entity of `snapshot` referred to the holder, in whose list it was.
    fn is_holder_of(&self, snapshot: &Snapshot) -> bool {
        *snapshot.holder_key == *self.link.related
    }

    /// Whether `entity`, in the list of the holder, says that it refers to another one: with its foreign
    /// key, or with the navigation on its side.
    fn is_moved<T: EntityValues>(&self, entity: &T, given: &Given) -> bool {
        struct Back<'a>(&'a Step<'a>, Principal<'a>, bool);

        impl RelatedVisitor for Back<'_> {
            fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, link: Link, _: Memory, entities: impl Iterator<Item = &'e T>) {
                let Back(step, holder, is_other) = self;
                *is_other |= step.is_back::<T>(link) && entities.map(EntityValues::values).any(|values| !holder.has_key(&values));
            }
        }

        let Some(holder) = self.principal else {
            return false;
        };
        let is_other_key = |(&column, &position): (&usize, &usize)| !is_empty(given.own(column)) && !is_same(given.own(column), &holder.values[position]);
        let mut back = Back(self, holder, self.link.related.iter().zip(holder.referred).any(is_other_key));
        entity.visit_related(&mut back);
        back.2
    }
}

/// An entity as those that refer to it need it.
#[derive(Clone, Copy)]
pub(crate) struct Principal<'a> {
    entity: &'static EntityType,
    values: &'a Arc<[Value]>,
    keys: &'a [Key],
    /// The positions of the columns to which the foreign key refers.
    referred: &'static [usize],
}

impl<'a> Principal<'a> {
    /// The same for a foreign key that refers to the columns at the positions `referred`.
    fn by(self, referred: &'static [usize]) -> Self {
        Principal { referred, ..self }
    }

    fn new<E: EntityValues>(values: &'a Arc<[Value]>, keys: &'a [Key]) -> Self {
        Principal {
            entity: EntityType::of::<E>(),
            values,
            keys,
            referred: E::KEY,
        }
    }

    fn of(snapshot: &'a Snapshot) -> Self {
        Principal {
            entity: snapshot.entity,
            values: &snapshot.values,
            keys: &snapshot.keys,
            referred: snapshot.entity.key,
        }
    }

    /// Puts the key of this one into the foreign key of another one, in the columns at the positions
    /// `columns`.
    fn refer(&self, columns: &[usize], given: &mut Given) {
        if columns.iter().any(|column| given.holder_key.contains(column)) {
            given.holder_key = &[];
        }
        for (&column, &position) in columns.iter().zip(self.referred) {
            let generated = self.keys.iter().find(|key| key.position == position).and_then(|key| key.generated.clone());
            if let Some(generated) = &generated {
                generated.slot.share();
            }
            given.put(column, self.values[position].clone(), generated);
        }
    }

    /// Whether an entity with `values` has the same primary key.
    fn has_key(&self, values: &[Value]) -> bool {
        self.entity.key.iter().all(|&position| is_same(&self.values[position], &values[position]))
    }

    /// Whether `values` refer to it with the columns at the positions `columns`.
    pub(crate) fn is_key(&self, columns: &[usize], values: &[Value]) -> bool {
        columns.iter().zip(self.referred).all(|(&column, &position)| is_same(&self.values[position], &values[column]))
    }

    /// The values to which the foreign key refers.
    fn key(&self) -> Vec<Value> {
        self.referred.iter().map(|&position| self.values[position].clone()).collect()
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
    /// Whether the entity that holds it is the copy that brought it, so that it may have changed since. One
    /// that another copy has brought is only found as it is.
    can_change: bool,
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
            can_change: false,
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
const MOST_PAIRS: usize = 1024;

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
    /// Where that is in memory.
    root: Range<usize>,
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
    /// The entities that the program has taken out of the navigations of the graph.
    taken: Vec<Taken>,
    /// The rows of those that have come into one, with the columns of their foreign keys to the holders.
    linked: HashMap<RowId, Vec<&'static [usize]>>,
    /// The rows of those that came back while a save deletes them.
    late: HashSet<RowId>,
}

/// An entity that the program has taken out of a navigation.
pub(crate) struct Taken {
    pub(crate) row: RowId,
    pub(crate) snapshot: Arc<Snapshot>,
    /// The position of the list that held it. `None` when it was the only one, in whose place another one came.
    list: Option<usize>,
    /// The columns of its foreign key, and what they have as long as it refers to the holder.
    pub(crate) columns: &'static [usize],
    pub(crate) holder: Vec<Value>,
    /// Those of the columns that can be `NULL`. Without one, it cannot be without its holder.
    pub(crate) optional: Vec<usize>,
    /// Deletes its row or unlinks it.
    sever: fn(&mut Tracker, &Taken),
}

impl Taken {
    /// The entity `gone`, a `T` that the navigation with `link` of `principal` held. `None` when it has no row.
    fn new<T: EntityValues>(gone: &Related, link: Link, principal: &Principal<'_>) -> Option<Self> {
        let columns = link.related;
        let is_optional = |&column: &usize| T::COLUMN_TYPES.get(column).is_none_or(|(_, is_optional)| *is_optional) && !T::KEY.contains(&column);
        Some(Taken {
            row: RowId::of_saved(&gone.snapshot)?,
            snapshot: Arc::clone(&gone.snapshot),
            list: (!link.single).then_some(gone.navigation),
            columns,
            holder: principal.key(),
            optional: columns.iter().copied().filter(is_optional).collect(),
            sever: Tracker::sever::<T>,
        })
    }
}

/// Whether `entity` refers to another one than `before`, with the foreign key in `columns` or with the
/// navigation beside it.
fn has_moved<T: EntityValues>(columns: &'static [usize], entity: &T, given: &Given, before: &Before) -> bool {
    struct Beside<'a>(&'static [usize], &'a Given, bool);

    impl RelatedVisitor for Beside<'_> {
        fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, link: Link, _: Memory, mut entities: impl Iterator<Item = &'e T>) {
            if link.on_dependent
                && *link.entity == *self.0
                && let Some(other) = entities.next()
            {
                let values = other.values();
                self.2 |= self.0.iter().zip(link.related).any(|(&column, &key)| !is_same(self.1.own(column), &values[key]));
            }
        }
    }

    let mut beside = Beside(columns, given, columns.iter().any(|&column| !before.had(column, given)));
    entity.visit_related(&mut beside);
    beside.2
}

/// The entities with a row that a navigation no longer holds.
#[derive(Default)]
struct Left {
    /// Those that it held when the context last saw it.
    taken: Vec<Related>,
    earlier: Vec<Related>,
}

/// An entity that waits to be added and is given again.
struct Again {
    /// The number of its insert.
    number: u64,
    /// What the queue has of it, when that is known.
    values: Option<Arc<[Value]>>,
}

struct Inserted {
    key: Option<KeySlot>,
    /// The key in the insert.
    queued: Option<i64>,
    snapshot: Arc<Snapshot>,
}

impl<'t> Pass<'t> {
    fn new<E>(tracker: &'t mut Tracker, entity: &E, row: Option<RowId>) -> Self {
        tracker.graphs.forget_missing_key(&row);
        // Its snapshots are later than all others.
        next_time();
        Pass {
            tracker,
            row,
            root: address_of(entity)..address_of(entity) + size_of::<E>(),
            first: next_number(),
            changes: 0,
            held: HashMap::new(),
            has_earlier: false,
            again: HashSet::new(),
            before: Vec::new(),
            replaced: HashMap::new(),
            seen: Vec::new(),
            taken: Vec::new(),
            linked: HashMap::new(),
            late: HashSet::new(),
        }
    }

    /// Drops what the call has replaced, and what the entities no longer hold.
    fn finish(self) {
        let Pass { tracker, again, before, replaced, seen, taken, linked, .. } = self;
        tracker.drop_replaced(replaced);
        tracker.drop_entities(before.into_iter().filter(|number| !again.contains(number)).collect(), 0);
        // One that is deleted needs no other change, and none is deleted that has come into another navigation.
        let is_free = |taken: &&Taken| linked.get(&taken.row).is_none_or(|columns| !taken.optional.is_empty() && !columns.contains(&taken.columns));
        let (deleted, unlinked): (Vec<_>, Vec<_>) = taken.iter().filter(is_free).partition(|taken| taken.optional.is_empty());
        for taken in deleted.into_iter().chain(unlinked) {
            (taken.sever)(tracker, taken);
        }
        for (row, snapshot, before) in seen {
            tracker.graphs.see(row, snapshot, before.as_deref());
        }
    }

    /// Queues the insert of `entity`: after the new entities to which it refers, and before those that
    /// refer to it. With `again`, it takes the place of that one, and `was_here` tells whether the holder
    /// held that already.
    fn insert<E: EntityValues>(&mut self, entity: &E, mut given: Given, again: Option<Again>, was_here: bool, step: Option<&Step<'_>>) -> Inserted {
        let is_again = again.is_some();
        let (number, had) = again.map_or_else(|| (next_number(), None), |again| (again.number, again.values));
        let stop = Stop {
            table: E::TABLE,
            place: Place::New(number),
            step,
            adds: step.is_none_or(|step| step.holder.adds),
            is_from_elsewhere: false,
        };
        self.changes += 1;
        // What the last call was given.
        let row = is_again.then(|| RowId::of::<E>(&given.values)).flatten();
        let before = row.and_then(|row| self.tracker.closest(&row, entity, if step.is_none() { address_of(entity) } else { 0 }));
        let mut related = Vec::new();
        entity.visit_related(&mut Principals {
            pass: self,
            stop: &stop,
            address: address_of(entity),
            given: &mut given,
            before: before.as_ref(),
            had: before.as_ref().map(Before::values).or(had),
            was_here,
            linked: &mut Vec::new(),
            related: &mut related,
        });

        let Given { values, mut keys, holder_key } = given;
        let lineage = self.lineage(number, step);
        let change = self.tracker.with_keys(Change::insert_values::<E>(values)).of(lineage);
        let (key, queued) = (change.returning_slot().cloned(), change.queued_row().and_then(RowId::number));
        let (unset, made) = (change.unset().cloned(), change.made_slot().cloned());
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
                match self.replaced.get_mut(row) {
                    // The database refuses two rows with one key.
                    Some(inserts) => *inserts += usize::from(!is_again),
                    None if is_again => drop(self.replaced.insert(row.clone(), 1)),
                    None => {}
                }
            }
            self.tracker.append(change);
        } else {
            // When it takes the place of another one, it is queued there.
            self.tracker.queue_with_keys(change);
        }

        // Nothing has referred to it before. What it no longer holds has no row, or belongs to another one.
        let (mut whole, mut places) = (Lists::ALL, Vec::new());
        entity.visit_related(&mut Dependents {
            pass: self,
            stop: &stop,
            principal: Principal::new::<E>(&values, &keys),
            before: before.as_ref(),
            related: &mut related,
            whole: &mut whole,
            places: &mut places,
            lists: None,
            taken: &mut Vec::new(),
        });
        self.leave(&stop, before.as_ref());
        let copy = before.as_ref().map_or_else(next_copy, Before::copy);
        let snapshot = Snapshot {
            holder_key,
            copy,
            origin: before.as_ref().map_or(copy, Before::origin),
            number,
            unset,
            made,
            address: self.address(entity, step.is_none()),
            is_alone: step.is_none(),
            related,
            whole,
            places,
            ..Snapshot::queued::<E>(values, keys)
        };
        let snapshot = Arc::new(snapshot.with_principals_of(before.as_ref().map(|before| &*before.snapshot)));
        // One that holds no others takes the place of what it was when it did.
        if !snapshot.related.is_empty() || before.is_some() {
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
        let had = before.as_ref().map(Before::values).or_else(|| self.tracker.values_of_row(row));
        entity.visit_related(&mut Principals {
            pass: self,
            stop: &stop,
            address: address_of(entity),
            given: &mut given,
            before: before.as_ref(),
            had,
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

        let unset = before.as_ref().filter(|before| before.reset.is_none()).and_then(|before| before.snapshot.still_unset(&given));
        let (values, keys, holder_key): (Arc<[Value]>, _, _) = (given.values.into(), given.keys, given.holder_key);
        let mut whole = self.tracker.whole_lists(row, before.as_ref().map(|before| &*before.snapshot));
        let mut others = before.as_ref().filter(|_| whole != Lists::default()).and_then(|before| self.tracker.others(row, entity, before));
        let (mut places, mut taken, mut lists) = (Vec::new(), Vec::new(), Vec::new());
        entity.visit_related(&mut Dependents {
            pass: self,
            stop: &stop,
            principal: Principal::new::<E>(&values, &keys),
            before: before.as_ref(),
            related: &mut related,
            whole: &mut whole,
            places: &mut places,
            lists: others.is_some().then_some(&mut lists),
            taken: &mut taken,
        });
        if let Some((others, before)) = others.as_mut().zip(before.as_ref()) {
            others.compare(&lists, || self.kept(&related, &before.snapshot));
            for list in &lists {
                // As long as nothing is missing in it, what is missing later has been there.
                if !list.is_complete && !others.is_whole(list) {
                    whole.remove(list.position);
                }
                taken.retain(|taken: &Taken| taken.list != Some(list.position) || others.had(list, &(list.position, taken.snapshot.key())));
            }
        }
        self.taken.extend(taken);
        self.leave(&stop, before.as_ref());

        let earlier = before.as_ref().filter(|before| before.reset.is_none()).and_then(|before| before.snapshot.version.clone());
        let copy = before.as_ref().map_or_else(next_copy, Before::copy);
        let snapshot = Snapshot {
            holder_key,
            version: version.clone().or(earlier),
            unset,
            copy,
            origin: before.as_ref().map_or(copy, Before::origin),
            address: self.address(entity, step.is_none()),
            is_alone: step.is_none(),
            related,
            whole,
            loaded: before.as_ref().map_or_else(Lists::default, |before| before.snapshot.loaded.and(whole)),
            loads: before.as_ref().filter(|_| step.is_none()).map_or_else(Vec::new, |before| before.snapshot.loads.clone()),
            loaded_at: before.as_ref().filter(|_| step.is_none()).map_or(0, |before| before.snapshot.loaded_at),
            places,
            ..Snapshot::queued::<E>(values, keys)
        };
        let snapshot = Arc::new(snapshot.with_principals_of(before.as_ref().map(|before| &*before.snapshot)));
        // A copy without changes says nothing, and one without others only something when it lacks a key or
        // a graph can have it. The entity that the call was given has all the others in its snapshot.
        let (has_changed, is_root) = (self.changes > changes, step.is_none());
        let is_new = match &before {
            // The place tells which copy it was that a call was given on its own, until it is seen at another one.
            Some(before) => {
                let is_shorter = before.snapshot.number_of_related() != snapshot.number_of_related();
                is_root || has_changed || is_shorter || self.tracker.graphs.has_moved(row, &snapshot)
            }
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
                let again = Again {
                    number: held.lineage.number,
                    values: Some(held.values),
                };
                return self.insert(entity, given, Some(again), true, Some(step)).snapshot;
            }
            Found::Saved(saved) => {
                self.tracker.graphs.miss_key(self.row.clone(), T::LINKS_TO.unwrap_or(T::TABLE));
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
        if is_linked {
            self.linked.entry(row.clone()).or_default().push(step.link.related);
        }
        // One that was taken out of a list stays when it comes into another one, or refers to another entity.
        if let Some(columns) = self.tracker.severed_from(&row) {
            if is_linked {
                self.late.extend(self.tracker.keep([row.clone()], Some(step.link.related)));
            } else if here.as_ref().is_some_and(|before| before.as_ref().is_some_and(|before| has_moved(columns, entity, &given, before))) {
                self.late.extend(self.tracker.keep([row.clone()], Some(columns)));
            }
        }
        match self.tracker.standing(&row) {
            // The program chooses its key, and has put it into the list after the one that had this key was deleted.
            Standing::Unknown | Standing::Deleted if is_linked && T::GENERATED.is_empty() => return self.insert_new(entity, given, step),
            // It is one that had a row, and what is left of it in the graph does not bring that back.
            Standing::Unknown if here.as_ref().is_some_and(|before| self.tracker.graphs.is_gone(&row, before.as_ref())) => {}
            Standing::Unknown if step.holder.adds || T::GENERATED.is_empty() => return self.insert_new(entity, given, step),
            Standing::Waiting(insert) => {
                let is_held_here = insert.holder != 0 && insert.holder == self.tracker.number_of(step.holder.place);
                let is_given = self.is_given(insert.number);
                if !refers && (is_given || !is_held_here) {
                    return self.reference(entity, given, &row);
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
                let values = self.tracker.values_of_row(&row);
                return self.insert(entity, given, Some(Again { number, values }), is_held_here, Some(step)).snapshot;
            }
            // The next save tells that the row is gone.
            Standing::Deleted if self.late.contains(&row) => {}
            Standing::Deleted => return self.reference(entity, given, &row),
            // It comes from elsewhere, and only gives its key.
            Standing::Unknown | Standing::Known if here.is_none() && !refers => return self.reference(entity, given, &row),
            Standing::Unknown | Standing::Known => {}
        }
        // One that moved to a new holder before is still there.
        let moved = self.held(step.holder.place).iter().find(|held| held.moved.as_ref() == Some(&row)).map(|held| held.lineage.number);
        self.again.extend(moved);
        let before = here.flatten().or_else(|| self.tracker.closest(&row, entity, 0));
        self.update(entity, given, &row, before, Some(step), is_linked).1
    }

    /// Goes through the entities of the navigation of `step`, with what is found out about each, and returns
    /// those that it no longer holds. `before` is what the program had of the holder.
    fn each<'e, T: EntityValues + 'e>(&mut self, step: &Step<'_>, before: Option<&Before>, entities: impl Iterator<Item = &'e T>, mut visit: impl FnMut(&mut Self, &'e T, Given, Found)) -> Left {
        let mut candidates = Candidates::of(before, step.navigation);
        // One without a key that waits in the queue is found there.
        candidates.held.related.retain(|Related { snapshot, .. }| {
            let is_waiting = T::KEY.is_empty() && snapshot.number != 0 && !self.tracker.graphs.is_written(snapshot.number);
            if is_waiting {
                candidates.waiting.insert(snapshot.number, snapshot);
            }
            !is_waiting
        });
        let is_old_copy = step.holder.is_from_elsewhere && !candidates.held.related.is_empty();
        let has_severed = !self.tracker.graphs.severed.is_empty();
        if !is_old_copy && !has_severed && self.held(step.holder.place).is_empty() {
            for entity in entities {
                let (given, found) = self.find(entity, step, &mut candidates);
                visit(self, entity, given, found);
            }
            return self.left(&candidates, before);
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
        if has_severed && step.principal.is_some() {
            // Those that come from another list, all at once.
            let come = items.iter().filter(|(_, _, found)| matches!(found, Found::Elsewhere));
            let late = self.tracker.keep(come.filter_map(|(_, given, _)| RowId::of::<T>(&given.values)), Some(step.link.related));
            self.late.extend(late);
        }
        for (entity, given, found) in items {
            visit(self, entity, given, found);
        }
        self.left(&candidates, before)
    }

    /// Those of `candidates` that were not found. A new one that has no row, or no longer, is not there at
    /// all.
    fn left(&self, candidates: &Candidates<'_>, before: Option<&Before>) -> Left {
        let related = &candidates.held.related;
        let mut left = Left::default();
        if candidates.found.len() == related.len() {
            return left;
        }
        let is_saved = |snapshot: &Snapshot| snapshot.generated_key().is_none_or(|key| key.slot.get().is_some() && self.is_saved(snapshot));
        let is_left = |(position, related): &(usize, &&Related)| !candidates.found.contains(position) && (related.is_earlier || is_saved(&related.snapshot));
        // What a rollback has put back is there again, though not in the list.
        let is_put_back = |snapshot: &Snapshot| before.is_some_and(|before| RowId::of_saved(snapshot).is_some_and(|row| self.tracker.graphs.is_put_back(&row, before.snapshot.since)));
        // Those that have left now are the first ones.
        let held = related.iter().filter(|related| !related.is_earlier).count();
        for (_, related) in related.iter().enumerate().filter(is_left).take(held.max(MOST_EARLIER)) {
            let was_there = !related.is_earlier || is_put_back(&related.snapshot);
            if was_there { &mut left.taken } else { &mut left.earlier }.push((*related).clone());
        }
        left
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
            candidates.find(entity, &given, &self.tracker.graphs, self.address(entity, false))
        } else {
            match candidates.unassigned(&given).filter(|saved| self.is_saved(saved)) {
                Some(saved) => Found::Saved(Arc::clone(saved)),
                None => candidates.ignored(&given).map_or(Found::New, |ignored| Found::Known(Arc::clone(ignored))),
            }
        };
        (given, found)
    }

    /// Finds the new ones among `items`, the entities of the navigation of `step`, in the queue.
    fn find_held<T: EntityValues>(&mut self, step: &Step<'_>, items: &mut [(&T, Given, Found)], candidates: &mut Candidates<'_>) {
        // Those that the program has given their temporary keys are found by these.
        let keys: HashSet<i64> = items.iter().filter_map(|(_, given, _)| given.generated_at(*T::GENERATED.first()?)).map(|generated| generated.temporary).collect();
        let is_unknown = |held: &&Held| held.generated.as_ref().is_none_or(|generated| !keys.contains(&generated.temporary));
        let held = self.held(step.holder.place).iter().filter(|held| held.lineage.navigation == Some(step.navigation) && held.moved.is_none());
        let mut held: Vec<Held> = held.filter(is_unknown).cloned().collect();
        let mut last = std::mem::take(&mut candidates.waiting);
        last.extend(candidates.held.related.iter().map(|related| (related.snapshot.number, &related.snapshot)));
        for held in &mut held {
            held.last = last.get(&held.lineage.number).map(|last| Arc::clone(last));
            held.can_change = held.last.is_some() && held.generated.is_some() && !self.is_given(held.lineage.number);
        }

        let is_missing = |found: &Found| matches!(found, Found::New) || (T::KEY.is_empty() && matches!(found, Found::Elsewhere));
        let new: Vec<usize> = (0..items.len()).filter(|&item| is_missing(&items[item].2)).collect();
        let which = which_waits(step, &new.iter().map(|&item| (items[item].0, &items[item].1)).collect::<Vec<_>>(), &held);
        let mut held: Vec<Option<Held>> = held.into_iter().map(Some).collect();
        for (item, position) in new.into_iter().zip(which) {
            if let Some(held) = position.and_then(|position| held[position].take()) {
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
                *found = candidates.find(*entity, given, &self.tracker.graphs, self.address(*entity, false));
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

    /// Records the entities in the queue that the one at `stop` held before, once this call has gone through
    /// its navigations. Of one with a row, the program can have more copies than one, which need not hold the
    /// same: `before` is what this one was.
    fn leave(&mut self, stop: &Stop<'_>, before: Option<&Before>) {
        let first = self.first;
        let held = self.held(stop.place).iter().filter(|held| !held.is_written && held.lineage.number < first);
        let mut held: HashSet<u64> = held.map(|held| held.lineage.number).collect();
        if !held.is_empty() && matches!(stop.place, Place::Row(_)) {
            let known: HashSet<u64> = before.into_iter().flat_map(|before| &before.snapshot.related).map(|related| related.snapshot.number).collect();
            held.retain(|number| known.contains(number));
        }
        self.before.extend(held);
    }

    /// Where `entity` is in memory. `0` when it is a part of the one that the call was given, as the one in an
    /// `Option` is: then another graph in the same variable has another one there. A row between two entities
    /// is nowhere in the program.
    fn address<T: EntityValues>(&self, entity: &T, is_root: bool) -> usize {
        let address = address_of(entity);
        if is_root || !(self.root.contains(&address) || T::LINKS_TO.is_some()) { address } else { 0 }
    }

    /// The entities among `related` that the navigations of the same one had `before`, each with whether the
    /// program has got it on its own too.
    fn kept(&self, related: &[Related], before: &Snapshot) -> Vec<(Spot, bool)> {
        let had = before.had_spots();
        // One without a key may be another one.
        let kept = related.iter().filter(|related| !related.is_earlier).map(|related| (related.spot(), RowId::of_saved(&related.snapshot))).filter(|(spot, _)| had.contains(spot));
        kept.filter_map(|(spot, row)| Some((spot, self.tracker.is_alone(&row?)))).collect()
    }

    /// The snapshot of `entity`, which has the row `row`, for one that only refers to it.
    fn reference<T: EntityValues>(&self, entity: &T, given: Given, row: &RowId) -> Arc<Snapshot> {
        let before = if holds_others(entity) { self.tracker.closest(row, entity, 0) } else { None };
        Arc::new(Snapshot::of_reference(entity, given, before.as_ref().map(|before| &*before.snapshot)))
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
        Lineage {
            number,
            holder: self.tracker.number_for(step.holder.place),
            navigation: Some(step.navigation),
        }
    }
}

/// Finds out which of `held`, the entities that wait in the queue for the navigation of `step`, each of the
/// `new` ones there is, and returns their positions. They have no keys, so only what is in them and their
/// order tell: as little as possible has changed since the last call.
fn which_waits<T: EntityValues>(step: &Step<'_>, new: &[(&T, &Given)], held: &[Held]) -> Vec<Option<usize>> {
    let is_moved: Vec<bool> = new.iter().map(|(entity, given)| step.is_moved(*entity, given)).collect();
    let is_unchanged = |position: usize, place: usize| {
        let (held, (entity, given)) = (&held[position], new[place]);
        let Some(last) = &held.last else {
            return held.own_values::<T>() == without_keys::<T>(given);
        };
        // That one refers to another entity than its holder, its values may not tell. One without a key keeps
        // its insert, unless it refers to others by now. Once a save writes that, nothing can change it.
        let is_told = !is_moved[place] && step.is_holder_of(last) && (!T::KEY.is_empty() || held.is_written);
        last.is_unchanged(given) && (is_told || last.distance(entity) == Distance::default())
    };
    // Most are as they were, from the start of the list on. They are too from its end back, unless there are
    // more by now: those at the end are the new ones then.
    let mut which: Vec<Option<usize>> = vec![None; new.len()];
    let start = (0..held.len().min(new.len())).take_while(|&place| is_unchanged(place, place)).count();
    (0..start).for_each(|place| which[place] = Some(place));
    if new.len() <= held.len() {
        let more = held.len() - new.len();
        let end = (start..new.len()).rev().take_while(|&place| is_unchanged(place + more, place)).count();
        (new.len() - end..new.len()).for_each(|place| which[place] = Some(place + more));
    }

    let left = |which: &[Option<usize>]| {
        let is_found: HashSet<usize> = which.iter().flatten().copied().collect();
        let waiting: Vec<usize> = (0..held.len()).filter(|position| !is_found.contains(position)).collect();
        (waiting, (0..which.len()).filter(|&place| which[place].is_none()).collect::<Vec<usize>>())
    };
    let (mut waiting, mut others) = left(&which);
    if waiting.len() * others.len() > MOST_PAIRS {
        // Of many, those come first that are only somewhere else.
        let values = |held: &Held| held.last.as_ref().map_or_else(|| held.own_values::<T>(), |last| last.own_values());
        let mut by_values: ByValues = waiting.iter().map(|&position| (values(&held[position]), position)).collect();
        for place in others {
            let (given, is_it) = (new[place].1, |position: usize| is_unchanged(position, place));
            which[place] = by_values.take(&given.own_values(), is_it).or_else(|| by_values.take(&without_keys::<T>(given), is_it));
        }
        (waiting, others) = left(&which);
    }
    if waiting.len() * others.len() > MOST_PAIRS {
        // Only their order is left to tell.
        waiting.retain(|&position| held[position].can_change);
        others.into_iter().zip(waiting).for_each(|(place, position)| which[place] = Some(position));
        return which;
    }

    let holder_key: &[usize] = step.principal.map_or(&[], |_| step.link.related);
    let cost = |one: usize, other: usize| {
        let (position, place) = (waiting[one], others[other]);
        if !held[position].can_change && !is_unchanged(position, place) {
            return None;
        }
        let distance = held[position].last.as_ref().map_or_else(Distance::default, |last| last.distance_in(holder_key, new[place].0));
        // What it says of its holder tells less than its values do. A new one refers to its holder, so that one
        // says something else is as odd when it is new.
        let moved = i64::from(distance.has_moved) - i64::from(is_moved[place]);
        let places = position.abs_diff(place) as i64;
        Some([(distance.changes() + distance.gone) as i64, moved, places * places])
    };
    for (one, other) in closest_pairs(waiting.len(), others.len(), cost) {
        which[others[other]] = Some(waiting[one]);
    }
    which
}

/// The snapshot of an entity that this call does not go through.
fn only<E: EntityValues>(given: Given) -> Arc<Snapshot> {
    Arc::new(Snapshot::given::<E>(given))
}

/// The entities that a navigation held when the context last saw it.
struct Candidates<'a> {
    held: ByKey<'a>,
    /// Those without a key that wait in the queue, by their numbers there.
    waiting: HashMap<u64, &'a Arc<Snapshot>>,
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
            waiting: HashMap::new(),
            found: HashSet::new(),
            unassigned: None,
            ignored: None,
            by_values: None,
        }
    }

    /// Finds `entity`, which has the values `given`, by its key when it has one.
    fn find<T: EntityValues>(&mut self, entity: &T, given: &Given, graphs: &Graphs, address: usize) -> Found {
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
        Found::Here(RowId::of::<T>(&given.values).and_then(|row| graphs.closest_here(self.held.related[position], &row, entity, address)))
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
    /// Where the entity is in memory.
    address: usize,
    given: &'a mut Given,
    before: Option<&'a Before>,
    /// The values that it had then, or that its row has.
    had: Option<Arc<[Value]>>,
    /// Whether its holder held it before.
    was_here: bool,
    /// The columns whose foreign key comes from a navigation that has changed.
    linked: &'a mut Vec<usize>,
    related: &'a mut Vec<Related>,
}

impl RelatedVisitor for Principals<'_, '_> {
    /// As in Entity Framework, a navigation counts and not the foreign key beside it, unless only that
    /// has changed.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, _: Memory, entities: impl Iterator<Item = &'e T>) {
        if !link.on_dependent {
            return;
        }
        let (pass, stop, own, before, had, address) = (&mut *self.pass, self.stop, &mut *self.given, self.before, &self.had, self.address);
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
            // Nor has it changed when it was not there but the foreign key said so, as after `load` into a new one. The
            // context must know the entity, which would be another one for Entity Framework otherwise. Beside an empty
            // foreign key, an entity counts that `load` has not surely put there.
            let referred = |had: &Arc<[Value]>| link.entity.iter().zip(link.related).all(|(&column, &key)| is_same(&had[column], &given.values[key]));
            let is_known = || RowId::of::<T>(&given.values).is_some_and(|row| pass.tracker.has_row(&row));
            let is_loaded = || pass.tracker.graphs.loaded_into_new.get(&(position, address)).is_some_and(|key| T::KEY.iter().zip(key).all(|(&column, key)| is_same(&given.values[column], &key.0)));
            let said_so = || if has_foreign_key() { had.as_ref().is_some_and(referred) } else { is_loaded() };
            let is_same_one = matches!(found, Found::Elsewhere) && said_so() && is_known();
            let before = before.filter(|_| was_here || is_same_one);
            let snapshot = pass.related(entity, given, found, &step, false);
            let principal = Principal::of(&snapshot).by(link.related);
            match before.filter(|before| !before.is_undone(link.entity, &principal, own)) {
                Some(before) => before.keep(link.entity, own),
                None if is_same_one => {}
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
    /// The lists that the program got as a whole, and where those with memory are.
    whole: &'a mut Lists,
    places: &'a mut Vec<ListPlace>,
    /// How the former are now. `None` when the entity cannot be another copy.
    lists: Option<&'a mut Vec<List>>,
    /// The entities that seem to be taken out.
    taken: &'a mut Vec<Taken>,
}

impl RelatedVisitor for Dependents<'_, '_> {
    /// An entity that the navigation did not hold before, or that comes back to it, refers to its holder
    /// from now on. The foreign key of another one counts when the program has changed that.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>) {
        if link.on_dependent || self.stop.step.is_some_and(|step| step.is_back::<T>(link)) {
            return;
        }
        let was_loaded = self.before.and_then(|before| before.snapshot.place_in(position, memory)).is_some_and(|place| place.is_loaded);
        let Dependents { pass, stop, principal, before, related, whole, places, lists, taken } = self;
        let principal = &principal.by(link.entity);
        let step = Step {
            holder: stop,
            navigation: position,
            link,
            principal: Some(*principal),
        };
        // Without its key, an entity is not surely the one that it seems to be, and another one may be missing.
        let (mut is_certain, mut has_come, mut has_kept, mut count) = (true, false, false, 0);
        let mut left = pass.each(&step, *before, entities, |pass, entity, mut given, found| {
            count += 1;
            is_certain &= !matches!(found, Found::Saved(_) | Found::Known(_));
            has_come |= !matches!(found, Found::Here(_));
            has_kept |= matches!(&found, Found::Here(Some(before)) if before.here.as_ref().is_some_and(|here| !here.is_earlier));
            // Without a key in it, the foreign key is none that the program has set.
            let is_unset = |before: &Before| link.related.iter().all(|&column| matches!(given.own(column), Value::Int(0)) && !before.had(column, &given));
            let is_saved = || pass.tracker.has_saved::<T>(link.related, &given);
            let is_moved = |before: &Before| before.comes_back(link.related, &given, is_saved) || before.is_undone(link.related, principal, &given);
            // One that no longer refers to another entity, and has changed otherwise too, is rather a new one in
            // the place of that.
            let is_new = |last: &Snapshot| !step.is_moved(entity, &given) && !last.is_like_without(link.related, &given) && last.distance_in(link.related, entity).has_moved;
            let has_other_key = |held: &Held| held.last.as_ref().is_some_and(|last| last.has_other_key(link.related, &given) && !is_new(last));
            let is_linked = match &found {
                Found::Here(Some(before)) if !is_moved(before) && !is_unset(before) => {
                    before.keep(link.related, &mut given);
                    principal.is_key(link.related, &given.values) && pass.tracker.is_put_back::<T>(link.related, &principal.key(), &given.values)
                }
                Found::Waiting(held) if has_other_key(held) => false,
                _ => true,
            };
            if is_linked {
                principal.refer(link.related, &mut given);
                given.holder_key = link.related;
            }
            related.push(Related::new(position, link, pass.related(entity, given, found, &step, is_linked)));
        });
        related.extend(left.earlier);
        // One without room may be another list, which has got the memory of that one.
        let is_loaded = was_loaded && memory.has_room(count);
        if !memory.is_none() && !link.single {
            places.push(ListPlace {
                navigation: position,
                memory,
                is_loaded,
            });
        }
        // There is one at most in a navigation to one, whichever copy of the holder had it.
        let mut others = match stop.place {
            Place::Row(row) if has_come && link.single => pass.tracker.graphs.held_at(row, position),
            _ => Vec::new(),
        };
        let is_whole = !link.single && !memory.is_none() && whole.contains(position);
        if left.taken.is_empty() && others.is_empty() && !(is_whole && lists.is_some()) {
            return;
        }
        // One that waited in the queue, or that lacks its key, is still there.
        let there: HashSet<Vec<ValueKey>> = related.iter().filter(|related| related.navigation == position && !related.is_earlier).map(|related| related.snapshot.key()).collect();
        left.taken.retain(|taken| !there.contains(&taken.snapshot.key()));
        others.retain(|other| !there.contains(&other.snapshot.key()));
        if memory.is_none() && !left.taken.is_empty() {
            // It is as if it had not been loaded, so that nothing is missing in it from now on.
            whole.remove(position);
        } else if !memory.is_none() && is_certain && (link.single || is_whole) {
            // One whose key the program has not received may be there without it, or be none that it had.
            let gone = left.taken.iter().chain(&others).filter(|gone| !gone.snapshot.has_unassigned_key());
            taken.extend(gone.filter_map(|gone| Taken::new::<T>(gone, link, principal)));
        }
        if let Some(lists) = lists.as_mut().filter(|_| is_whole) {
            lists.push(List {
                position,
                is_loaded,
                has_kept,
                is_complete: left.taken.is_empty(),
            });
        }
        // They may come back, or only not have been loaded.
        related.extend(left.taken.into_iter().map(|taken| Related { is_earlier: is_certain, ..taken }));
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
    fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, link: Link, _: Memory, mut entities: impl Iterator<Item = &'e T>) {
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

/// Counts the navigations of an entity, and those that hold another one.
#[derive(Default)]
struct Count {
    all: usize,
    filled: usize,
}

impl RelatedVisitor for Count {
    fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, _: Memory, mut entities: impl Iterator<Item = &'e T>) {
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
