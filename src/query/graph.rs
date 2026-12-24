//! The entities that `add` queues: the one that it is given, and the new ones that its navigations hold,
//! like the graph that `Add` of Entity Framework goes through. As there, a navigation counts and not
//! the foreign key beside it: each entity gets the key of the one that it is related to.

use std::sync::Arc;

use super::change::{AddedKeys, KeySource, Keys, Lineage};
use super::navigation::{Link, RelatedVisitor};
use super::tracker::{RowId, Standing, Tracker, is_unnumbered};
use super::{Added, Change, EntityValues, Value};

/// The `add` of a source that only queues changes, which this returns.
///
/// # Panics
///
/// Panics when an entity refers to a new one whose key the database generates: nothing would put the
/// real key in place of the temporary one.
pub(crate) fn untracked<E: EntityValues>(entity: &E) -> (Added<E>, Vec<Change>) {
    let mut tracker = Tracker::default();
    let mut added = tracker.add(entity);
    if is_unnumbered::<E>(&entity.values()) {
        added = added.without_temporary_key();
    }
    let refers_to_new = tracker.changes().iter().flat_map(Change::references).any(|reference| tracker.adds(reference));
    assert!(
        !refers_to_new,
        "the source of the table only queues changes, so it cannot give the key of a new entity to those that refer to it: add them once it has one"
    );
    (added, tracker.into_changes())
}

impl Tracker {
    /// Queues an insert of `entity`, and of the entities in its navigations that the context does not
    /// know. With the temporary key of a row that waits to be added, it is that row, as Entity
    /// Framework has one entry for an entity, and takes its place with all that was added with it.
    pub(crate) fn add<E: EntityValues>(&mut self, entity: &E) -> Added<E> {
        let (values, keys) = self.values_of(entity);
        self.drop_replaced::<E>(&values);
        self.add_graph(entity, values, keys, None, false)
    }

    /// Queues the insert of `entity`, which has `values` and gets `keys`: after the new entities to
    /// which it refers, and before those that refer to it. With `again`, it waits to be added already.
    fn add_graph<E: EntityValues>(&mut self, entity: &E, mut values: Vec<Value>, mut keys: Keys, step: Option<Step<'_>>, again: bool) -> Added<E> {
        let lineage = Lineage::next(step.map_or(0, |step| step.holder.number));
        let stop = Stop {
            table: E::TABLE,
            number: lineage.number,
            step,
        };
        let mut related = Vec::new();
        entity.visit_related(&mut Principals {
            tracker: self,
            stop: &stop,
            values: &mut values,
            keys: &mut keys,
            related: &mut related,
        });

        let change = self.with_keys(Change::insert_values::<E>(values)).of(lineage);
        let (key, queued) = (change.returning_slot().cloned(), change.queued_row().and_then(RowId::number));
        let generated = change.temporary_key().zip(E::GENERATED.first());
        let generated = generated.map(|((temporary, slot), &position)| (position, KeySource::Generated(Arc::clone(slot), temporary)));
        let values = Arc::clone(change.values().expect("an insert has values"));
        self.queue_insert(change, again);

        let principal = Principal {
            columns: E::COLUMNS,
            key: E::KEY,
            values: &values,
            generated: generated.as_ref(),
            keys: &keys,
        };
        entity.visit_related(&mut Dependents {
            tracker: self,
            stop: &stop,
            principal,
            related: &mut related,
        });
        // `Added` has the key of the entity that `add` was given.
        if step.is_some() {
            keys.extend(generated);
        }
        let keys = AddedKeys {
            keys,
            version: None,
            values,
            related,
        };
        Added::new(key, queued, keys)
    }

    /// Queues an entity that a navigation holds. One that the context knows stays as it is when the
    /// holder refers to it. When it refers to the holder, it may have referred to another one before, so
    /// it is added again if it waits to be added, or else updated.
    fn add_related<E: EntityValues>(&mut self, entity: &E, step: Step<'_>) -> AddedKeys {
        let (mut values, mut keys) = self.values_of(entity);
        let mut version = None;
        if let Some(principal) = step.principal {
            principal.refer(step.link.related, &mut values, &mut keys);
            let has_temporary_key = keys.iter().any(|(position, _)| E::GENERATED.contains(position));
            match self.standing::<E>(&values) {
                Standing::New => return self.add_graph(entity, values, keys, Some(step), false).into_keys(),
                // The holder has two entities with a key that the program chose, which the database refuses.
                Standing::Waiting(insert) if insert.holder == step.holder.number && !has_temporary_key => {
                    return self.add_graph(entity, values, keys, Some(step), false).into_keys();
                }
                Standing::Waiting(insert) => {
                    self.drop_held(insert.number);
                    return self.add_graph(entity, values, keys, Some(step), true).into_keys();
                }
                Standing::Known => version = self.update_to::<E>(values.clone(), Lineage::next(step.holder.number)),
                Standing::Deleted => {}
            }
        } else if !self.knows::<E>(&values) {
            return self.add_graph(entity, values, keys, Some(step), false).into_keys();
        }
        AddedKeys {
            keys,
            version,
            values: values.into(),
            related: Vec::new(),
        }
    }
}

