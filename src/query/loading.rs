//! What a context does when `load` fills a navigation of an entity that the program has already: it finds out what
//! is still to be loaded, and records what has come.

use std::collections::HashSet;
use std::sync::Arc;

use super::copies::Before;
use super::entry::{Held, Lookup, Reader};
use super::navigation::{Link, Memory, RelatedVisitor, RowKey, is_unnumbered};
use super::snapshot::{ListPlace, Lists, Load, Related, Snapshot, address_of, next_copy, next_time};
use super::tracker::{RowId, Standing, Tracker};
use super::value::is_same;
use super::{EntityValues, Value};

/// What a context knows of an entity for which `load` looks something up.
#[derive(Debug)]
pub(crate) struct Known {
    /// `None` when it has no row yet.
    row: Option<RowId>,
    /// What the program had when the context last saw this copy.
    shown: Option<Snapshot>,
    /// The number of that copy, unless its lists tell that this is another one.
    before: Option<u64>,
    /// Whether all rows of the navigation are looked up.
    is_whole: bool,
}

impl Reader for Tracker {
    fn read<E: EntityValues>(&mut self, entity: &E) -> Vec<Value> {
        self.values_of(entity).values
    }
}

impl Tracker {
    /// What `load` has to look up for the navigation at `position` of `entity`. `is_whole` tells whether it loads
    /// all rows.
    pub(crate) fn look_up<E: EntityValues>(&mut self, entity: &E, position: usize, is_whole: bool) -> Lookup {
        let given = self.values_of(entity);
        let row = RowId::of::<E>(&given.values).filter(|_| !is_unnumbered::<E>(&given.values));
        let standing = row.as_ref().map(|row| self.standing(row));
        let mut known = Known {
            row: None,
            shown: None,
            before: None,
            is_whole,
        };
        if matches!(standing, Some(Standing::Unknown)) {
            // It is not tracked, and as in Entity Framework, neither is what it gets. One whose key the program chooses
            // may also be new. What a new one refers to must be known, or it would be added with it.
            let mut lookup = Lookup::of_unknown(entity, position, self);
            lookup.known = E::GENERATED.is_empty().then_some(known);
            return lookup;
        }
        let held = Held::of(entity, position, self);
        let there: HashSet<&RowKey> = held.keys.iter().collect();
        let before = row.as_ref().and_then(|row| self.closest(row, entity, address_of(entity)));
        if let Some((row, before)) = row.as_ref().zip(before.as_ref()) {
            let mut lists = NowLists {
                before: &before.snapshot,
                places: Vec::new(),
                without_memory: Lists::default(),
            };
            entity.visit_related(&mut lists);
            // The lists of another copy, or of a clone, are all elsewhere. It is still this one without those that the
            // program has made.
            let is_in_place = |place: &ListPlace| before.snapshot.place_in(place.navigation, place.memory).is_some();
            let had_list = |former: &ListPlace| former.is_loaded || lists.places.iter().any(|place| place.navigation == former.navigation);
            let is_other = before.snapshot.places.iter().any(had_list) && !lists.places.iter().any(is_in_place);
            known.before = (!is_other).then_some(before.snapshot.copy);
            let whole = self.whole_lists(row, Some(&before.snapshot));
            // A list without memory is as if nothing had been loaded into it. What is missing in one that the program
            // did not get as a whole may only have been in another copy.
            let is_doubtful = |related: &Related| {
                let is_partial = related.navigation == position && !held.link.single && !whole.contains(position);
                lists.without_memory.contains(related.navigation) || (is_partial && !there.contains(&related.snapshot.identity()))
            };
            let shown = Snapshot {
                whole,
                loaded: before.snapshot.loaded.without(lists.without_memory),
                places: lists.places,
                ..Snapshot::clone(&before.snapshot)
            };
            known.shown = Some(shown.without(is_doubtful));
        }
        let related = || known.shown.iter().flat_map(|shown| &shown.related).filter(|related| related.navigation == position);
        // The foreign key counts when only that has changed, now or when the context last saw the entity. The program
        // need not have received the one of an entity that it has put there.
        let is_changed = |before: &Before, there: &RowKey| {
            let (columns, values) = (held.link.entity, before.values());
            let referred = columns.iter().zip(there).all(|(&column, key)| is_same(&values[column], &key.0));
            let had = |column: usize| if before.is_rolled_back { before.snapshot.had(column, given.own(column)) } else { before.had(column, &given) };
            !referred || columns.iter().any(|&column| !had(column))
        };
        let was_there = |key: &RowKey| related().any(|related| !related.is_earlier && related.snapshot.key() == *key);
        let counts = |there: &RowKey| match &row {
            Some(_) => was_there(there) && before.as_ref().is_some_and(|before| is_changed(before, there)),
            None => self.graphs.loaded_into_new.get(&(position, address_of(entity))) == Some(there),
        };
        let key = held.key::<E>(&given.values, counts);
        // No row can refer to one that still waits to be added.
        let is_waiting = matches!(standing, Some(Standing::Waiting(_))) && !held.link.on_dependent;
        let is_loaded = !held.link.single && is_whole && known.shown.as_ref().is_some_and(|shown| shown.loaded.contains(position));
        let missing = related().filter(|related| !held.memory.is_none() && !related.is_earlier).map(|related| related.snapshot.identity());
        let taken = missing.filter(|key| !there.contains(key)).collect();
        known.row = row;
        Lookup {
            taken,
            known: Some(known),
            ..Lookup::new(held, key.filter(|_| !is_waiting && !is_loaded))
        }
    }

