use std::borrow::Borrow;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash, RandomState};
use std::iter;
use std::ops::{Bound, RangeBounds};

use crate::grouping::{self, Grouping};
use crate::{Average, LinqError, LinqResult, OrderedEnumerable};

/// LINQ query operators for every [`Iterator`].
///
/// Method names follow .NET LINQ in snake case. `where_` carries a trailing underscore
/// because `where` is a Rust keyword. Operators that `Iterator` already provides under the
/// same name, such as `skip`, `take`, `count` or `last`, are not redefined. `last_`,
/// `min_`, `max_`, `min_by_`, `max_by_` and `reduce_` carry the underscore because those of
/// `Iterator` without it return an `Option`.
///
/// Operators that throw in .NET return a [`LinqResult`].
pub trait Linq: Iterator + Sized {
    // Filtering and projection

    /// Keeps the elements that satisfy `predicate`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let even = [1, 2, 3, 4].into_iter().where_(|x| x % 2 == 0).to_vec();
    /// assert_eq!(even, [2, 4]);
    /// ```
    fn where_<P>(self, predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item) -> bool,
    {
        self.filter(predicate)
    }

    /// Keeps the elements that satisfy `predicate`, which also receives the element's index.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let every_other = ["a", "b", "c", "d"].into_iter().where_indexed(|_, index| index % 2 == 0).to_vec();
    /// assert_eq!(every_other, ["a", "c"]);
    /// ```
    fn where_indexed<P>(self, mut predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item, usize) -> bool,
    {
        self.enumerate().filter(move |(index, item)| predicate(item, *index)).map(|(_, item)| item)
    }

    /// Projects each element with `selector`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let tens = [1, 2, 3].into_iter().select(|x| x * 10).to_vec();
    /// assert_eq!(tens, [10, 20, 30]);
    /// ```
    fn select<R, F>(self, selector: F) -> impl Iterator<Item = R>
    where
        F: FnMut(Self::Item) -> R,
    {
        self.map(selector)
    }

    /// Projects each element with `selector`, which also receives the element's index.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let labels = ["a", "b"].into_iter().select_indexed(|item, index| format!("{index}:{item}")).to_vec();
    /// assert_eq!(labels, ["0:a", "1:b"]);
    /// ```
    fn select_indexed<R, F>(self, mut selector: F) -> impl Iterator<Item = R>
    where
        F: FnMut(Self::Item, usize) -> R,
    {
        self.enumerate().map(move |(index, item)| selector(item, index))
    }

    /// Projects each element to a sequence and flattens the results.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let flat = [vec![1, 2], vec![], vec![3]].into_iter().select_many(|items| items).to_vec();
    /// assert_eq!(flat, [1, 2, 3]);
    /// ```
    fn select_many<U, F>(self, selector: F) -> impl Iterator<Item = U::Item>
    where
        U: IntoIterator,
        F: FnMut(Self::Item) -> U,
    {
        self.flat_map(selector)
    }

    /// Projects each element to a sequence with `collection_selector`, then combines the
    /// element with each item of that sequence with `result_selector`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let owners = [("Lan", vec!["cat", "dog"]), ("Chi", vec!["fish"])];
    /// let pets = owners
    ///     .iter()
    ///     .select_many_with(|owner| owner.1.clone(), |owner, pet| format!("{}:{pet}", owner.0))
    ///     .to_vec();
    /// assert_eq!(pets, ["Lan:cat", "Lan:dog", "Chi:fish"]);
    /// ```
    fn select_many_with<U, R, CS, RS>(self, mut collection_selector: CS, mut result_selector: RS) -> impl Iterator<Item = R>
    where
        U: IntoIterator,
        CS: FnMut(&Self::Item) -> U,
        RS: FnMut(&Self::Item, U::Item) -> R,
    {
        let mut outer = self;
        let mut current: Option<(Self::Item, U::IntoIter)> = None;
        iter::from_fn(move || {
            loop {
                if let Some((item, inner)) = &mut current
                    && let Some(value) = inner.next()
                {
                    return Some(result_selector(item, value));
                }
                let item = outer.next()?;
                let inner = collection_selector(&item).into_iter();
                current = Some((item, inner));
            }
        })
    }