/// An entity that an `add` queues, on its way through the navigations.
#[derive(Clone, Copy)]
struct Stop<'a> {
    table: &'static str,
    /// The number of the change that inserts it.
    number: u64,
    /// The way to it, `None` for the entity that `add` was given.
    step: Option<Step<'a>>,
}

/// The way from one entity, the holder, over a navigation to the next one.
#[derive(Clone, Copy)]
struct Step<'a> {
    holder: &'a Stop<'a>,
    link: Link,
    /// The holder, when the next entity refers to it.
    principal: Option<Principal<'a>>,
}

impl Stop<'_> {
    /// Whether the navigation with `link` to one `T` is the other side of the one that led here, so that
    /// it stands for the holder.
    fn leads_back<T: EntityValues>(&self, link: Link) -> bool {
        self.step.is_some_and(|step| {
            let is_same_key = (link.entity, link.related) == (step.link.related, step.link.entity) && link.on_dependent != step.link.on_dependent;
            link.single && is_same_key && T::TABLE == step.holder.table
        })
    }
}

/// An entity as those that refer to it need it.
#[derive(Clone, Copy)]
struct Principal<'a> {
    columns: &'static [&'static str],
    /// The positions of its key.
    key: &'static [usize],
    values: &'a Arc<[Value]>,
    /// The key that the database generates for it.
    generated: Option<&'a (usize, KeySource)>,
    /// The other keys that it gets.
    keys: &'a Keys,
}

impl Principal<'_> {
    /// Sets the foreign key in the columns at the positions `columns` of an entity with `values` to the
    /// key of this one.
    fn refer(&self, columns: &[usize], values: &mut [Value], keys: &mut Keys) {
        for (&column, &key) in columns.iter().zip(self.key) {
            let source = match self.generated.into_iter().chain(self.keys).find(|(position, _)| *position == key) {
                Some((_, source)) => source.clone(),
                None => KeySource::Known(self.values[key].clone()),
            };
            if let KeySource::Generated(slot, _) = &source {
                slot.share();
            }
            values[column] = self.values[key].clone();
            keys.retain(|(position, _)| *position != column);
            keys.push((column, source));
        }
    }

    /// The keys that a `T` with the same values gets, `None` for another type.
    fn keys_of_copy<T: EntityValues>(&self) -> Option<AddedKeys> {
        (T::COLUMNS == self.columns).then(|| AddedKeys {
            keys: self.generated.into_iter().chain(self.keys).cloned().collect(),
            version: None,
            values: Arc::clone(self.values),
            related: Vec::new(),
        })
    }
}

/// Queues the entities to which the one at `stop` refers, and gives it their keys.
struct Principals<'a> {
    tracker: &'a mut Tracker,
    stop: &'a Stop<'a>,
    values: &'a mut Vec<Value>,
    keys: &'a mut Keys,
    related: &'a mut Vec<(usize, AddedKeys)>,
}

impl RelatedVisitor for Principals<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, mut entities: impl Iterator<Item = &'e T>) {
        if !link.on_dependent {
            return;
        }
        let Some(entity) = entities.next() else {
            return;
        };
        if self.stop.leads_back::<T>(link) {
            // The entity refers to its holder. This is a copy of that, or another one, which does not count.
            let holder = self.stop.step.and_then(|step| step.principal);
            self.related.extend(holder.and_then(|holder| holder.keys_of_copy::<T>()).map(|keys| (position, keys)));
            return;
        }
        let step = Step {
            holder: self.stop,
            link,
            principal: None,
        };
        let related = self.tracker.add_related(entity, step);
        let principal = Principal {
            columns: T::COLUMNS,
            key: T::KEY,
            values: &related.values,
            generated: None,
            keys: &related.keys,
        };
        principal.refer(link.entity, self.values, self.keys);
        self.related.push((position, related));
    }
}

/// Queues the entities that refer to the one at `stop`, which is their `principal`.
struct Dependents<'a> {
    tracker: &'a mut Tracker,
    stop: &'a Stop<'a>,
    principal: Principal<'a>,
    related: &'a mut Vec<(usize, AddedKeys)>,
}

impl RelatedVisitor for Dependents<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, entities: impl Iterator<Item = &'e T>) {
        if link.on_dependent || self.stop.leads_back::<T>(link) {
            return;
        }
        for entity in entities {
            let step = Step {
                holder: self.stop,
                link,
                principal: Some(self.principal),
            };
            self.related.push((position, self.tracker.add_related(entity, step)));
        }
    }
}
