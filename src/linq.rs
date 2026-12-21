use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::iter;

use crate::grouping::{self, Grouping};
use crate::{Average, LinqError, OrderedEnumerable};

/// LINQ query operators for every [`Iterator`].
///
/// Method names follow .NET LINQ in snake case. `where_` carries a trailing underscore
/// because `where` is a Rust keyword. Operators that `Iterator` already provides under the
/// same name, such as `skip`, `take`, `count` or `last`, are not redefined.
pub trait Linq: Iterator + Sized {
    // Filtering and projection

    /// Keeps the elements that satisfy `predicate`.
    fn where_<P>(self, predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item) -> bool,
    {
        self.filter(predicate)
    }

    /// Keeps the elements that satisfy `predicate`, which also receives the element's index.
    fn where_indexed<P>(self, mut predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item, usize) -> bool,
    {
        self.enumerate().filter(move |(index, item)| predicate(item, *index)).map(|(_, item)| item)
    }

    /// Projects each element with `selector`.
    fn select<R, F>(self, selector: F) -> impl Iterator<Item = R>
    where
        F: FnMut(Self::Item) -> R,
    {
        self.map(selector)
    }

    /// Projects each element with `selector`, which also receives the element's index.
    fn select_indexed<R, F>(self, mut selector: F) -> impl Iterator<Item = R>
    where
        F: FnMut(Self::Item, usize) -> R,
    {
        self.enumerate().map(move |(index, item)| selector(item, index))
    }

    /// Projects each element to a sequence and flattens the results.
    fn select_many<U, F>(self, selector: F) -> impl Iterator<Item = U::Item>
    where
        U: IntoIterator,
        F: FnMut(Self::Item) -> U,
    {
        self.flat_map(selector)
    }

    // Partitioning

    /// Splits the sequence into chunks of `size` elements. The last chunk may be shorter.
    ///
    /// # Panics
    ///
    /// Panics if `size` is zero.
    fn chunk(self, size: usize) -> impl Iterator<Item = Vec<Self::Item>> {
        assert!(size > 0, "chunk size must be greater than zero");
        let mut source = self.fuse();
        iter::from_fn(move || {
            let chunk: Vec<Self::Item> = source.by_ref().take(size).collect();
            (!chunk.is_empty()).then_some(chunk)
        })
    }

    /// Returns the last `count` elements.
    fn take_last(self, count: usize) -> impl Iterator<Item = Self::Item> {
        deferred(move || {
            let mut window = VecDeque::with_capacity(count);
            if count > 0 {
                for item in self {
                    if window.len() == count {
                        window.pop_front();
                    }
                    window.push_back(item);
                }
            }
            window
        })
    }

    /// Omits the last `count` elements.
    fn skip_last(self, count: usize) -> impl Iterator<Item = Self::Item> {
        let mut source = self;
        let mut window = VecDeque::with_capacity(count);
        iter::from_fn(move || {
            loop {
                window.push_back(source.next()?);
                if window.len() > count {
                    return window.pop_front();
                }
            }
        })
    }

    // Ordering