    /// Combines the elements of three sequences into triples. Stops at the end of the
    /// shortest.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let triples = [1, 2, 3].into_iter().zip3(["a", "b"], [true, false, true]).to_vec();
    /// assert_eq!(triples, [(1, "a", true), (2, "b", false)]);
    /// ```
    fn zip3<B, C>(self, second: B, third: C) -> impl Iterator<Item = (Self::Item, B::Item, C::Item)>
    where
        B: IntoIterator,
        C: IntoIterator,
    {
        self.zip(second).zip(third).map(|((a, b), c)| (a, b, c))
    }

    // Partitioning

    /// Skips elements while `predicate`, which also receives the element's index, holds.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let rest = [5, 4, 3, 10].into_iter().skip_while_indexed(|value, index| *value > index as i32 + 2).to_vec();
    /// assert_eq!(rest, [3, 10]);
    /// ```
    fn skip_while_indexed<P>(self, mut predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item, usize) -> bool,
    {
        self.enumerate().skip_while(move |(index, item)| predicate(item, *index)).map(|(_, item)| item)
    }

    /// Returns elements while `predicate`, which also receives the element's index, holds.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let first_two = [5, 4, 3, 10].into_iter().take_while_indexed(|_, index| index < 2).to_vec();
    /// assert_eq!(first_two, [5, 4]);
    /// ```
    fn take_while_indexed<P>(self, mut predicate: P) -> impl Iterator<Item = Self::Item>
    where
        P: FnMut(&Self::Item, usize) -> bool,
    {
        self.enumerate().take_while(move |(index, item)| predicate(item, *index)).map(|(_, item)| item)
    }

    /// Returns the elements whose index is in `range`, like `Take(Range)` with indexes from
    /// the start. Use [`take_last`](Self::take_last) and [`skip_last`](Self::skip_last) for
    /// indexes from the end.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!((0..10).take_range(2..5).to_vec(), [2, 3, 4]);
    /// assert_eq!((0..10).take_range(8..).to_vec(), [8, 9]);
    /// ```
    fn take_range<B>(self, range: B) -> impl Iterator<Item = Self::Item>
    where
        B: RangeBounds<usize>,
    {
        let start = match range.start_bound() {
            Bound::Included(start) => *start,
            Bound::Excluded(start) => start.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(end) => Some(end.saturating_add(1)),
            Bound::Excluded(end) => Some(*end),
            Bound::Unbounded => None,
        };
        self.skip(start).take(end.map_or(usize::MAX, |end| end.saturating_sub(start)))
    }

    /// Splits the sequence into chunks of `size` elements. The last chunk may be shorter.
    ///
    /// # Panics
    ///
    /// Panics if `size` is zero.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let chunks = (1..=5).chunk(2).to_vec();
    /// assert_eq!(chunks, [vec![1, 2], vec![3, 4], vec![5]]);
    /// ```
    fn chunk(self, size: usize) -> impl Iterator<Item = Vec<Self::Item>> {
        assert!(size > 0, "chunk size must be greater than zero");
        let mut source = self.fuse();
        iter::from_fn(move || {
            let chunk: Vec<Self::Item> = source.by_ref().take(size).collect();
            (!chunk.is_empty()).then_some(chunk)
        })
    }

