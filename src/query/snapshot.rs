//! An entity as the program has it, with those in its navigations. A context keeps what a query returned
//! and what `add` and `update` were given, and finds out with it what the program has changed since, like
//! the snapshots of the change tracker of Entity Framework.

// Only a context uses it.
#![cfg_attr(not(feature = "dbctx"), allow(dead_code))]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, OnceLock};

use super::navigation::{Link, RelatedVisitor, RelatedVisitorMut};
use super::value::{ValueKey, is_empty, is_same};
use super::{EntityValues, Value};

/// Where `save_changes` puts a value the database generated: the key of an insert or the row
/// version of an update. Clones of the change share it, so the value reaches the `Added` or
/// `Updated` that the table returned.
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
    pub(crate) fn share(&self) -> Option<i64> {
        self.is_shared.store(true, Ordering::Relaxed);
        // A save in another thread may be setting the key. With its own fence, that save sees this,
        // or this sees the key.
        fence(Ordering::SeqCst);
        self.get()
    }
}

/// A key that the database generates.
#[derive(Debug, Clone)]
pub(crate) struct Generated {
    /// Where it is once a save has committed it.
    pub(crate) slot: KeySlot,
    /// The number that stands for it until then.
    pub(crate) temporary: i64,
}

/// A column of an entity that gets a key in place of what the program has there.
#[derive(Debug, Clone)]
pub(crate) struct Key {
    pub(crate) position: usize,
    /// What the program has.
    pub(crate) own: Value,
    /// Set when the database generates the key. Otherwise it is among the values of the entity.
    pub(crate) generated: Option<Generated>,
}

/// The values of an entity on its way into the queue.
#[derive(Debug)]
pub(crate) struct Given {
    /// Those that are queued, with the keys that it gets.
    pub(crate) values: Vec<Value>,
    pub(crate) keys: Vec<Key>,
    /// The columns of the foreign key that it has from the list of another entity, its holder.
    pub(crate) holder_key: &'static [usize],
}

impl Given {
    /// What the program has in the column at `position`.
    pub(crate) fn own(&self, position: usize) -> &Value {
        self.keys.iter().find(|key| key.position == position).map_or(&self.values[position], |key| &key.own)
    }

    /// The same for all columns.
    pub(crate) fn own_values(&self) -> Vec<ValueKey> {
        (0..self.values.len()).map(|position| ValueKey(self.own(position).clone())).collect()
    }

    /// The key that the database generates for the column at `position`.
    pub(crate) fn generated_at(&self, position: usize) -> Option<&Generated> {
        self.keys.iter().find(|key| key.position == position)?.generated.as_ref()
    }

    /// Puts `key` into the column at `position`.
    pub(crate) fn put(&mut self, position: usize, key: Value, generated: Option<Generated>) {
        let own = std::mem::replace(&mut self.values[position], key);
        match self.keys.iter_mut().find(|key| key.position == position) {
            Some(key) => key.generated = generated,
            None => self.keys.push(Key { position, own, generated }),
        }
    }

    /// Makes `generated` the key of the entity, which is in the column at `position`: it is the one that
    /// waits to be added with it.
    pub(crate) fn take_key(&mut self, position: usize, generated: Generated) {
        generated.slot.share();
        self.put(position, Value::Int(generated.temporary), Some(generated));
    }
}

/// What a context needs to know of the type of an entity.
#[derive(Debug)]
pub(crate) struct EntityType {
    pub(crate) table: &'static str,
    pub(crate) columns: &'static [&'static str],
    pub(crate) key: &'static [usize],
    /// The key that the database generates.
    pub(crate) generated: &'static [usize],
    pub(crate) row_version: Option<usize>,
}

impl EntityType {
    pub(crate) const fn of<E: EntityValues>() -> &'static Self {
        const {
            &EntityType {
                table: E::TABLE,
                columns: E::COLUMNS,
                key: E::KEY,
                generated: E::GENERATED,
                row_version: E::ROW_VERSION,
            }
        }
    }
}

