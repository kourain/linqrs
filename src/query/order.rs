//! The order in which a save writes its changes: the one of the calls, except that a row is
//! written after the rows it refers to and deleted before them, and that a row takes a value of a
//! unique index after another one gave it up. Entity Framework sorts the commands of a save by the
//! same rules.
//!
//! Every rule holds already in an order that the database accepts, so such an order stays as it
//! is. Only a unique index with a filter may move a change in it, since the context does not know
//! which rows the filter leaves out.

// Only the database drivers use it.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "_async")), allow(dead_code))]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::tracker::RowId;
use super::{Change, DeleteBehavior, EntityValues, Value};

/// What ties a change to others of the same save.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Ties {
    /// The rows to which it makes its row refer.
    refers_to: Vec<RowId>,
    /// The rows to which its row referred until then, and without which it cannot be there.
    referred_to: Vec<RowId>,
    /// What its row had in unique indexes until then.
    gives_up: Vec<UniqueValue>,
    /// What its row has in them from then on, each with whether it is new. It may be old in an
    /// index with a filter, when the row is not tracked: another row can have the same value.
    takes: Vec<(UniqueValue, bool)>,
}

/// The values of a row in the columns of a unique index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct UniqueValue {
    row: RowId,
    /// The position of the index among those of the entity.
    index: usize,
    /// Whether the index has a filter, which may leave the row out.
    is_filtered: bool,
}

impl Ties {
    /// The ties of a change from the values `before` to those `after`, which writes the columns at
    /// the positions that `is_written` accepts. `None` when there are none.
    ///
    /// An update of a row that is not tracked has the same values twice, and writes them. So what a
    /// change writes as it was before says nothing about the row until then.
    pub(crate) fn of<E: EntityValues>(before: Option<&[Value]>, after: Option<&[Value]>, is_written: impl Fn(usize) -> bool) -> Option<Arc<Self>> {
        let writes = |columns: &[usize]| columns.iter().any(|&column| is_written(column));
        // A queue may be long, so each list has no more room than it can use.
        let room = |values: Option<&[Value]>, most: usize| if values.is_some() { most } else { 0 };
        let unique = E::INDEXES.iter().filter(|index| index.unique).count();
        let mut ties = Ties {
            refers_to: Vec::with_capacity(room(after, E::FOREIGN_KEYS.len())),
            referred_to: Vec::with_capacity(room(before, E::FOREIGN_KEYS.len())),
            gives_up: Vec::with_capacity(room(before, unique)),
            takes: Vec::with_capacity(room(after, unique)),
        };
        for key in E::FOREIGN_KEYS {
            let principal = &key.principal;
            let row = |values: &[Value]| RowId::known_by(principal.table, principal.columns, principal.key, key.columns.iter().map(|&column| &values[column]));
            let (before, after) = (before.and_then(row), after.filter(|_| writes(key.columns)).and_then(row));
            // Also when the change does not write it: the row may go with the one that it refers
            // to, and an update or delete must find it. With `SetNull` it stays.
            if before != after && key.on_delete != Some(DeleteBehavior::SetNull) {
                ties.referred_to.extend(before);
            }
            ties.refers_to.extend(after);
        }
        for (position, index) in E::INDEXES.iter().enumerate().filter(|(_, index)| index.unique && writes(index.columns)) {
            let value = |values: &[Value]| {
                Some(UniqueValue {
                    row: RowId::known_by(E::TABLE, E::COLUMNS, index.columns, index.columns.iter().map(|&column| &values[column]))?,
                    index: position,
                    is_filtered: index.filter.is_some(),
                })
            };
            let (before, after) = (before.and_then(value), after.and_then(value));
            let is_other = before != after;
            ties.gives_up.extend(before.filter(|_| is_other));
            ties.takes.extend(after.map(|value| (value, is_other || index.filter.is_none())));
        }
        (ties != Ties::default()).then(|| Arc::new(ties))
    }

