//! An entity as the program has it, with those in its navigations. A context keeps what a query returned
//! and what `add` and `update` were given, and finds out with it what the program has changed since, like
//! the snapshots of the change tracker of Entity Framework.

// Only a context uses it.
#![cfg_attr(not(feature = "dbctx"), allow(dead_code))]

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, OnceLock};

use super::navigation::{Link, Memory, RelatedVisitor, RelatedVisitorMut};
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
    /// The values of the defaults and computed columns, with their positions.
    made: OnceLock<Vec<(usize, Value)>>,
    /// Whether `assign_key` has written them into the entity.
    is_assigned: AtomicBool,
    /// Whether a query has returned the row since, so that the program may have them from that.
    is_loaded: AtomicBool,
}

/// The columns that an insert has left to their defaults, with what the entity had there, which stands for
/// "not set". The entity keeps that until `assign_key`, so it is no change.
#[derive(Debug, Clone)]
pub(crate) struct Unset {
    pub(crate) slot: KeySlot,
    pub(crate) columns: Vec<(usize, Value)>,
}

impl PartialEq for Unset {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot) && self.columns == other.columns
    }
}

impl Unset {
    /// What the database made for the column at `position`, once a save has committed it.
    pub(crate) fn made(&self, position: usize) -> Option<&Value> {
        self.columns.iter().find(|(column, _)| *column == position)?;
        self.slot.made().iter().find(|(column, _)| *column == position).map(|(_, value)| value)
    }

    /// Whether the entity still has `value` in the column at `position` since it was added.
    pub(crate) fn is_left(&self, position: usize, value: &Value) -> bool {
        !self.slot.is_assigned() && self.columns.iter().any(|(column, own)| *column == position && is_same(own, value))
    }

    /// This one without the columns that `is_written` accepts, `None` when there are no others.
    pub(crate) fn without(&self, is_written: impl Fn(usize) -> bool) -> Option<Self> {
        let columns: Vec<(usize, Value)> = self.columns.iter().filter(|(position, _)| !is_written(*position)).cloned().collect();
        (!columns.is_empty()).then(|| Unset { slot: Arc::clone(&self.slot), columns })
    }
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

    /// The values of the defaults and computed columns, once a save has committed them.
    pub(crate) fn made(&self) -> &[(usize, Value)] {
        self.made.get().map_or(&[], Vec::as_slice)
    }

    pub(crate) fn set_made(&self, values: Vec<(usize, Value)>) {
        let _ = self.made.set(values);
    }

    pub(crate) fn is_assigned(&self) -> bool {
        self.is_assigned.load(Ordering::Relaxed)
    }

    pub(crate) fn is_loaded(&self) -> bool {
        self.is_loaded.load(Ordering::Relaxed)
    }

    /// Records that a query has returned the row.
    pub(crate) fn load(&self) {
        self.is_loaded.store(true, Ordering::Relaxed);
    }