/// An entity that a query returned, or that `add` or `update` was given.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub(crate) entity: &'static EntityType,
    /// Its values, with the keys that it gets.
    pub(crate) values: Arc<[Value]>,
    pub(crate) keys: Vec<Key>,
    /// The columns of the foreign key that it had from the list of another entity, its holder.
    pub(crate) holder_key: &'static [usize],
    /// Whether `assign_key` has written the keys into the entity, for one that gets some.
    pub(crate) is_assigned: Option<Arc<AtomicBool>>,
    /// Where its new row version will be.
    pub(crate) version: Option<KeySlot>,
    /// The number of the insert that the last call queued for the entity, by which the queue and the saves
    /// know it. `0` for one with a row.
    pub(crate) number: u64,
    /// When it was taken, by `now`.
    pub(crate) time: u64,
    /// The number of the copy of the entity, since the program can have more than one: a query returns a new
    /// one, and `add` and `update` are given one that the context has seen before.
    pub(crate) copy: u64,
    /// Where the program had it in memory when `add` or `update` was given it. `0` when that does not tell.
    pub(crate) address: usize,
    /// Whether it was given on its own then, and not in the graph of another one.
    pub(crate) is_alone: bool,
    /// The entities that its navigations hold.
    pub(crate) related: Vec<Related>,
}

/// Where the program has `entity` in memory. Two that are there at the same time have two addresses.
pub(crate) fn address_of<E>(entity: &E) -> usize {
    std::ptr::from_ref(entity).addr()
}

/// An entity in a navigation of another one, the holder.
#[derive(Debug, Clone)]
pub(crate) struct Related {
    /// The position of the navigation.
    pub(crate) navigation: usize,
    /// The columns of the foreign key with which the holder refers to it. `None` when it refers to the
    /// holder.
    pub(crate) foreign_key: Option<&'static [usize]>,
    /// Whether the navigation held it before, but not when the context last saw the holder.
    pub(crate) is_earlier: bool,
    pub(crate) snapshot: Arc<Snapshot>,
}

impl Related {
    pub(crate) fn new(navigation: usize, link: Link, snapshot: Arc<Snapshot>) -> Self {
        Related {
            navigation,
            foreign_key: link.on_dependent.then_some(link.entity),
            is_earlier: false,
            snapshot,
        }
    }
}

/// The number of the next copy.
pub(crate) fn next_copy() -> u64 {
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    GIVEN.fetch_add(1, Ordering::Relaxed) + 1
}

static CLOCK: AtomicU64 = AtomicU64::new(0);

/// The time, in the order of the snapshots: only `next_time` moves it on.
pub(crate) fn now() -> u64 {
    CLOCK.load(Ordering::Relaxed)
}

/// A time after that of every snapshot so far. The later ones have at least this one.
pub(crate) fn next_time() -> u64 {
    CLOCK.fetch_add(1, Ordering::Relaxed) + 1
}

impl Snapshot {
    /// The snapshot of an entity that a query returned. `None` when no context tracks it: an entity
    /// without a key, as in Entity Framework, that holds no other one.
    pub fn of<E: EntityValues>(entity: &E) -> Option<Self> {
        let mut related = Loaded(Vec::new());
        entity.visit_related(&mut related);
        (!E::KEY.is_empty() || !related.0.is_empty()).then(|| Snapshot {
            related: related.0,
            ..Self::queued::<E>(entity.values().into(), Vec::new())
        })
    }


    /// The snapshot of an entity that another one refers to, and that is not looked into.
    pub(crate) fn of_reference<E: EntityValues>(entity: &E, given: Given) -> Self {
        let mut related = Loaded(Vec::new());
        entity.visit_related(&mut related);
        Snapshot {
            related: related.0,
            ..Self::given::<E>(given)
        }
    }

