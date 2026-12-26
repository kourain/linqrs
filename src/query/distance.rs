//! How much an entity is unlike a snapshot of it. A context finds out with this which copy of a row it is given,
//! and which of the new entities each one is.

use super::copies::Overview;
use super::navigation::{Link, Memory, RelatedVisitor};
use super::snapshot::{ByKey, ByValues, Snapshot};
use super::tracker::RowId;
use super::value::{ValueKey, is_empty, is_same};
use super::{EntityValues, Value};

impl Snapshot {
    /// How much `entity` is unlike what the program had.
    pub(crate) fn distance<E: EntityValues>(&self, entity: &E) -> Distance {
        self.measure(&[], entity, None, false)
    }

    /// The same for one without a row in the list of its holder, to which it refers with the foreign key in
    /// `columns`: whether that or the navigation beside it has changed is told apart. It is no change that an entity
    /// is there to which it referred already, as nobody knows what `load` has put into it.
    pub(crate) fn distance_in<E: EntityValues>(&self, columns: &[usize], entity: &E) -> Distance {
        self.measure(columns, entity, None, true)
    }

    /// How much `entity` is unlike this one of several copies. The `overview` tells which entities have come into its
    /// lists from elsewhere, and which `load` has filled.
    pub(crate) fn distance_among<E: EntityValues>(&self, entity: &E, overview: Overview<'_>) -> Distance {
        self.measure(&[], entity, Some(overview), false)
    }

    fn measure<E: EntityValues>(&self, columns: &[usize], entity: &E, overview: Option<Overview<'_>>, is_new: bool) -> Distance {
        let values = entity.values();
        let mut measure = Measure {
            snapshot: self,
            values: &values,
            overview,
            is_new,
            holder_key: columns,
            distance: Distance {
                own: self.own_distance(columns, &values),
                has_moved: columns.iter().any(|&position| !self.had(position, &values[position])),
                ..Distance::default()
            },
        };
        entity.visit_related(&mut measure);
        measure.distance
    }

    /// The number of the columns, without those in `columns`, in which the program had other values.
    pub(crate) fn own_distance(&self, columns: &[usize], values: &[Value]) -> usize {
        let others = (0..values.len()).filter(|&position| !columns.contains(&position) && !self.had(position, &values[position]));
        // The program does not change the row version, so another one tells more than all the rest.
        others.map(|position| if self.entity.row_version == Some(position) { OTHER_VERSION } else { 1 }).sum()
    }
}

/// What another row version counts in a distance.
const OTHER_VERSION: usize = 1000;

/// How much an entity is unlike a snapshot, together with those that its navigations hold.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) struct Distance {
    /// The number of its own columns with other values.
    pub(crate) own: usize,
    /// The number of those of the others in its navigations. Of one with a key that was not there, all
    /// columns count: it could have as many other values if it was.
    pub(crate) changed: usize,
    /// The number of the entities with a key in its navigations that were never there.
    pub(crate) foreign: usize,
    /// The number of all columns of the new entities that were not there. The program adds these, so they
    /// tell less.
    pub(crate) new: usize,
    /// The number of the entities with a key that are no longer there, and have none in their place.
    pub(crate) left: usize,
    /// The number of those among them whose list is in the same memory, so that it tells by that which one it is.
    pub(crate) in_place: usize,
    /// Whether one of its lists, or of those of the others in its navigations, is in the same memory. Lists that
    /// grow have often as much as others that did.
    pub(crate) is_in_place: bool,
    /// Whether one of its own is in the memory in which a query returned it, without room for more. One that the
    /// program makes has as much as it needs too.
    pub(crate) is_full: bool,
    /// The number of those with room for more, so that they are surely these lists.
    pub(crate) loaded: usize,
    /// The number of those among them in whose place a new one came, when there can only be one.
    pub(crate) replaced: usize,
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

    /// Whether the row version of the entity itself is another one.
    pub(crate) fn has_other_version(&self) -> bool {
        self.own >= OTHER_VERSION
    }

    /// How little the entity tells that it was this one. A list in the same memory can have lost anything. A new
    /// one counts already, whether it takes the place of another one or not.
    pub(crate) fn doubt(&self) -> usize {
        self.changes() - self.in_place - self.replaced + self.new
    }
}

struct Measure<'a> {
    snapshot: &'a Snapshot,
    /// Those of the entity.
    values: &'a [Value],
    overview: Option<Overview<'a>>,
    /// Whether it has no row.
    is_new: bool,
    /// The columns of the foreign key to its holder.
    holder_key: &'a [usize],
    distance: Distance,
}

/// Whether `entity`, one of those in the navigations of another one, has the last version of its row. The program
/// can have got that in any copy, by an update of the entity alone or by another query.
fn has_last_version<T: EntityValues>(entity: &T, overview: Option<Overview<'_>>) -> bool {
    let values = entity.values();
    let known = RowId::of::<T>(&values).and_then(|row| overview?.rows.get(&row));
    known.zip(T::ROW_VERSION).is_some_and(|(known, version)| known.has_same(&[version], &values))
}