    /// Writes the values of the defaults and computed columns into `entity`. A field that the program has
    /// set since stays.
    pub(crate) fn assign_made<E: EntityValues>(&self, entity: &mut E) {
        if self.made().is_empty() {
            return;
        }
        let values = entity.values();
        for (position, value) in self.made() {
            if !E::DEFAULTS.contains(position) || E::is_unset(*position, &values[*position]) {
                entity.set_made(*position, value.clone());
            }
        }
        self.is_assigned.store(true, Ordering::Relaxed);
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
    /// Where its new row version will be, and what the database calculates for an update.
    pub(crate) version: Option<KeySlot>,
    /// The columns that its insert has left to their defaults, as far as the program has not set them since.
    pub(crate) unset: Option<Unset>,
    /// What the database has made for its insert.
    pub(crate) made: Option<KeySlot>,
    /// The number of the insert that the last call queued for the entity, by which the queue and the saves
    /// know it. `0` for one with a row.
    pub(crate) number: u64,
    /// When it was taken, by `now`.
    pub(crate) time: u64,
    /// Since when its own columns are known. `load` only adds to what is in its navigations.
    pub(crate) since: u64,
    /// The number of the copy of the entity, since the program can have more than one: a query returns a new
    /// one, and `add` and `update` are given one that the context has seen before.
    pub(crate) copy: u64,
    /// The same, or for one into which `load` has put more, the number that it had before. The program may still have
    /// a clone of that, so they are two.
    pub(crate) origin: u64,
    /// Where the program had it in memory when `add` or `update` was given it. `0` when that does not tell.
    pub(crate) address: usize,
    /// Whether it was given on its own then, or a query returned it so, and not in the graph of another one.
    pub(crate) is_alone: bool,
    /// The entities that its navigations hold.
    pub(crate) related: Vec<Related>,
    /// The lists that the program got as a whole: a query loaded them, or the context added the entity. What is
    /// missing in such a one, the program has taken out.
    pub(crate) whole: Lists,
    /// Those that `load` need not load, like `IsLoaded` of Entity Framework. It may only have loaded a part of
    /// the others.
    pub(crate) loaded: Lists,
    /// The memory of its lists, of those that have some.
    pub(crate) places: Vec<ListPlace>,
    /// What `load` has put into its navigations since a graph of another one had it.
    pub(crate) loads: Vec<Arc<Load>>,
    /// Whether nothing else is known: neither what the program has changed in its columns, nor what the other
    /// navigations held. Its place in a graph tells that, or its row.
    pub(crate) is_partial: bool,
    /// Where the entity was in memory when `load` was given it, `0` for one that it never was.
    pub(crate) loaded_at: usize,
}

/// What `load` has put into one navigation of an entity.
#[derive(Debug)]
pub(crate) struct Load {
    pub(crate) time: u64,
    pub(crate) navigation: usize,
    /// Whether nothing was there before.
    pub(crate) is_all: bool,
    pub(crate) related: Vec<Related>,
    /// The memory of a list, and whether that has all rows.
    pub(crate) list: Option<(ListPlace, bool)>,
}

impl Load {
    /// Adds this one to those before, of which it leaves none that tells nothing more.
    pub(crate) fn add_to(self: &Arc<Self>, loads: &mut Vec<Arc<Load>>) {
        loads.retain(|earlier| earlier.navigation != self.navigation || !(self.is_all || earlier.related.is_empty()));
        loads.push(Arc::clone(self));
    }
}

/// Where a list of an entity is in memory.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListPlace {
    /// The position of the navigation.
    pub(crate) navigation: usize,
    pub(crate) memory: Memory,
    /// Whether a query has returned the list there.
    pub(crate) is_loaded: bool,
}

/// Lists of an entity, by the positions of their navigations. Those after the first 64 are never among them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Lists(u64);

impl Lists {
    pub(crate) const ALL: Self = Lists(u64::MAX);

    fn bit(position: usize) -> u64 {
        u32::try_from(position).ok().and_then(|position| 1u64.checked_shl(position)).unwrap_or(0)
    }

    pub(crate) fn contains(self, position: usize) -> bool {
        self.0 & Self::bit(position) != 0
    }

    pub(crate) fn insert(&mut self, position: usize) {
        self.0 |= Self::bit(position);
    }

    pub(crate) fn remove(&mut self, position: usize) {
        self.0 &= !Self::bit(position);
    }

    /// Those that are among the `others` too.
    pub(crate) fn and(self, others: Self) -> Self {
        Lists(self.0 & others.0)
    }

    /// Those that are not among the `others`.
    pub(crate) fn without(self, others: Self) -> Self {
        Lists(self.0 & !others.0)
    }