    /// The snapshot of an entity with what it was given on its way into the queue.
    pub(crate) fn given<E: EntityValues>(given: Given) -> Self {
        Snapshot {
            holder_key: given.holder_key,
            ..Self::queued::<E>(given.values.into(), given.keys)
        }
    }

    /// The snapshot of an entity that is queued with `values` and gets `keys`.
    pub(crate) fn queued<E: EntityValues>(values: Arc<[Value]>, keys: Vec<Key>) -> Self {
        Snapshot {
            entity: EntityType::of::<E>(),
            values,
            holder_key: &[],
            is_assigned: (!keys.is_empty()).then(Arc::default),
            keys,
            version: None,
            number: 0,
            time: now(),
            copy: next_copy(),
            address: 0,
            is_alone: false,
            related: Vec::new(),
        }
    }
}

/// Takes the snapshots of the entities in the navigations as they are.
struct Loaded(Vec<Related>);

impl RelatedVisitor for Loaded {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, entities: impl Iterator<Item = &'e T>) {
        self.0.extend(entities.map(|entity| {
            let mut related = Loaded(Vec::new());
            entity.visit_related(&mut related);
            let snapshot = Snapshot {
                related: related.0,
                ..Snapshot::queued::<T>(entity.values().into(), Vec::new())
            };
            Related::new(position, link, Arc::new(snapshot))
        }));
    }
}

// What the program has changed

impl Snapshot {
    /// The key that the column at `position` gets, `None` when it stays as it is.
    fn key_at(&self, position: usize) -> Option<&Key> {
        self.keys.iter().find(|key| key.position == position)
    }

    /// The same, unless the entity has it by now.
    fn missing_key_at(&self, position: usize) -> Option<&Key> {
        self.key_at(position).filter(|_| !self.is_assigned.as_ref().is_some_and(|assigned| assigned.load(Ordering::Relaxed)))
    }

    /// Whether the program gave the entity another foreign key in `columns` than the one of the list that
    /// holds it, then or in the values `given`. Without a key in these, it has none.
    pub(crate) fn has_other_key(&self, columns: &[usize], given: &Given) -> bool {
        let is_changed = |&column: &usize| !self.had(column, given.own(column));
        let is_unset = columns.iter().all(|&column| *given.own(column) == Value::Int(0));
        !is_unset && (*self.holder_key != *columns || columns.iter().any(is_changed))
    }

    /// Whether the entity gets a key from one of its own navigations in the column at `position`, which the
    /// program has not received.
    pub(crate) fn lacks(&self, position: usize) -> bool {
        !self.holder_key.contains(&position) && self.missing_key_at(position).is_some()
    }

    /// Whether the column at `position` has `value` in the row, with the real keys that there are.
    pub(crate) fn is_current(&self, position: usize, value: &Value) -> bool {
        match self.generated_at(position).and_then(|generated| generated.slot.get()) {
            Some(key) => *value == Value::Int(key),
            None => is_same(&self.values[position], value),
        }
    }

    /// The key that the database generates for the column at `position`.
    pub(crate) fn generated_at(&self, position: usize) -> Option<&Generated> {
        self.key_at(position)?.generated.as_ref()
    }

    /// Whether the program had `value` in the column at `position`, or got it since.
    pub(crate) fn had(&self, position: usize, value: &Value) -> bool {
        let is_new_version = || {
            let version = self.version.as_ref().filter(|_| self.entity.row_version == Some(position))?;
            Some(*value == Value::Int(version.get()?))
        };
        self.missing_key_at(position).is_some_and(|key| is_same(&key.own, value)) || self.is_current(position, value) || is_new_version() == Some(true)
    }

    /// Whether an entity with `values` has the same key.
    pub(crate) fn has_key(&self, values: &[Value]) -> bool {
        self.entity.key.iter().all(|&position| self.is_current(position, &values[position]))
    }