    /// Sorts the elements by `key_selector`, ascending. The sort is stable.
    fn order_by<K, F>(self, key_selector: F) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&Self::Item) -> K,
    {
        OrderedEnumerable::new(self, move |a, b| key_selector(a).cmp(&key_selector(b)))
    }

    /// Sorts the elements by `key_selector`, descending. The sort is stable.
    fn order_by_descending<K, F>(self, key_selector: F) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&Self::Item) -> K,
    {
        OrderedEnumerable::new(self, move |a, b| key_selector(b).cmp(&key_selector(a)))
    }

    /// Sorts the elements with `comparer`. The sort is stable.
    fn order_with<C>(self, comparer: C) -> OrderedEnumerable<Self, C>
    where
        C: Fn(&Self::Item, &Self::Item) -> Ordering,
    {
        OrderedEnumerable::new(self, comparer)
    }

    /// Sorts the elements ascending.
    fn order(self) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        Self::Item: Ord,
    {
        OrderedEnumerable::new(self, |a: &Self::Item, b: &Self::Item| a.cmp(b))
    }

    /// Sorts the elements descending.
    fn order_descending(self) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        Self::Item: Ord,
    {
        OrderedEnumerable::new(self, |a: &Self::Item, b: &Self::Item| b.cmp(a))
    }

    /// Returns the elements in reverse order. Unlike [`Iterator::rev`], it works on any iterator.
    fn reverse(self) -> impl Iterator<Item = Self::Item> {
        deferred(move || {
            let mut items: Vec<Self::Item> = self.collect();
            items.reverse();
            items
        })
    }

    // Grouping and joining

    /// Groups the elements by `key_selector`. Groups come in the order their keys first
    /// appear, and each group keeps its elements in source order.
    fn group_by<K, F>(self, key_selector: F) -> impl Iterator<Item = Grouping<K, Self::Item>>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        deferred(move || grouping::group(self, key_selector))
    }

    /// Pairs each element with every element of `inner` that has an equal key, like an
    /// inner join. Results come in outer order, then inner order.
    fn join<U, K, R, OK, IK, RS>(self, inner: U, mut outer_key: OK, inner_key: IK, mut result_selector: RS) -> impl Iterator<Item = R>
    where
        U: IntoIterator,
        K: Eq + Hash,
        OK: FnMut(&Self::Item) -> K,
        IK: FnMut(&U::Item) -> K,
        RS: FnMut(&Self::Item, &U::Item) -> R,
    {
        let mut outer = self;
        let mut pending = Some((inner, inner_key));
        let mut lookup: HashMap<K, Vec<U::Item>> = HashMap::new();
        let mut current: Option<(Self::Item, K, usize)> = None;
        iter::from_fn(move || {
            if let Some((inner, inner_key)) = pending.take() {
                lookup = grouping::lookup(inner, inner_key);
            }
            loop {
                if let Some((item, key, position)) = &mut current
                    && let Some(matched) = lookup.get(key).and_then(|matches| matches.get(*position))
                {
                    *position += 1;
                    return Some(result_selector(item, matched));
                }
                let item = outer.next()?;
                let key = outer_key(&item);
                current = Some((item, key, 0));
            }
        })
    }

    /// Pairs each element with the elements of `inner` that have an equal key, like a left
    /// outer join. Elements with no match receive an empty slice.
    fn group_join<U, K, R, OK, IK, RS>(self, inner: U, mut outer_key: OK, inner_key: IK, mut result_selector: RS) -> impl Iterator<Item = R>
    where
        U: IntoIterator,
        K: Eq + Hash,
        OK: FnMut(&Self::Item) -> K,
        IK: FnMut(&U::Item) -> K,
        RS: FnMut(Self::Item, &[U::Item]) -> R,
    {
        let mut outer = self;
        let mut pending = Some((inner, inner_key));
        let mut lookup: HashMap<K, Vec<U::Item>> = HashMap::new();
        iter::from_fn(move || {
            if let Some((inner, inner_key)) = pending.take() {
                lookup = grouping::lookup(inner, inner_key);
            }
            let item = outer.next()?;
            let matches = lookup.get(&outer_key(&item)).map(Vec::as_slice).unwrap_or(&[]);
            Some(result_selector(item, matches))
        })
    }

    // Set operations

    /// Removes duplicate elements, keeping the first occurrence.
    fn distinct(self) -> impl Iterator<Item = Self::Item>
    where
        Self::Item: Eq + Hash + Clone,
    {
        let mut seen = HashSet::new();
        self.filter(move |item| seen.insert(item.clone()))
    }

    /// Removes elements whose key was already seen, keeping the first occurrence.
    fn distinct_by<K, F>(self, mut key_selector: F) -> impl Iterator<Item = Self::Item>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        let mut seen = HashSet::new();
        self.filter(move |item| seen.insert(key_selector(item)))
    }

    /// Returns the distinct elements of both sequences, in order.
    fn union<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
        Self::Item: Eq + Hash + Clone,
    {
        self.chain(other).distinct()
    }

    /// Returns the distinct elements that also appear in `other`.
    fn intersect<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
        Self::Item: Eq + Hash,
    {
        let mut pending = Some(other);
        let mut remaining = HashSet::new();
        self.filter(move |item| {
            if let Some(other) = pending.take() {
                remaining.extend(other);
            }
            remaining.remove(item)
        })
    }

    /// Returns the distinct elements that do not appear in `other`.
    fn except<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
        Self::Item: Eq + Hash + Clone,
    {
        let mut pending = Some(other);
        let mut seen = HashSet::new();
        self.filter(move |item| {
            if let Some(other) = pending.take() {
                seen.extend(other);
            }
            seen.insert(item.clone())
        })
    }

    // Concatenation

    /// Appends the elements of `other`.
    fn concat<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
    {
        self.chain(other)
    }

    /// Adds `item` after the last element.
    fn append(self, item: Self::Item) -> impl Iterator<Item = Self::Item> {
        self.chain(iter::once(item))
    }

    /// Adds `item` before the first element.
    fn prepend(self, item: Self::Item) -> impl Iterator<Item = Self::Item> {
        iter::once(item).chain(self)
    }

    /// Returns the elements, or a single default value if there are none.
    fn default_if_empty(self) -> impl Iterator<Item = Self::Item>
    where
        Self::Item: Default,
    {
        self.default_if_empty_with(Default::default())
    }

    /// Returns the elements, or `value` alone if there are none.
    fn default_if_empty_with(self, value: Self::Item) -> impl Iterator<Item = Self::Item> {
        let mut source = self.fuse();
        let mut fallback = Some(value);
        iter::from_fn(move || match source.next() {
            Some(item) => {
                fallback = None;
                Some(item)
            }
            None => fallback.take(),
        })
    }

    // Element operators

    /// Returns the first element, or `None` if there are none.
    fn first(mut self) -> Option<Self::Item> {
        self.next()
    }

    /// Returns the first element, or the default value if there are none.
    fn first_or_default(mut self) -> Self::Item
    where
        Self::Item: Default,
    {
        self.next().unwrap_or_default()
    }

    /// Returns the last element, or the default value if there are none.
    fn last_or_default(self) -> Self::Item
    where
        Self::Item: Default,
    {
        self.last().unwrap_or_default()
    }

    /// Returns the only element. Fails if there are no elements or more than one.
    fn single(mut self) -> Result<Self::Item, LinqError> {
        let item = self.next().ok_or(LinqError::NoElements)?;
        match self.next() {
            Some(_) => Err(LinqError::MoreThanOneElement),
            None => Ok(item),
        }
    }

    /// Returns the only element, or the default value if there are none. Fails if there is
    /// more than one.
    fn single_or_default(self) -> Result<Self::Item, LinqError>
    where
        Self::Item: Default,
    {
        match self.single() {
            Err(LinqError::NoElements) => Ok(Default::default()),
            other => other,
        }
    }

    /// Returns the element at `index`, or `None` if the sequence is shorter.
    fn element_at(mut self, index: usize) -> Option<Self::Item> {
        self.nth(index)
    }

    /// Returns the element at `index`, or the default value if the sequence is shorter.
    fn element_at_or_default(mut self, index: usize) -> Self::Item
    where
        Self::Item: Default,
    {
        self.nth(index).unwrap_or_default()
    }

    // Quantifiers and aggregation

    /// Returns whether any element equals `value`.
    fn contains<Q>(mut self, value: &Q) -> bool
    where
        Q: PartialEq + ?Sized,
        Self::Item: Borrow<Q>,
    {
        self.any(|item| item.borrow() == value)
    }

    /// Returns whether both sequences have equal elements in the same order.
    fn sequence_equal<U>(self, other: U) -> bool
    where
        U: IntoIterator,
        Self::Item: PartialEq<U::Item>,
    {
        self.eq(other)
    }

    /// Folds the elements into `seed` with `func`.
    fn aggregate<A, F>(self, seed: A, func: F) -> A
    where
        F: FnMut(A, Self::Item) -> A,
    {
        self.fold(seed, func)
    }

    /// Returns the arithmetic mean, or `None` if there are no elements.
    fn average(self) -> Option<f64>
    where
        Self::Item: Average,
    {
        let (sum, count) = self.fold((0.0, 0usize), |(sum, count), item| (sum + item.to_f64(), count + 1));
        (count > 0).then(|| sum / count as f64)
    }

    // Conversion

    /// Collects the elements into a `Vec`.
    fn to_vec(self) -> Vec<Self::Item> {
        self.collect()
    }

    /// Alias of [`to_vec`](Self::to_vec), named after .NET `ToList`.
    fn to_list(self) -> Vec<Self::Item> {
        self.to_vec()
    }

    /// Collects the elements into a boxed slice.
    fn to_array(self) -> Box<[Self::Item]> {
        self.collect()
    }

    /// Collects the distinct elements into a `HashSet`.
    fn to_hash_set(self) -> HashSet<Self::Item>
    where
        Self::Item: Eq + Hash,
    {
        self.collect()
    }

    /// Collects the elements into a `HashMap`. Fails if two elements have the same key.
    fn to_dictionary<K, V, KF, VF>(self, mut key_selector: KF, mut value_selector: VF) -> Result<HashMap<K, V>, LinqError>
    where
        K: Eq + Hash,
        KF: FnMut(&Self::Item) -> K,
        VF: FnMut(Self::Item) -> V,
    {
        let mut map = HashMap::with_capacity(self.size_hint().0);
        for item in self {
            match map.entry(key_selector(&item)) {
                std::collections::hash_map::Entry::Occupied(_) => return Err(LinqError::DuplicateKey),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(value_selector(item));
                }
            }
        }
        Ok(map)
    }

    /// Collects the elements into a `HashMap` of key to all elements with that key, in
    /// source order.
    fn to_lookup<K, F>(self, key_selector: F) -> HashMap<K, Vec<Self::Item>>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        grouping::lookup(self, key_selector)
    }
}

impl<I: Iterator> Linq for I {}

fn deferred<C, F>(produce: F) -> impl Iterator<Item = C::Item>
where
    C: IntoIterator,
    F: FnOnce() -> C,
{
    let mut produce = Some(produce);
    let mut items: Option<C::IntoIter> = None;
    iter::from_fn(move || items.get_or_insert_with(|| produce.take().expect("produced once")().into_iter()).next())
}