    /// Records what `load` has put into the navigation of `entity` for this `lookup`.
    pub(crate) fn load_more<E: EntityValues>(&mut self, entity: &E, mut lookup: Lookup) {
        let Some(Known { row, shown, before, is_whole }) = lookup.known.take() else {
            return;
        };
        let position = lookup.held.position;
        let mut loaded = Filled {
            had: shown.iter().flat_map(|shown| shown.related_at(position)).map(|related| related.identity()).collect(),
            lookup: &lookup,
            related: Vec::new(),
            place: None,
        };
        entity.visit_related(&mut loaded);
        let Filled { related: came, place, .. } = loaded;
        let changed_pending = came.iter().filter(|came| !came.snapshot.is_partial).fold(false, |changed, came| self.load_graph(&came.snapshot) | changed);
        if changed_pending {
            self.refresh_pending();
        }
        let Some(row) = row else {
            let key = came.first().filter(|_| place.is_none()).map(|came| came.snapshot.key());
            self.graphs.loaded_into_new.extend(key.map(|key| ((position, address_of(entity)), key)));
            return;
        };

        let shown = shown.unwrap_or_else(|| {
            let values = self.values_of_row(&row).unwrap_or_else(|| entity.values().into());
            Snapshot {
                is_partial: true,
                ..Snapshot::queued::<E>(values, Vec::new())
            }
        });
        let load = Arc::new(Load {
            time: next_time(),
            navigation: position,
            is_all: place.is_none() || lookup.held.keys.is_empty(),
            related: came,
            list: place.map(|place| (place, is_whole)),
        });
        let snapshot = Snapshot {
            copy: next_copy(),
            is_alone: true,
            loaded_at: address_of(entity),
            ..shown.with_load(&load)
        };
        self.graphs.load_more(row, snapshot, before);
    }
}

/// Where the lists of an entity are in memory now.
struct NowLists<'n> {
    before: &'n Snapshot,
    places: Vec<ListPlace>,
    without_memory: Lists,
}

impl RelatedVisitor for NowLists<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, _: impl Iterator<Item = &'e T>) {
        if link.single {
            return;
        }
        if memory.is_none() {
            self.without_memory.insert(position);
        } else {
            self.places.push(ListPlace {
                navigation: position,
                memory,
                is_loaded: self.before.place_in(position, memory).is_some_and(|place| place.is_loaded),
            });
        }
    }
}

/// Takes the snapshots of what `load` has put into a navigation.
struct Filled<'l> {
    lookup: &'l Lookup,
    /// Which of its entities the context knew there.
    had: HashSet<RowKey>,
    related: Vec<Related>,
    /// The memory of a list.
    place: Option<ListPlace>,
}

impl RelatedVisitor for Filled<'_> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>) {
        let Lookup { held, found, .. } = self.lookup;
        if position != held.position {
            return;
        }
        // The entities that were in a list come first.
        let mut there = held.keys.iter().filter(|_| !link.single);
        for entity in entities {
            let snapshot = match there.next() {
                None => Snapshot::of_related(entity),
                // The program has put it there, and there is a row that says so. What it was before, its row tells.
                Some(key) if found.contains(key) && !self.had.contains(key) => Snapshot {
                    // Of a row between two entities, its key is everything, and only now the context learns of it.
                    is_partial: !T::KEY.is_empty() && T::LINKS_TO.is_none(),
                    ..Snapshot::queued::<T>(entity.values().into(), Vec::new())
                },
                Some(_) => continue,
            };
            self.related.push(Related::new(position, link, Arc::new(snapshot)));
        }
        if !link.single {
            self.place = Some(ListPlace {
                navigation: position,
                memory,
                is_loaded: true,
            });
        }
    }
}