    /// The rows to which the change makes its row refer.
    pub(crate) fn refers_to(&self) -> &[RowId] {
        &self.refers_to
    }

    /// Puts the real `key` of a row in place of its `temporary` one.
    pub(crate) fn replace_key(&mut self, temporary: i64, key: i64) {
        let values = self.gives_up.iter_mut().chain(self.takes.iter_mut().map(|(value, _)| value));
        let rows = self.refers_to.iter_mut().chain(&mut self.referred_to).chain(values.map(|value| &mut value.row));
        rows.for_each(|row| row.replace_key(temporary, key));
    }
}

/// The changes of the queue in the order in which a save writes them, without their ties.
pub(crate) fn in_write_order(changes: &[Change]) -> Vec<Change> {
    if changes.iter().all(|change| change.ties().is_none()) {
        return changes.to_vec();
    }
    let mut unwritten = Unwritten::of(changes);
    std::iter::from_fn(|| unwritten.write_next()).map(Change::untied).collect()
}

/// How many others a change waits for.
#[derive(Clone, Copy, Default)]
struct Waits {
    /// Those without which the database refuses it.
    certain: usize,
    /// Those that perhaps need not be written before.
    uncertain: usize,
}

impl Waits {
    fn count(&mut self, is_certain: bool) -> &mut usize {
        if is_certain { &mut self.certain } else { &mut self.uncertain }
    }

    /// The changes of the lowest rank are next. When all that are left wait for each other, as
    /// those do that swap two unique values, one of them has to be the first, and the database
    /// decides whether it can.
    fn rank(self) -> u8 {
        match self {
            Waits { certain: 0, uncertain: 0 } => 0,
            Waits { certain: 0, .. } => 1,
            _ => 2,
        }
    }
}

/// The places of the changes in the queue that insert and delete a row to which others refer.
#[derive(Default)]
struct Life {
    /// Each with whether it inserts the row.
    changes: Vec<(usize, bool)>,
}

impl Life {
    /// What the change at `position` needs that makes another row refer to this one: the change
    /// that inserts it before, and the one that deletes it after.
    fn around(&self, position: usize) -> (Option<usize>, Option<usize>) {
        let next = self.changes.partition_point(|(change, _)| *change < position);
        let inserts = |index: usize| self.changes.get(index).is_some_and(|(_, inserts)| *inserts);
        let insert = match next.checked_sub(1) {
            // The row is there since an earlier change.
            Some(earlier) if inserts(earlier) => Some(earlier),
            // It is not there yet.
            _ if inserts(next) => Some(next),
            // It was there before the save.
            None => None,
            // It is gone, and the database refuses to refer to it.
            Some(_) => return (None, None),
        };
        let delete = insert.map_or(0, |insert| insert + 1);
        (insert.map(|insert| self.changes[insert].0), self.changes.get(delete).filter(|(_, inserts)| !inserts).map(|(change, _)| *change))
    }

    /// The change that deletes the row to which another one refers `since` a change, or since
    /// before the save.
    fn deleted(&self, since: Option<usize>) -> Option<usize> {
        let is_later = |change: usize| since.is_none_or(|since| change > since);
        self.changes.iter().find(|(change, inserts)| !inserts && is_later(*change)).map(|(change, _)| *change)
    }
}

/// The places of the changes in the queue that give up a value of a unique index and take it.
#[derive(Default)]
struct Owners<'a> {
    /// Those by which a row gives it up that had it before the save.
    given_up: Vec<usize>,
    /// Those by which a row takes it, with whether it is new, and gives it up again.
    passed_on: Vec<(usize, bool, usize)>,
    /// The one by which a row takes it that keeps it, with whether it is new. A row whose key is
    /// not known yet has the place of its insert.
    taken: HashMap<Result<&'a RowId, usize>, (usize, bool)>,
}

/// The changes that are not written yet.
struct Unwritten<'a> {
    changes: &'a [Change],
    /// The changes by their rank and their place in the queue.
    ranked: BTreeSet<(u8, usize)>,
    /// For each change, how many it waits for, and those that wait for it with whether that is
    /// certain. After the changes come the places between some of them.
    waits: Vec<Waits>,
    followers: Vec<Vec<(usize, bool)>>,
}