    /// Whether all of them are among the `others` too.
    pub(crate) fn are_in(self, others: Self) -> bool {
        self.0 & !others.0 == 0
    }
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
    pub(crate) foreign_key: Option<(&'static [usize], &'static [usize])>,
    /// Whether the navigation held it before, but not when the context last saw the holder.
    pub(crate) is_earlier: bool,
    pub(crate) snapshot: Arc<Snapshot>,
}

/// The position of a navigation, and the key of an entity in it.
pub(crate) type Spot = (usize, Vec<ValueKey>);

impl Related {
    pub(crate) fn spot(&self) -> Spot {
        (self.navigation, self.snapshot.key())
    }

    pub(crate) fn new(navigation: usize, link: Link, snapshot: Arc<Snapshot>) -> Self {
        Related {
            navigation,
            foreign_key: link.on_dependent.then_some((link.entity, link.related)),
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
        let loaded = Loaded::of(entity);
        (!E::KEY.is_empty() || !loaded.related.is_empty()).then(|| Snapshot {
            is_alone: true,
            ..loaded.into_snapshot(entity)
        })
    }

    /// The same for an entity in a navigation of another one.
    pub(crate) fn of_related<E: EntityValues>(entity: &E) -> Self {
        Loaded::of(entity).into_snapshot(entity)
    }

    /// The snapshot of an entity that another one refers to, and that is not looked into. `before` is what the context
    /// knows of its lists.
    pub(crate) fn of_reference<E: EntityValues>(entity: &E, given: Given, before: Option<&Snapshot>) -> Self {
        let Loaded { related, mut places, .. } = Loaded::of(entity);
        for place in &mut places {
            place.is_loaded = before.and_then(|before| before.place_in(place.navigation, place.memory)).is_some_and(|place| place.is_loaded);
        }
        let whole = before.map_or_else(Lists::default, Self::whole_lists);
        Snapshot {
            related,
            whole,
            loaded: before.map_or_else(Lists::default, |before| before.loaded.and(whole)),
            places,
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
        let (time, copy) = (now(), next_copy());
        Snapshot {
            entity: EntityType::of::<E>(),
            values,
            holder_key: &[],
            is_assigned: (!keys.is_empty()).then(Arc::default),
            keys,
            version: None,
            unset: None,
            made: None,
            number: 0,
            time,
            since: time,
            copy,
            origin: copy,
            address: 0,
            is_alone: false,
            related: Vec::new(),
            whole: Lists::default(),
            loaded: Lists::default(),
            places: Vec::new(),
            loads: Vec::new(),
            is_partial: false,
            loaded_at: 0,
        }
    }
}

/// Takes the snapshots of the entities in the navigations as they are.
#[derive(Default)]
struct Loaded {
    related: Vec<Related>,
    /// The lists with memory: they were loaded, though there may have been nothing.
    whole: Lists,
    places: Vec<ListPlace>,
}

impl Loaded {
    fn of<E: EntityValues>(entity: &E) -> Self {
        let mut loaded = Loaded::default();
        entity.visit_related(&mut loaded);
        loaded
    }

    /// The snapshot of `entity`, which has these navigations.
    fn into_snapshot<E: EntityValues>(self, entity: &E) -> Snapshot {
        Snapshot {
            related: self.related,
            whole: self.whole,
            loaded: self.whole,
            places: self.places,
            ..Snapshot::queued::<E>(entity.values().into(), Vec::new())
        }
    }
}

impl RelatedVisitor for Loaded {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>) {
        if !memory.is_none() && !link.single {
            self.whole.insert(position);
            self.places.push(ListPlace {
                navigation: position,
                memory,
                is_loaded: true,
            });
        }
        self.related.extend(entities.map(|entity| Related::new(position, link, Arc::new(Snapshot::of_related(entity)))));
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
            None => is_same(self.made_at(position).unwrap_or(&self.values[position]), value),
        }
    }

    /// The default that the row has got in the column at `position`.
    fn made_at(&self, position: usize) -> Option<&Value> {
        self.unset.as_ref()?.made(position)
    }