impl RelatedVisitor for Measure<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>) {
        if link.on_dependent && *link.entity == *self.holder_key {
            let mut measure = Measure {
                holder_key: &[],
                distance: Distance::default(),
                ..*self
            };
            measure.visit(position, link, memory, entities);
            self.distance.has_moved |= measure.distance != Distance::default();
            return;
        }
        let mut held = ByKey::new(self.snapshot.related.iter().filter(|related| related.navigation == position).collect());
        let related = held.related.clone();
        let mut is_left: Vec<bool> = related.iter().map(|related| !related.is_earlier).collect();
        // Those without a key.
        let mut new: Option<ByValues> = None;
        let (all, mut others) = (&mut self.distance, 0);
        let (mut has_new, mut count) = (false, 0);
        // One that refers to another entity, as its row does, comes from that, also when it was here before.
        let comes_from_elsewhere = |values: &[Value]| {
            let is_linked = || link.entity.iter().zip(link.related).all(|(&own, &other)| is_same(&self.values[own], &values[other]));
            let is_saved = |overview: Overview<'_>| RowId::of::<T>(values).and_then(|row| overview.rows.get(&row)).is_some_and(|known| known.has_same(link.related, values));
            !link.on_dependent && !is_linked() && self.overview.is_some_and(is_saved)
        };
        for entity in entities {
            count += 1;
            let values = entity.values();
            let has_key = !T::KEY.iter().any(|&position| is_empty(&values[position]));
            let position = if has_key {
                let found = held.find(&values);
                if let Some(position) = found.filter(|_| comes_from_elsewhere(&values)) {
                    // One that was still here must have gone too.
                    let gone = if related[position].is_earlier { 0 } else { related[position].snapshot.own_distance(&[], &values) };
                    all.foreign += 1;
                    others += size_of(entity).max(gone);
                    continue;
                }
                found
            } else {
                let new = new.get_or_insert_with(|| {
                    let new = related.iter().enumerate().filter(|(_, related)| !related.is_earlier && related.snapshot.has_no_key());
                    new.map(|(position, related)| (related.snapshot.own_values(), position)).collect()
                });
                new.take(&values.into_iter().map(ValueKey).collect::<Vec<_>>(), |position| is_left[position])
            };
            let Some(position) = position else {
                let values = entity.values();
                let referred = |(&column, &key): (&usize, &usize)| is_same(&self.snapshot.values[column], &values[key]);
                if self.is_new && link.on_dependent && link.entity.iter().zip(T::KEY).all(referred) {
                    continue;
                }
                all.foreign += usize::from(has_key);
                has_new |= !has_key;
                *if has_key { &mut others } else { &mut all.new } += size_of(entity);
                continue;
            };
            let snapshot = &related[position].snapshot;
            let mut distance = snapshot.measure(&[], entity, self.overview, self.is_new);
            if let Some(overview) = self.overview.filter(|_| distance.foreign > 0) {
                // `load` may have put them there, which was given this one on its own.
                let loaded = overview.with_loads(entity, snapshot).map(|loaded| loaded.measure(&[], entity, self.overview, false));
                distance = loaded.chain([distance]).min_by_key(Distance::changes).expect("there is the first one");
            }
            if distance.own >= OTHER_VERSION && has_last_version(entity, self.overview) {
                distance.own = T::COLUMNS.len();
            }
            all.new += distance.new;
            all.gone += distance.gone;
            all.replaced += distance.replaced;
            is_left[position] = false;
            if related[position].is_earlier {
                // It may have changed elsewhere.
                others += distance.changes().min(size_of(entity));
            } else {
                all.changed += distance.own + distance.changed;
                all.left += distance.left;
                all.in_place += distance.in_place;
                all.is_in_place |= distance.is_in_place;
            }
        }
        // It is one change to take out an entity, and none more to put another one in its place. When the
        // foreign key beside it has changed, that has counted.
        let is_counted = link.on_dependent && link.entity.iter().any(|&column| !self.snapshot.had(column, &self.values[column]));
        let left = related.iter().zip(is_left).filter(|(_, is_left)| *is_left && !is_counted);
        let (gone, left): (Vec<_>, Vec<_>) = left.partition(|(related, _)| related.snapshot.has_no_key());
        let left = left.len().saturating_sub(others);
        all.gone += gone.len();
        all.changed += others;
        all.left += left;
        let place = self.snapshot.place_in(position, memory);
        all.is_in_place |= place.is_some();
        if place.is_some_and(|place| place.is_loaded) {
            all.loaded += usize::from(memory.has_room(count));
            all.is_full |= !memory.has_room(count);
        }
        if place.is_some() {
            all.in_place += left;
        } else if link.single && has_new {
            all.replaced += left;
        }
    }
}

/// The number of the columns of `entity` and of those that its navigations hold.
fn size_of<E: EntityValues>(entity: &E) -> usize {
    struct Size(usize);

    impl RelatedVisitor for Size {
        fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, _: Memory, entities: impl Iterator<Item = &'e T>) {
            self.0 += entities.map(size_of).sum::<usize>();
        }
    }

    let mut size = Size(E::COLUMNS.len());
    entity.visit_related(&mut size);
    size.0
}
