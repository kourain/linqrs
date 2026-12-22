use std::cmp::Ordering;

/// A sequence sorted by one or more keys, produced by [`Linq::order_by`](crate::Linq::order_by)
/// and its variants.
///
/// The source is buffered and sorted when the first element is requested. The sort is stable,
/// so elements with equal keys keep their source order. Add secondary keys with
/// [`then_by`](Self::then_by) and [`then_by_descending`](Self::then_by_descending).
pub struct OrderedEnumerable<I: Iterator, C> {
    source: Option<I>,
    comparer: C,
    sorted: Option<std::vec::IntoIter<I::Item>>,
}

impl<I, C> OrderedEnumerable<I, C>
where
    I: Iterator,
    C: Fn(&I::Item, &I::Item) -> Ordering,
{
    pub(crate) fn new(source: I, comparer: C) -> Self {
        Self {
            source: Some(source),
            comparer,
            sorted: None,
        }
    }

    /// Sorts elements that compare equal so far by `key_selector`, ascending.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25), ("An", 30)];
    /// let sorted = people.into_iter().order_by_descending(|person| person.1).then_by(|person| person.0).to_vec();
    /// assert_eq!(sorted, [("An", 30), ("Lan", 30), ("Binh", 25)]);
    /// ```
    pub fn then_by<K, F>(self, key_selector: F) -> OrderedEnumerable<I, impl Fn(&I::Item, &I::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&I::Item) -> K,
    {
        self.then_with(move |a, b| key_selector(a).cmp(&key_selector(b)))
    }

    /// Sorts elements that compare equal so far by `key_selector`, descending.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let people = [("Lan", 30), ("Binh", 25), ("An", 30)];
    /// let sorted = people.into_iter().order_by(|person| person.1).then_by_descending(|person| person.0).to_vec();
    /// assert_eq!(sorted, [("Binh", 25), ("Lan", 30), ("An", 30)]);
    /// ```
    pub fn then_by_descending<K, F>(self, key_selector: F) -> OrderedEnumerable<I, impl Fn(&I::Item, &I::Item) -> Ordering>
    where
        K: Ord,
        F: Fn(&I::Item) -> K,
    {
        self.then_with(move |a, b| key_selector(b).cmp(&key_selector(a)))
    }

    /// Sorts elements that compare equal so far with `comparer`.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let words = ["bb", "a", "ab", "c"];
    /// let sorted = words.into_iter().order_by(|word| word.len()).then_with(|a, b| b.cmp(a)).to_vec();
    /// assert_eq!(sorted, ["c", "a", "bb", "ab"]);
    /// ```
    pub fn then_with<D>(self, comparer: D) -> OrderedEnumerable<I, impl Fn(&I::Item, &I::Item) -> Ordering>
    where
        D: Fn(&I::Item, &I::Item) -> Ordering,
    {
        let first = self.comparer;
        let comparer = move |a: &I::Item, b: &I::Item| first(a, b).then_with(|| comparer(a, b));
        let sorted = self.sorted.map(|rest| {
            let mut items: Vec<I::Item> = rest.collect();
            items.sort_by(&comparer);
            items.into_iter()
        });
        OrderedEnumerable {
            source: self.source,
            comparer,
            sorted,
        }
    }

    fn sorted(&mut self) -> &mut std::vec::IntoIter<I::Item> {
        self.sorted.get_or_insert_with(|| {
            let mut items: Vec<I::Item> = self.source.take().into_iter().flatten().collect();
            items.sort_by(&self.comparer);
            items.into_iter()
        })
    }
}

impl<I, C> Iterator for OrderedEnumerable<I, C>
where
    I: Iterator,
    C: Fn(&I::Item, &I::Item) -> Ordering,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        self.sorted().next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match (&self.sorted, &self.source) {
            (Some(sorted), _) => sorted.size_hint(),
            (None, Some(source)) => source.size_hint(),
            (None, None) => (0, Some(0)),
        }
    }
}