    /// Whether the program has the entity without its key.
    fn has_no_key(&self) -> bool {
        self.entity.key.iter().any(|&position| is_empty(self.missing_key_at(position).map_or(&self.values[position], |key| &key.own)))
    }

    /// The key of its row, with the real ones that there are.
    pub(crate) fn key(&self) -> Vec<ValueKey> {
        self.entity.key.iter().map(|&position| ValueKey(self.current(position))).collect()
    }

    /// The value in the column at `position` of the row, with the real key when there is one.
    fn current(&self, position: usize) -> Value {
        match self.generated_at(position).and_then(|generated| generated.slot.get()) {
            Some(key) => Value::Int(key),
            None => self.values[position].clone(),
        }
    }

    /// The key of its own that the database generates for the entity, which a call has queued.
    pub(crate) fn generated_key(&self) -> Option<&Generated> {
        self.entity.key.first().and_then(|&position| self.generated_at(position))
    }

    /// Whether the entity waits for the database to generate its key, but no call has queued it.
    pub(crate) fn is_ignored(&self) -> bool {
        let key = self.entity.generated.first();
        key.is_some_and(|&position| self.key_at(position).is_none() && self.values[position] == Value::Int(0))
    }

    /// Whether the program had the values of `given` in every column.
    pub(crate) fn is_like(&self, given: &Given) -> bool {
        self.is_like_without(&[], given)
    }

    /// The same without those in `columns`.
    pub(crate) fn is_like_without(&self, columns: &[usize], given: &Given) -> bool {
        (0..self.values.len()).all(|position| columns.contains(&position) || self.had(position, given.own(position)))
    }

    /// What the program had in the column at `position` before the entity got its keys.
    fn own(&self, position: usize) -> &Value {
        self.key_at(position).map_or(&self.values[position], |key| &key.own)
    }

    /// The same for all columns.
    pub(crate) fn own_values(&self) -> Vec<ValueKey> {
        (0..self.values.len()).map(|position| ValueKey(self.own(position).clone())).collect()
    }

    /// Whether the entity is just as it was, without the keys that it has got since.
    pub(crate) fn is_unchanged(&self, given: &Given) -> bool {
        (0..self.values.len()).all(|position| is_same(self.own(position), given.own(position)))
    }

    /// The values that the program has once the entity has got its keys.
    pub(crate) fn current_values(&self) -> Vec<ValueKey> {
        (0..self.values.len()).map(|position| ValueKey(self.current(position))).collect()
    }

    /// The key that the program has not received, when it still has `own` in the column at `position`.
    pub(crate) fn key_in_place_of(&self, position: usize, own: &Value) -> Option<(Value, Option<Generated>)> {
        let key = self.missing_key_at(position).filter(|key| is_same(&key.own, own))?;
        let real = key.generated.as_ref().and_then(|generated| generated.slot.get());
        Some((real.map_or_else(|| self.values[position].clone(), Value::Int), key.generated.clone()))
    }

    /// Whether a save has added the entity, but `assign_key` has not written its key into it.
    pub(crate) fn has_unassigned_key(&self) -> bool {
        let keys = self.entity.key.iter().filter_map(|&position| self.missing_key_at(position)?.generated.as_ref());
        keys.into_iter().any(|generated| generated.slot.get().is_some())
    }

    /// Keeps the entities to which this one still refers, though its navigations no longer hold them: they may
    /// come back, or only not have been loaded. `before` is what the copy was.
    pub(crate) fn with_principals_of(mut self, before: Option<&Snapshot>) -> Self {
        let is_empty = |navigation: usize| !self.related.iter().any(|related| related.navigation == navigation);
        let is_left = |related: &&Related| related.foreign_key.is_some() && is_empty(related.navigation) && self.is_related_to(related);
        let left = before.into_iter().flat_map(|before| &before.related).filter(is_left);
        let left: Vec<Related> = left.map(|related| Related { is_earlier: true, ..related.clone() }).collect();
        self.related.extend(left);
        self
    }