    /// The columns that `given`, the same entity later, still has as its insert has left them.
    pub(crate) fn still_unset(&self, given: &Given) -> Option<Unset> {
        let unset = self.unset.as_ref()?;
        unset.without(|position| !unset.is_left(position, given.own(position)))
    }

    /// The values of its row, as far as the program had them: with the real keys and the new row version.
    pub(crate) fn latest_values(&self) -> Vec<Value> {
        let version = self.entity.row_version.zip(self.version.as_ref().and_then(|slot| slot.get()));
        let value = |position: usize| match version {
            Some((column, version)) if column == position => Value::Int(version),
            _ => self.current(position),
        };
        (0..self.values.len()).map(value).collect()
    }

    /// The entities that its navigations held, also those from before it was last seen.
    pub(crate) fn had_spots(&self) -> HashSet<Spot> {
        self.related.iter().map(Related::spot).collect()
    }

    /// Those that they held then.
    pub(crate) fn held_spots(&self) -> HashSet<Spot> {
        self.related.iter().filter(|related| !related.is_earlier).map(Related::spot).collect()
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
        let is_left = || self.unset.as_ref().is_some_and(|unset| unset.is_left(position, value));
        self.missing_key_at(position).is_some_and(|key| is_same(&key.own, value)) || self.is_current(position, value) || is_new_version() == Some(true) || is_left()
    }

    /// Whether an entity with `values` has the same key.
    pub(crate) fn has_key(&self, values: &[Value]) -> bool {
        self.entity.key.iter().all(|&position| self.is_current(position, &values[position]))
    }

    /// Whether the program has the entity without its key.
    pub(crate) fn has_no_key(&self) -> bool {
        self.entity.key.iter().any(|&position| is_empty(self.missing_key_at(position).map_or(&self.values[position], |key| &key.own)))
    }

    /// The key of its row, with the real ones that there are.
    pub(crate) fn key(&self) -> Vec<ValueKey> {
        self.entity.key.iter().map(|&position| ValueKey(self.current(position))).collect()
    }

    /// What tells it from another one: its key, or all its values when it has none.
    pub(crate) fn identity(&self) -> Vec<ValueKey> {
        if self.entity.key.is_empty() { self.current_values() } else { self.key() }
    }