    /// Returns the last `count` elements.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!((1..=5).take_last(2).to_vec(), [4, 5]);
    /// ```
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!((1..=5).skip_last(2).to_vec(), [1, 2, 3]);
    /// ```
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let by_length = ["ccc", "a", "bb"].into_iter().order_by(|word| word.len()).to_vec();
    /// assert_eq!(by_length, ["a", "bb", "ccc"]);
    /// ```
    fn order_by<K, F>(self, key_selector: F) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&Self::Item) -> K,
    {
        OrderedEnumerable::new(self, move |a, b| key_selector(a).cmp(&key_selector(b)))
    }

    /// Sorts the elements by `key_selector`, descending. The sort is stable.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let by_length = ["ccc", "a", "bb"].into_iter().order_by_descending(|word| word.len()).to_vec();
    /// assert_eq!(by_length, ["ccc", "bb", "a"]);
    /// ```
    fn order_by_descending<K, F>(self, key_selector: F) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&Self::Item) -> K,
    {
        OrderedEnumerable::new(self, move |a, b| key_selector(b).cmp(&key_selector(a)))
    }

    /// Sorts the elements with `comparer`. The sort is stable.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let descending = [3, 1, 2].into_iter().order_with(|a, b| b.cmp(a)).to_vec();
    /// assert_eq!(descending, [3, 2, 1]);
    /// ```
    fn order_with<C>(self, comparer: C) -> OrderedEnumerable<Self, C>
    where
        C: Fn(&Self::Item, &Self::Item) -> Ordering,
    {
        OrderedEnumerable::new(self, comparer)
    }

    /// Sorts the elements ascending.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([3, 1, 2].into_iter().order().to_vec(), [1, 2, 3]);
    /// ```
    fn order(self) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        Self::Item: Ord,
    {
        OrderedEnumerable::new(self, |a: &Self::Item, b: &Self::Item| a.cmp(b))
    }

    /// Sorts the elements descending.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([3, 1, 2].into_iter().order_descending().to_vec(), [3, 2, 1]);
    /// ```
    fn order_descending(self) -> OrderedEnumerable<Self, impl Fn(&Self::Item, &Self::Item) -> Ordering>
    where
        Self::Item: Ord,
    {
        OrderedEnumerable::new(self, |a: &Self::Item, b: &Self::Item| b.cmp(a))
    }

    /// Returns the elements in a random order, like `Shuffle` in .NET 10. Each call uses a
    /// new seed from the standard library's hasher randomness, which suits sampling and
    /// games but not cryptography.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let shuffled = (1..=5).shuffle().to_vec();
    /// assert_eq!(shuffled.len(), 5);
    /// assert_eq!(shuffled.into_iter().order().to_vec(), [1, 2, 3, 4, 5]);
    /// ```
    fn shuffle(self) -> impl Iterator<Item = Self::Item> {
        deferred(move || {
            let mut items: Vec<Self::Item> = self.collect();
            let mut state = RandomState::new().hash_one(items.len());
            // Fisher-Yates with SplitMix64 as the generator.
            for last in (1..items.len()).rev() {
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut mixed = state;
                mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                mixed ^= mixed >> 31;
                let chosen = (mixed % (last as u64 + 1)) as usize;
                items.swap(last, chosen);
            }
            items
        })
    }

    /// Returns the elements in reverse order. Unlike [`Iterator::rev`], it works on any iterator.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!((1..=3).reverse().to_vec(), [3, 2, 1]);
    /// ```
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let groups = (1..=6).group_by(|x| x % 3).map(|group| (*group.key(), group.elements().to_vec())).to_vec();
    /// assert_eq!(groups, [(1, vec![1, 4]), (2, vec![2, 5]), (0, vec![3, 6])]);
    /// ```
    fn group_by<K, F>(self, key_selector: F) -> impl Iterator<Item = Grouping<K, Self::Item>>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        deferred(move || grouping::group(self, key_selector))
    }

    /// Groups the elements by `key_selector` and keeps `element_selector`'s projection of
    /// each element. Use [`select`](Self::select) on the groups for a result selector.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25), ("Chi", 30)];
    /// let names = people.iter().group_by_with(|person| person.1, |person| person.0).map(|group| group.into_parts()).to_vec();
    /// assert_eq!(names, [(30, vec!["Lan", "Chi"]), (25, vec!["Binh"])]);
    /// ```
    fn group_by_with<K, V, F, E>(self, mut key_selector: F, mut element_selector: E) -> impl Iterator<Item = Grouping<K, V>>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
        E: FnMut(Self::Item) -> V,
    {
        deferred(move || grouping::group_pairs(self.map(|item| (key_selector(&item), element_selector(item)))))
    }

    /// Counts the elements of each key. Keys come in the order they first appear.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let counts = ["apple", "bean", "avocado"].into_iter().count_by(|word| word.chars().next()).to_vec();
    /// assert_eq!(counts, [(Some('a'), 2), (Some('b'), 1)]);
    /// ```
    fn count_by<K, F>(self, mut key_selector: F) -> impl Iterator<Item = (K, usize)>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        deferred(move || grouping::fold_by(self.map(|item| (key_selector(&item), ())), |_| 0, |count, ()| count + 1))
    }

    /// Folds the elements of each key into a copy of `seed` with `func`. Keys come in the
    /// order they first appear.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let lengths = ["apple", "bean", "avocado"]
    ///     .into_iter()
    ///     .aggregate_by(|word| word.chars().next(), 0, |total, word| total + word.len())
    ///     .to_vec();
    /// assert_eq!(lengths, [(Some('a'), 12), (Some('b'), 4)]);
    /// ```
    fn aggregate_by<K, A, F, G>(self, mut key_selector: F, seed: A, func: G) -> impl Iterator<Item = (K, A)>
    where
        K: Eq + Hash,
        A: Clone,
        F: FnMut(&Self::Item) -> K,
        G: FnMut(A, Self::Item) -> A,
    {
        deferred(move || grouping::fold_by(self.map(|item| (key_selector(&item), item)), |_| seed.clone(), func))
    }

    /// Pairs each element with every element of `inner` that has an equal key, like an
    /// inner join. Results come in outer order, then inner order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let customers = [(1, "Lan"), (2, "Binh")];
    /// let orders = [(10, 1), (11, 1)];
    /// let pairs = customers
    ///     .iter()
    ///     .join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.1, order.0))
    ///     .to_vec();
    /// assert_eq!(pairs, [("Lan", 10), ("Lan", 11)]);
    /// ```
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let customers = [(1, "Lan"), (2, "Binh")];
    /// let orders = [(10, 1), (11, 1)];
    /// let counts = customers
    ///     .iter()
    ///     .group_join(orders.iter(), |customer| customer.0, |order| order.1, |customer, orders| (customer.1, orders.len()))
    ///     .to_vec();
    /// assert_eq!(counts, [("Lan", 2), ("Binh", 0)]);
    /// ```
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

    /// Pairs each element with every element of `inner` that has an equal key, or with
    /// `None` if there is none, like a left outer join. Results come in outer order, then
    /// inner order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let customers = [(1, "Lan"), (2, "Binh")];
    /// let orders = [(10, 1)];
    /// let pairs = customers
    ///     .iter()
    ///     .left_join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.1, order.map(|order| order.0)))
    ///     .to_vec();
    /// assert_eq!(pairs, [("Lan", Some(10)), ("Binh", None)]);
    /// ```
    fn left_join<U, K, R, OK, IK, RS>(self, inner: U, mut outer_key: OK, inner_key: IK, mut result_selector: RS) -> impl Iterator<Item = R>
    where
        U: IntoIterator,
        K: Eq + Hash,
        OK: FnMut(&Self::Item) -> K,
        IK: FnMut(&U::Item) -> K,
        RS: FnMut(&Self::Item, Option<&U::Item>) -> R,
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
                    return Some(result_selector(item, Some(matched)));
                }
                let item = outer.next()?;
                let key = outer_key(&item);
                if !lookup.contains_key(&key) {
                    return Some(result_selector(&item, None));
                }
                current = Some((item, key, 0));
            }
        })
    }

    /// Pairs each element of `inner` with every element that has an equal key, or with
    /// `None` if there is none, like a right outer join. Results come in inner order, then
    /// outer order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let customers = [(1, "Lan")];
    /// let orders = [(10, 1), (11, 9)];
    /// let pairs = customers
    ///     .iter()
    ///     .right_join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.map(|customer| customer.1), order.0))
    ///     .to_vec();
    /// assert_eq!(pairs, [(Some("Lan"), 10), (None, 11)]);
    /// ```
    fn right_join<U, K, R, OK, IK, RS>(self, inner: U, outer_key: OK, mut inner_key: IK, mut result_selector: RS) -> impl Iterator<Item = R>
    where
        U: IntoIterator,
        K: Eq + Hash,
        OK: FnMut(&Self::Item) -> K,
        IK: FnMut(&U::Item) -> K,
        RS: FnMut(Option<&Self::Item>, &U::Item) -> R,
    {
        let mut inner = inner.into_iter();
        let mut pending = Some((self, outer_key));
        let mut lookup: HashMap<K, Vec<Self::Item>> = HashMap::new();
        let mut current: Option<(U::Item, K, usize)> = None;
        iter::from_fn(move || {
            if let Some((outer, outer_key)) = pending.take() {
                lookup = grouping::lookup(outer, outer_key);
            }
            loop {
                if let Some((item, key, position)) = &mut current
                    && let Some(matched) = lookup.get(key).and_then(|matches| matches.get(*position))
                {
                    *position += 1;
                    return Some(result_selector(Some(matched), item));
                }
                let item = inner.next()?;
                let key = inner_key(&item);
                if !lookup.contains_key(&key) {
                    return Some(result_selector(None, &item));
                }
                current = Some((item, key, 0));
            }
        })
    }

    // Set operations

    /// Removes duplicate elements, keeping the first occurrence.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2, 1, 3, 2].into_iter().distinct().to_vec(), [1, 2, 3]);
    /// ```
    fn distinct(self) -> impl Iterator<Item = Self::Item>
    where
        Self::Item: Eq + Hash + Clone,
    {
        let mut seen = HashSet::new();
        self.filter(move |item| seen.insert(item.clone()))
    }

    /// Removes elements whose key was already seen, keeping the first occurrence.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let words = ["apple", "avocado", "bean"].into_iter().distinct_by(|word| word.len() > 4).to_vec();
    /// assert_eq!(words, ["apple", "bean"]);
    /// ```
    fn distinct_by<K, F>(self, mut key_selector: F) -> impl Iterator<Item = Self::Item>
    where
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        let mut seen = HashSet::new();
        self.filter(move |item| seen.insert(key_selector(item)))
    }

    /// Returns the distinct elements of both sequences, in order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2].into_iter().union([2, 3]).to_vec(), [1, 2, 3]);
    /// ```
    fn union<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
        Self::Item: Eq + Hash + Clone,
    {
        self.chain(other).distinct()
    }

    /// Returns the distinct elements that also appear in `other`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2, 3, 2].into_iter().intersect([2, 3, 4]).to_vec(), [2, 3]);
    /// ```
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2, 3, 1].into_iter().except([2]).to_vec(), [1, 3]);
    /// ```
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

    /// Returns the elements of both sequences whose key was not seen before, in order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25)];
    /// let more = [("Chi", 30), ("Dung", 41)];
    /// let names = people.into_iter().union_by(more, |person| person.1).map(|person| person.0).to_vec();
    /// assert_eq!(names, ["Lan", "Binh", "Dung"]);
    /// ```
    fn union_by<U, K, F>(self, other: U, key_selector: F) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        self.chain(other).distinct_by(key_selector)
    }

    /// Returns the elements whose key appears in `keys`, once per key.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25), ("Chi", 30)];
    /// let names = people.into_iter().intersect_by([30], |person| person.1).map(|person| person.0).to_vec();
    /// assert_eq!(names, ["Lan"]);
    /// ```
    fn intersect_by<U, K, F>(self, keys: U, mut key_selector: F) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = K>,
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        let mut pending = Some(keys);
        let mut remaining = HashSet::new();
        self.filter(move |item| {
            if let Some(keys) = pending.take() {
                remaining.extend(keys);
            }
            remaining.remove(&key_selector(item))
        })
    }

    /// Returns the elements whose key does not appear in `keys`, once per key.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25), ("Chi", 41)];
    /// let names = people.into_iter().except_by([25], |person| person.1).map(|person| person.0).to_vec();
    /// assert_eq!(names, ["Lan", "Chi"]);
    /// ```
    fn except_by<U, K, F>(self, keys: U, mut key_selector: F) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = K>,
        K: Eq + Hash,
        F: FnMut(&Self::Item) -> K,
    {
        let mut pending = Some(keys);
        let mut seen = HashSet::new();
        self.filter(move |item| {
            if let Some(keys) = pending.take() {
                seen.extend(keys);
            }
            seen.insert(key_selector(item))
        })
    }

    // Concatenation

    /// Appends the elements of `other`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2].into_iter().concat([2, 3]).to_vec(), [1, 2, 2, 3]);
    /// ```
    fn concat<U>(self, other: U) -> impl Iterator<Item = Self::Item>
    where
        U: IntoIterator<Item = Self::Item>,
    {
        self.chain(other)
    }

    /// Adds `item` after the last element.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([1, 2].into_iter().append(3).to_vec(), [1, 2, 3]);
    /// ```
    fn append(self, item: Self::Item) -> impl Iterator<Item = Self::Item> {
        self.chain(iter::once(item))
    }

    /// Adds `item` before the first element.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([2, 3].into_iter().prepend(1).to_vec(), [1, 2, 3]);
    /// ```
    fn prepend(self, item: Self::Item) -> impl Iterator<Item = Self::Item> {
        iter::once(item).chain(self)
    }

    /// Returns the elements, or a single default value if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().default_if_empty().to_vec(), [0]);
    /// assert_eq!([5].into_iter().default_if_empty().to_vec(), [5]);
    /// ```
    fn default_if_empty(self) -> impl Iterator<Item = Self::Item>
    where
        Self::Item: Default,
    {
        self.default_if_empty_with(Default::default())
    }

    /// Returns the elements, or `value` alone if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().default_if_empty_with(7).to_vec(), [7]);
    /// ```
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

    /// Returns the first element. Fails if there are none.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([4, 5].into_iter().first(), Ok(4));
    /// assert_eq!([4, 5].into_iter().where_(|x| *x > 4).first(), Ok(5));
    /// assert_eq!(linqrs::empty::<i32>().first(), Err(LinqError::NoElements));
    /// ```
    fn first(mut self) -> LinqResult<Self::Item> {
        self.next().ok_or(LinqError::NoElements)
    }

    /// Returns the first element, or the default value if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().first_or_default(), 0);
    /// ```
    fn first_or_default(mut self) -> Self::Item
    where
        Self::Item: Default,
    {
        self.next().unwrap_or_default()
    }

    /// Returns the first element, or `value` if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().first_or_default_with(-1), -1);
    /// assert_eq!([4, 5].into_iter().first_or_default_with(-1), 4);
    /// ```
    fn first_or_default_with(mut self, value: Self::Item) -> Self::Item {
        self.next().unwrap_or(value)
    }

    /// Returns the last element. Fails if there are none. [`Iterator::last`] returns an
    /// `Option`.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([4, 5].into_iter().last_(), Ok(5));
    /// assert_eq!(linqrs::empty::<i32>().last_(), Err(LinqError::NoElements));
    /// ```
    fn last_(self) -> LinqResult<Self::Item> {
        self.last().ok_or(LinqError::NoElements)
    }

    /// Returns the last element, or the default value if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([4, 5].into_iter().last_or_default(), 5);
    /// assert_eq!(linqrs::empty::<i32>().last_or_default(), 0);
    /// ```
    fn last_or_default(self) -> Self::Item
    where
        Self::Item: Default,
    {
        self.last().unwrap_or_default()
    }

    /// Returns the last element, or `value` if there are none.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().last_or_default_with(-1), -1);
    /// ```
    fn last_or_default_with(self, value: Self::Item) -> Self::Item {
        self.last().unwrap_or(value)
    }

    /// Returns the only element. Fails if there are no elements or more than one.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// use linqrs::LinqError;
    ///
    /// assert_eq!([7].into_iter().single(), Ok(7));
    /// assert_eq!([7, 8].into_iter().single(), Err(LinqError::MoreThanOneElement));
    /// assert_eq!(linqrs::empty::<i32>().single(), Err(LinqError::NoElements));
    /// ```
    fn single(mut self) -> LinqResult<Self::Item> {
        let item = self.next().ok_or(LinqError::NoElements)?;
        match self.next() {
            Some(_) => Err(LinqError::MoreThanOneElement),
            None => Ok(item),
        }
    }

    /// Returns the only element, or the default value if there are none. Fails if there is
    /// more than one.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().single_or_default(), Ok(0));
    /// ```
    fn single_or_default(self) -> LinqResult<Self::Item>
    where
        Self::Item: Default,
    {
        match self.single() {
            Err(LinqError::NoElements) => Ok(Default::default()),
            other => other,
        }
    }

    /// Returns the only element, or `value` if there are none. Fails if there is more than
    /// one.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!(linqrs::empty::<i32>().single_or_default_with(-1), Ok(-1));
    /// ```
    fn single_or_default_with(self, value: Self::Item) -> LinqResult<Self::Item> {
        match self.single() {
            Err(LinqError::NoElements) => Ok(value),
            other => other,
        }
    }

    /// Returns the element at `index`. Fails if the sequence is shorter.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([10, 20, 30].into_iter().element_at(1), Ok(20));
    /// assert_eq!([10, 20, 30].into_iter().element_at(5), Err(LinqError::IndexOutOfRange));
    /// ```
    fn element_at(mut self, index: usize) -> LinqResult<Self::Item> {
        self.nth(index).ok_or(LinqError::IndexOutOfRange)
    }

    /// Returns the element `index` places from the end, like `ElementAt(^index)`: `1` is
    /// the last element. Fails for `0` or if the sequence is shorter.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([10, 20, 30].into_iter().element_at_from_end(1), Ok(30));
    /// assert_eq!([10, 20, 30].into_iter().element_at_from_end(3), Ok(10));
    /// assert_eq!([10, 20, 30].into_iter().element_at_from_end(4), Err(LinqError::IndexOutOfRange));
    /// ```
    fn element_at_from_end(self, index: usize) -> LinqResult<Self::Item> {
        if index == 0 {
            return Err(LinqError::IndexOutOfRange);
        }
        let mut window = VecDeque::new();
        for item in self {
            if window.len() == index {
                window.pop_front();
            }
            window.push_back(item);
        }
        if window.len() < index {
            return Err(LinqError::IndexOutOfRange);
        }
        window.pop_front().ok_or(LinqError::IndexOutOfRange)
    }

    /// Returns the element at `index`, or the default value if the sequence is shorter.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!([10, 20, 30].into_iter().element_at_or_default(5), 0);
    /// ```
    fn element_at_or_default(mut self, index: usize) -> Self::Item
    where
        Self::Item: Default,
    {
        self.nth(index).unwrap_or_default()
    }

    // Quantifiers and aggregation

    /// Returns whether the sequence has any element, like `Any()` without a predicate.
    /// [`Iterator::any`] takes the predicate.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert!([1].into_iter().has_any());
    /// assert!(!linqrs::empty::<i32>().has_any());
    /// ```
    fn has_any(mut self) -> bool {
        self.next().is_some()
    }

    /// Returns whether any element equals `value`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert!(["a", "b"].into_iter().contains("b"));
    /// assert!(![1, 2].iter().contains(&3));
    /// ```
    fn contains<Q>(mut self, value: &Q) -> bool
    where
        Q: PartialEq + ?Sized,
        Self::Item: Borrow<Q>,
    {
        self.any(|item| item.borrow() == value)
    }

    /// Returns whether both sequences have equal elements in the same order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert!([1, 2].into_iter().sequence_equal(vec![1, 2]));
    /// assert!(![1, 2].into_iter().sequence_equal([2, 1]));
    /// ```
    fn sequence_equal<U>(self, other: U) -> bool
    where
        U: IntoIterator,
        Self::Item: PartialEq<U::Item>,
    {
        self.eq(other)
    }

    /// Folds the elements into `seed` with `func`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let text = ["a", "b", "c"].into_iter().aggregate(String::new(), |text, item| text + item);
    /// assert_eq!(text, "abc");
    /// ```
    fn aggregate<A, F>(self, seed: A, func: F) -> A
    where
        F: FnMut(A, Self::Item) -> A,
    {
        self.fold(seed, func)
    }

    /// Folds the elements into `seed` with `func`, then maps the result with
    /// `result_selector`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let summary = [1, 2, 3].into_iter().aggregate_with(0, |sum, x| sum + x, |sum| format!("sum={sum}"));
    /// assert_eq!(summary, "sum=6");
    /// ```
    fn aggregate_with<A, R, F, RS>(self, seed: A, func: F, result_selector: RS) -> R
    where
        F: FnMut(A, Self::Item) -> A,
        RS: FnOnce(A) -> R,
    {
        result_selector(self.fold(seed, func))
    }

    /// Returns the smallest element, of several the first. Fails if there are no elements.
    /// [`Iterator::min`] returns an `Option`.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([2, 1, 3].into_iter().min_(), Ok(1));
    /// assert_eq!(linqrs::empty::<i32>().min_(), Err(LinqError::NoElements));
    /// ```
    fn min_(self) -> LinqResult<Self::Item>
    where
        Self::Item: Ord,
    {
        self.min().ok_or(LinqError::NoElements)
    }

    /// Returns the largest element, of several the first as in .NET. Fails if there are no
    /// elements. [`Iterator::max`] returns an `Option`, and of several the last.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([2, 3, 1].into_iter().max_(), Ok(3));
    /// assert_eq!(linqrs::empty::<i32>().max_(), Err(LinqError::NoElements));
    /// ```
    fn max_(self) -> LinqResult<Self::Item>
    where
        Self::Item: Ord,
    {
        self.reduce_(|largest, item| if item > largest { item } else { largest })
    }

    /// Returns the element with the smallest key, of several the first. Fails if there are no
    /// elements. [`Iterator::min_by_key`] returns an `Option`, and [`Iterator::min_by`] takes
    /// a comparison instead of a key.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!(["bb", "a", "c"].into_iter().min_by_(|word| word.len()), Ok("a"));
    /// assert_eq!(linqrs::empty::<i32>().min_by_(|x| *x), Err(LinqError::NoElements));
    /// ```
    fn min_by_<K, F>(self, mut key_selector: F) -> LinqResult<Self::Item>
    where
        K: Ord,
        F: FnMut(&Self::Item) -> K,
    {
        let keyed = self.map(|item| (key_selector(&item), item));
        keyed.reduce_(|smallest, next| if next.0 < smallest.0 { next } else { smallest }).map(|(_, item)| item)
    }

    /// Returns the element with the largest key, of several the first as in .NET. Fails if
    /// there are no elements. [`Iterator::max_by_key`] returns an `Option`, and of several
    /// the last. [`Iterator::max_by`] takes a comparison instead of a key.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!(["a", "bb", "cc"].into_iter().max_by_(|word| word.len()), Ok("bb"));
    /// assert_eq!(linqrs::empty::<i32>().max_by_(|x| *x), Err(LinqError::NoElements));
    /// ```
    fn max_by_<K, F>(self, mut key_selector: F) -> LinqResult<Self::Item>
    where
        K: Ord,
        F: FnMut(&Self::Item) -> K,
    {
        let keyed = self.map(|item| (key_selector(&item), item));
        keyed.reduce_(|largest, next| if next.0 > largest.0 { next } else { largest }).map(|(_, item)| item)
    }

    /// Folds the elements into the first one with `func`, like `Aggregate(func)` without a
    /// seed. Fails if there are no elements. [`Iterator::reduce`] returns an `Option`.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([2, 3, 4].into_iter().reduce_(|product, x| product * x), Ok(24));
    /// assert_eq!(linqrs::empty::<i32>().reduce_(|sum, x| sum + x), Err(LinqError::NoElements));
    /// ```
    fn reduce_<F>(self, func: F) -> LinqResult<Self::Item>
    where
        F: FnMut(Self::Item, Self::Item) -> Self::Item,
    {
        self.reduce(func).ok_or(LinqError::NoElements)
    }

    /// Returns the arithmetic mean. Fails if there are no elements.
    ///
    /// ```no_run
    /// use linqrs::{Linq, LinqError};
    ///
    /// assert_eq!([1, 2, 3, 4].into_iter().average(), Ok(2.5));
    /// assert_eq!(linqrs::empty::<i32>().average(), Err(LinqError::NoElements));
    /// ```
    fn average(self) -> LinqResult<f64>
    where
        Self::Item: Average,
    {
        let (sum, count) = self.fold((0.0, 0usize), |(sum, count), item| (sum + item.to_f64(), count + 1));
        if count == 0 {
            return Err(LinqError::NoElements);
        }
        Ok(sum / count as f64)
    }

    // Conversion

    /// Collects the elements into a `Vec`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let squares: Vec<i32> = (1..=3).select(|x| x * x).to_vec();
    /// assert_eq!(squares, [1, 4, 9]);
    /// ```
    fn to_vec(self) -> Vec<Self::Item> {
        self.collect()
    }

    /// Alias of [`to_vec`](Self::to_vec), named after .NET `ToList`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// assert_eq!((1..=3).to_list(), vec![1, 2, 3]);
    /// ```
    fn to_list(self) -> Vec<Self::Item> {
        self.to_vec()
    }

    /// Collects the elements into a boxed slice.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let array: Box<[i32]> = (1..=3).to_array();
    /// assert_eq!(&*array, &[1, 2, 3]);
    /// ```
    fn to_array(self) -> Box<[Self::Item]> {
        self.collect()
    }

    /// Collects the distinct elements into a `HashSet`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let set = [1, 2, 1].into_iter().to_hash_set();
    /// assert_eq!(set.len(), 2);
    /// ```
    fn to_hash_set(self) -> HashSet<Self::Item>
    where
        Self::Item: Eq + Hash,
    {
        self.collect()
    }

    /// Collects the elements into a `HashMap`. Fails if two elements have the same key.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// use linqrs::LinqError;
    ///
    /// let ages = [("Lan", 30), ("Chi", 25)].into_iter().to_dictionary(|person| person.0, |person| person.1).unwrap();
    /// assert_eq!(ages["Chi"], 25);
    /// let duplicate = [("Lan", 30), ("Lan", 31)].into_iter().to_dictionary(|person| person.0, |person| person.1);
    /// assert_eq!(duplicate, Err(LinqError::DuplicateKey));
    /// ```
    fn to_dictionary<K, V, KF, VF>(self, mut key_selector: KF, mut value_selector: VF) -> LinqResult<HashMap<K, V>>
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
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let lookup = ["apple", "avocado", "bean"].into_iter().to_lookup(|word| word.chars().next());
    /// assert_eq!(lookup[&Some('a')], ["apple", "avocado"]);
    /// ```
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