    /// The number of the entities that its navigations held when the context last saw it.
    pub(crate) fn number_of_related(&self) -> usize {
        self.related.iter().filter(|related| !related.is_earlier).count()
    }

    /// The entities that the navigation at `position` held.
    pub(crate) fn related_at(&self, position: usize) -> impl Iterator<Item = &Arc<Snapshot>> {
        self.related.iter().filter(move |related| related.navigation == position).map(|related| &related.snapshot)
    }

    /// Whether the entity refers to `related`, which one of its navigations held, or that refers to it.
    pub(crate) fn is_related_to(&self, related: &Related) -> bool {
        let is_key = |(&column, &key): (&usize, &usize)| related.snapshot.is_current(key, &self.values[column]) || is_same(&self.values[column], &related.snapshot.values[key]);
        related.foreign_key.is_none_or(|columns| columns.iter().zip(related.snapshot.entity.key).all(is_key))
    }

    /// How much `entity` is unlike what the program had.
    pub(crate) fn distance<E: EntityValues>(&self, entity: &E) -> Distance {
        self.distance_in(&[], entity)
    }

    /// The same for one in the list of its holder, to which it refers with the foreign key in `columns`:
    /// whether that or the navigation beside it has changed is told apart.
    pub(crate) fn distance_in<E: EntityValues>(&self, columns: &[usize], entity: &E) -> Distance {
        let values = entity.values();
        let others = (0..values.len()).filter(|&position| !columns.contains(&position) && !self.had(position, &values[position]));
        // The program does not change the row version, so another one tells more than all the rest.
        let own = others.map(|position| if self.entity.row_version == Some(position) { 1000 } else { 1 }).sum();
        let mut measure = Measure {
            snapshot: self,
            values: &values,
            holder_key: columns,
            distance: Distance {
                own,
                has_moved: columns.iter().any(|&position| !self.had(position, &values[position])),
                ..Distance::default()
            },
        };
        entity.visit_related(&mut measure);
        measure.distance
    }
}

/// How much an entity is unlike a snapshot, together with those that its navigations hold.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Distance {
    /// The number of its own columns with other values.
    pub(crate) own: usize,
    /// The number of those of the others in its navigations. Of one with a key that was not there, all
    /// columns count: it could have as many other values if it was.
    pub(crate) changed: usize,
    /// The number of all columns of the new entities that were not there. The program adds these, so they
    /// tell less.
    pub(crate) new: usize,
    /// The number of the entities with a key that are no longer there, and have none in their place.
    pub(crate) left: usize,
    /// The number of the new entities that are no longer there, which tells as little.
    pub(crate) gone: usize,
    /// Whether what it says of its holder is something else.
    pub(crate) has_moved: bool,
}

impl Distance {
    /// The number of the changes, without the new entities that came or left.
    pub(crate) fn changes(&self) -> usize {
        self.own + self.changed + self.left
    }
}

struct Measure<'a> {
    snapshot: &'a Snapshot,
    /// Those of the entity.
    values: &'a [Value],
    /// The columns of the foreign key to its holder.
    holder_key: &'a [usize],
    distance: Distance,
}