impl<'a> Unwritten<'a> {
    fn of(changes: &'a [Change]) -> Self {
        let mut unwritten = Unwritten {
            changes,
            ranked: BTreeSet::new(),
            waits: vec![Waits::default(); changes.len()],
            followers: vec![Vec::new(); changes.len()],
        };
        unwritten.order_rows();
        unwritten.order_unique_values();
        let ranks = unwritten.waits[..changes.len()].iter().map(|waits| waits.rank());
        unwritten.ranked = ranks.zip(0..).collect();
        unwritten
    }

    /// Orders the changes of each row, and those of rows that refer to each other.
    fn order_rows(&mut self) {
        let changes = self.changes;
        let mut lives: HashMap<&RowId, Life> = HashMap::new();
        for ties in changes.iter().filter_map(Change::ties) {
            for row in ties.refers_to.iter().chain(&ties.referred_to) {
                lives.entry(row).or_default();
            }
        }
        let mut last = HashMap::with_capacity(changes.len());
        for (position, change) in changes.iter().enumerate() {
            let Some(row) = change.known_row() else {
                continue;
            };
            // The changes of one row always stay in their order.
            if let Some(earlier) = last.insert(row, position) {
                self.follow(earlier, position, true);
            }
            if let Some(life) = lives.get_mut(row).filter(|_| change.is_insert() || change.is_delete()) {
                life.changes.push((position, change.is_insert()));
            }
        }
        self.order_unique_keys(&lives);
        if lives.values().all(|life| life.changes.is_empty()) {
            return;
        }
        // Since which change of the queue a row needs another one that the queue deletes.
        let mut since = HashMap::new();
        for (position, change) in changes.iter().enumerate() {
            let Some(ties) = change.ties() else {
                continue;
            };
            let own = change.known_row();
            for row in ties.referred_to.iter().filter(|row| Some(*row) != own) {
                if let Some(delete) = lives[row].deleted(since.get(&(own, row)).copied()) {
                    self.follow(position, delete, true);
                }
            }
            for row in ties.refers_to.iter().filter(|row| Some(*row) != own) {
                let (insert, delete) = lives[row].around(position);
                if let Some(insert) = insert {
                    self.follow(insert, position, true);
                }
                if let Some(delete) = delete {
                    self.follow(position, delete, true);
                }
                if lives[row].deleted(None).is_some() {
                    since.insert((own, row), position);
                }
            }
        }
    }

    /// Orders the changes of rows that refer to others by values in a unique index, those among `lives` whose changes do not
    /// tell. Another row may take such a value in the same save after one has given it up, and updates do both.
    fn order_unique_keys(&mut self, lives: &HashMap<&RowId, Life>) {
        let changes = self.changes;
        // By which changes each of them goes and comes.
        let mut keys: HashMap<&RowId, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (position, ties) in changes.iter().enumerate().filter_map(|(position, change)| Some((position, change.ties()?))) {
            let is_key = |row: &RowId| lives.get(row).is_some_and(|life| life.changes.is_empty());
            for value in ties.gives_up.iter().filter(|value| is_key(&value.row)) {
                keys.entry(&value.row).or_default().0.push(position);
            }
            for (value, _) in ties.takes.iter().filter(|(value, is_new)| *is_new && is_key(&value.row)) {
                keys.entry(&value.row).or_default().1.push(position);
            }
        }
        if keys.is_empty() {
            return;
        }
        for (position, change) in changes.iter().enumerate() {
            let Some(ties) = change.ties() else {
                continue;
            };
            // What refers to a value until now does so no more before that goes.
            for (gone, _) in ties.referred_to.iter().filter_map(|row| keys.get(row)) {
                gone.iter().for_each(|&gone| self.follow(position, gone, true));
            }
            for (gone, come) in ties.refers_to.iter().filter_map(|row| keys.get(row)) {
                match come.last() {
                    Some(&come) => self.follow(come, position, true),
                    // It goes for good, and the database decides what becomes of the row.
                    None => gone.iter().for_each(|&gone| self.follow(position, gone, true)),
                }
            }
        }
    }