    /// The value in the column at `position` of the row, with the real key when there is one.
    fn current(&self, position: usize) -> Value {
        match self.generated_at(position).and_then(|generated| generated.slot.get()) {
            Some(key) => Value::Int(key),
            None => self.made_at(position).unwrap_or(&self.values[position]).clone(),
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

    /// The lists that the program got as a whole, of an entity with its key. This is no copy that `add` was
    /// given when that has never got one.
    pub(crate) fn whole_lists(&self) -> Lists {
        if self.has_unassigned_key() { Lists::default() } else { self.whole }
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

    /// This one, when nobody knows whether the program has taken out those that are `doubtful`. A new one that is
    /// missing always counts.
    pub(crate) fn without(mut self, is_doubtful: impl Fn(&Related) -> bool) -> Self {
        for related in self.related.iter_mut().filter(|related| !related.is_earlier && !related.snapshot.has_no_key() && is_doubtful(related)) {
            related.is_earlier = true;
            self.whole.remove(related.navigation);
        }
        self
    }

    /// This one, once `load` has put more into a navigation of the entity.
    pub(crate) fn with_load(mut self, load: &Arc<Load>) -> Self {
        let came: HashSet<Vec<ValueKey>> = load.related.iter().map(|related| related.snapshot.identity()).collect();
        // There is one at most where there is no list.
        let stays = |related: &Related| load.list.is_some() && !came.contains(&related.snapshot.identity());
        self.related.retain(|related| related.navigation != load.navigation || stays(related));
        self.related.extend(load.related.iter().cloned());
        if let Some((place, is_complete)) = load.list {
            self.whole.insert(place.navigation);
            if is_complete {
                self.loaded.insert(place.navigation);
            }
            self.places.retain(|other| other.navigation != place.navigation);
            self.places.push(place);
        }
        self.time = load.time;
        load.add_to(&mut self.loads);
        self
    }

    /// This one with what `load` has put into `later` since, another snapshot of the same row. `None` when that is
    /// nothing.
    pub(crate) fn with_loads_of(&self, later: &Snapshot) -> Option<Self> {
        let mut loads = later.loads.iter().filter(|load| load.time > self.time).peekable();
        loads.peek()?;
        Some(loads.fold(self.clone(), Snapshot::with_load))
    }

    /// The number of the entities that its navigations held when the context last saw it.
    pub(crate) fn number_of_related(&self) -> usize {
        self.related.iter().filter(|related| !related.is_earlier).count()
    }

    /// Whether queries have returned lists of it, and `other` has none of them where it was.
    pub(crate) fn has_lists_elsewhere(&self, other: &Snapshot) -> bool {
        let is_there = |place: &ListPlace| other.place_in(place.navigation, place.memory).is_some();
        self.places.iter().any(|place| place.is_loaded) && !self.places.iter().any(is_there)
    }

    /// The place of the list at `position`, if that is still in `memory`.
    pub(crate) fn place_in(&self, position: usize, memory: Memory) -> Option<&ListPlace> {
        self.places.iter().find(|place| place.navigation == position && place.memory == memory)
    }

    /// The entities that the navigation at `position` held.
    pub(crate) fn related_at(&self, position: usize) -> impl Iterator<Item = &Arc<Snapshot>> {
        self.related.iter().filter(move |related| related.navigation == position).map(|related| &related.snapshot)
    }

    /// Whether the entity refers to `related`, which one of its navigations held, or that refers to it.
    pub(crate) fn is_related_to(&self, related: &Related) -> bool {
        let is_key = |(&column, &key): (&usize, &usize)| related.snapshot.is_current(key, &self.values[column]) || is_same(&self.values[column], &related.snapshot.values[key]);
        related.foreign_key.is_none_or(|(columns, keys)| columns.iter().zip(keys).all(is_key))
    }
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
        for slot in self.unset.iter().map(|unset| &unset.slot).chain(&self.made).chain(&self.version) {
            slot.assign_made(entity);
        }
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

    /// Whether the database has made `value` for the column at `position`.
    fn has_made(&self, position: usize, value: &Value) -> bool {
        let slots = self.unset.iter().map(|unset| &unset.slot).chain(&self.made).chain(&self.version);
        slots.flat_map(|slot| slot.made()).any(|(column, made)| *column == position && is_same(made, value))
    }

    /// Whether an entity with `values` is like the one that was queued: they are the same, apart from
    /// the keys and the row version that it gets.
    pub(crate) fn is_of<E: EntityValues>(&self, values: &[Value]) -> bool {
        self.values.iter().zip(values).enumerate().all(|(position, (queued, value))| match self.key_at(position) {
            // Another key of its own makes it another entity.
            Some(Key { own, generated: Some(generated), .. }) if E::GENERATED.contains(&position) => {
                is_same(own, value) || [Some(0), Some(generated.temporary), generated.slot.get()].into_iter().flatten().any(|key| *value == Value::Int(key))
            }
            Some(_) => true,
            None => is_same(queued, value) || (self.version.is_some() && E::ROW_VERSION == Some(position)) || self.has_made(position, value),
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
            if let Some(found) = queued.iter().rposition(|snapshot| snapshot.is_of::<T>(&values) && entity.is_link_of(snapshot)) {
                let snapshot = queued.remove(found);
                self.assigned |= snapshot.assign(entity);
                if let Some(version) = snapshot.version.as_ref().and_then(|slot| slot.get()) {
                    entity.set_row_version(version);
                }
            }
        }
    }
}