impl RelatedVisitor for Measure<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, entities: impl Iterator<Item = &'e T>) {
        if link.on_dependent && *link.entity == *self.holder_key {
            let mut measure = Measure {
                holder_key: &[],
                distance: Distance::default(),
                ..*self
            };
            measure.visit(position, link, entities);
            self.distance.has_moved |= measure.distance != Distance::default();
            return;
        }
        let mut held = ByKey::new(self.snapshot.related.iter().filter(|related| related.navigation == position).collect());
        let related = held.related.clone();
        let mut is_left: Vec<bool> = related.iter().map(|related| !related.is_earlier).collect();
        // Those without a key.
        let mut new: Option<ByValues> = None;
        let (all, mut others) = (&mut self.distance, 0);
        for entity in entities {
            let values = entity.values();
            let has_key = !T::KEY.iter().any(|&position| is_empty(&values[position]));
            let position = if has_key {
                held.find(&values)
            } else {
                let new = new.get_or_insert_with(|| {
                    let new = related.iter().enumerate().filter(|(_, related)| !related.is_earlier && related.snapshot.has_no_key());
                    new.map(|(position, related)| (related.snapshot.own_values(), position)).collect()
                });
                new.take(&values.into_iter().map(ValueKey).collect::<Vec<_>>(), |position| is_left[position])
            };
            let Some(position) = position else {
                *if has_key { &mut others } else { &mut all.new } += size_of(entity);
                continue;
            };
            let distance = related[position].snapshot.distance(entity);
            all.new += distance.new;
            all.gone += distance.gone;
            is_left[position] = false;
            if related[position].is_earlier {
                // It may have changed elsewhere.
                others += distance.changes().min(size_of(entity));
            } else {
                all.changed += distance.own + distance.changed;
                all.left += distance.left;
            }
        }
        // It is one change to take out an entity, and none more to put another one in its place. When the
        // foreign key beside it has changed, that has counted.
        let is_counted = link.on_dependent && link.entity.iter().any(|&column| !self.snapshot.had(column, &self.values[column]));
        let left = related.iter().zip(is_left).filter(|(_, is_left)| *is_left && !is_counted);
        let (gone, left): (Vec<_>, Vec<_>) = left.partition(|(related, _)| related.snapshot.has_no_key());
        all.gone += gone.len();
        all.changed += others;
        all.left += left.len().saturating_sub(others);
    }
}

/// The number of the columns of `entity` and of those that its navigations hold.
fn size_of<E: EntityValues>(entity: &E) -> usize {
    struct Size(usize);

    impl RelatedVisitor for Size {
        fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, entities: impl Iterator<Item = &'e T>) {
            self.0 += entities.map(size_of).sum::<usize>();
        }
    }

    let mut size = Size(E::COLUMNS.len());
    entity.visit_related(&mut size);
    size.0
}

/// The positions of entities by their values, in their order.
#[derive(Default)]
pub(crate) struct ByValues(HashMap<Vec<ValueKey>, VecDeque<usize>>);

impl FromIterator<(Vec<ValueKey>, usize)> for ByValues {
    fn from_iter<I: IntoIterator<Item = (Vec<ValueKey>, usize)>>(entities: I) -> Self {
        let mut by_values = ByValues::default();
        for (values, position) in entities {
            by_values.0.entry(values).or_default().push_back(position);
        }
        by_values
    }
}

impl ByValues {
    /// Takes the first one with these `values`, of those that are left.
    pub(crate) fn take(&mut self, values: &[ValueKey], is_left: impl Fn(usize) -> bool) -> Option<usize> {
        let positions = self.0.get_mut(values)?;
        std::iter::from_fn(|| positions.pop_front()).find(|position| is_left(*position))
    }
}

/// Finds the entities that a navigation held by their keys.
pub(crate) struct ByKey<'a> {
    pub(crate) related: Vec<&'a Related>,
    /// The one after the last that was found: a list mostly keeps its order.
    next: usize,
    /// Their positions by their keys, once the order is another one.
    positions: Option<HashMap<Vec<ValueKey>, usize>>,
}

impl<'a> ByKey<'a> {
    pub(crate) fn new(related: Vec<&'a Related>) -> Self {
        ByKey {
            related,
            next: 0,
            positions: None,
        }
    }