    /// Orders the changes that give up the values of unique indexes and those that take them. A
    /// value goes from the row that had it before the save, over those that have it for some
    /// changes only, to the one that keeps it.
    fn order_unique_values(&mut self) {
        let changes = self.changes;
        let ties = || changes.iter().filter_map(Change::ties);
        if ties().all(|ties| ties.gives_up.is_empty()) {
            return;
        }
        let taken: HashSet<&UniqueValue> = ties().flat_map(|ties| &ties.takes).map(|(value, _)| value).collect();
        let given_up = ties().flat_map(|ties| &ties.gives_up).filter(|value| taken.contains(value));
        let mut values: HashMap<&UniqueValue, Owners<'_>> = given_up.map(|value| (value, Owners::default())).collect();
        for (position, change) in changes.iter().enumerate() {
            let Some(ties) = change.ties() else {
                continue;
            };
            let own = change.known_row().ok_or(position);
            for value in &ties.gives_up {
                if let Some(owners) = values.get_mut(value) {
                    match owners.taken.remove(&own) {
                        Some((taken, is_new)) => owners.passed_on.push((taken, is_new, position)),
                        None => owners.given_up.push(position),
                    }
                }
            }
            for (value, is_new) in &ties.takes {
                if let Some(owners) = values.get_mut(value) {
                    owners.taken.entry(own).or_insert((position, *is_new));
                }
            }
        }
        for (value, mut owners) in values {
            let is_certain = !value.is_filtered;
            let mut given_up = owners.given_up;
            owners.passed_on.sort_unstable();
            for (taken, is_new, passed_on) in owners.passed_on {
                if is_new {
                    self.follow_all(&given_up, &[taken], is_certain);
                    given_up.clear();
                }
                given_up.push(passed_on);
            }
            let taken: Vec<usize> = owners.taken.into_values().filter(|(_, is_new)| *is_new).map(|(taken, _)| taken).collect();
            self.follow_all(&given_up, &taken, is_certain);
        }
    }

    /// `later` waits for `earlier`.
    fn follow(&mut self, earlier: usize, later: usize, is_certain: bool) {
        // A row may refer to itself.
        if earlier == later {
            return;
        }
        self.followers[earlier].push((later, is_certain));
        *self.waits[later].count(is_certain) += 1;
    }

    /// Each of `later` waits for each of `earlier`. When a filter lets many rows have one value,
    /// there would be too many pairs, so they all meet at a place of their own.
    fn follow_all(&mut self, earlier: &[usize], later: &[usize], is_certain: bool) {
        if earlier.is_empty() || later.is_empty() {
            return;
        }
        let between = self.waits.len();
        self.waits.push(Waits::default());
        self.followers.push(Vec::new());
        for &earlier in earlier {
            self.follow(earlier, between, is_certain);
        }
        for &later in later {
            self.follow(between, later, is_certain);
        }
    }

    /// Takes the next change to write.
    fn write_next(&mut self) -> Option<&'a Change> {
        let (_, position) = self.ranked.pop_first()?;
        self.release_followers(position);
        Some(&self.changes[position])
    }

    /// Nothing waits any longer for what is at `position`.
    fn release_followers(&mut self, position: usize) {
        for (follower, is_certain) in std::mem::take(&mut self.followers[position]) {
            let waits = &mut self.waits[follower];
            let before = waits.rank();
            *waits.count(is_certain) -= 1;
            let after = waits.rank();
            if follower >= self.changes.len() {
                if after == 0 {
                    self.release_followers(follower);
                }
            } else if before != after && self.ranked.remove(&(before, follower)) {
                self.ranked.insert((after, follower));
            }
        }
    }
}