    /// The position of the one with the key that is among `values`.
    pub(crate) fn find(&mut self, values: &[Value]) -> Option<usize> {
        let first = self.related.first()?;
        let position = if self.related.get(self.next).is_some_and(|related| related.snapshot.has_key(values)) {
            self.next
        } else if first.snapshot.entity.key.is_empty() {
            return None;
        } else {
            let positions = self.positions.get_or_insert_with(|| self.related.iter().map(|related| related.snapshot.key()).zip(0..).collect());
            let key: Vec<ValueKey> = first.snapshot.entity.key.iter().map(|&position| ValueKey(values[position].clone())).collect();
            *positions.get(&key)?
        };
        self.next = position + 1;
        Some(position)
    }
}

// Writing the keys into the entities

impl Snapshot {
    /// Writes into `entity` the keys that it gets, those that there are, and into the entities that its
    /// navigations held when it was queued their keys and new row versions. Returns whether the database
    /// generated one of the keys.
    pub(crate) fn assign<E: EntityValues>(&self, entity: &mut E) -> bool {
        let mut assigned = !self.keys.is_empty() && self.assign_keys(entity);
        if !self.related.is_empty() {
            let mut related = AssignRelated {
                related: &self.related,
                assigned,
            };
            entity.visit_related_mut(&mut related);
            assigned = related.assigned;
        }
        assigned
    }

    /// Writes the keys into `entity` alone. A foreign key that the program has changed since stays.
    fn assign_keys<E: EntityValues>(&self, entity: &mut E) -> bool {
        let values = entity.values();
        let (mut assigned, mut is_complete) = (false, true);
        for Key { position, own, generated, .. } in &self.keys {
            let real = generated.as_ref().map(|generated| generated.slot.get());
            match real {
                Some(None) => is_complete = false,
                Some(Some(key)) if E::GENERATED.contains(position) => entity.set_generated_key(key),
                _ if !is_same(own, &values[*position]) => continue,
                Some(Some(key)) => entity.set_foreign_key(*position, Value::Int(key)),
                None => entity.set_foreign_key(*position, self.values[*position].clone()),
            }
            assigned |= real.is_some_and(|key| key.is_some());
        }
        if let Some(is_assigned) = self.is_assigned.as_ref().filter(|_| is_complete) {
            is_assigned.store(true, Ordering::Relaxed);
        }
        assigned
    }

    /// Whether an entity with `values` is like the one that was queued: they are the same, apart from
    /// the keys and the row version that it gets.
    fn is_of<E: EntityValues>(&self, values: &[Value]) -> bool {
        self.values.iter().zip(values).enumerate().all(|(position, (queued, value))| match self.key_at(position) {
            // Another key of its own makes it another entity.
            Some(Key { own, generated: Some(generated), .. }) if E::GENERATED.contains(&position) => {
                is_same(own, value) || [Some(0), Some(generated.temporary), generated.slot.get()].into_iter().flatten().any(|key| *value == Value::Int(key))
            }
            Some(_) => true,
            None => is_same(queued, value) || (self.version.is_some() && E::ROW_VERSION == Some(position)),
        })
    }
}

/// Writes the keys into the entities that the navigations of an entity hold.
struct AssignRelated<'a> {
    related: &'a [Related],
    assigned: bool,
}

impl RelatedVisitorMut for AssignRelated<'_> {
    /// Finds each entity by its values, so that none gets the key of another one when a list has changed
    /// since it was queued.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, entities: impl Iterator<Item = &'e mut T>) {
        let mut queued: Vec<&Snapshot> = self.related.iter().filter(|related| related.navigation == position && !related.is_earlier).map(|related| &*related.snapshot).collect();
        // The first of the list is the last here, so that taking it moves no others.
        queued.reverse();
        for entity in entities {
            let values = entity.values();
            if let Some(found) = queued.iter().rposition(|snapshot| snapshot.is_of::<T>(&values)) {
                let snapshot = queued.remove(found);
                self.assigned |= snapshot.assign(entity);
                if let Some(version) = snapshot.version.as_ref().and_then(|slot| slot.get()) {
                    entity.set_row_version(version);
                }
            }
        }
    }
}
