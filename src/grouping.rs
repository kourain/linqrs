use std::collections::HashMap;
use std::hash::Hash;

/// A key and the elements that share it, produced by [`Linq::group_by`](crate::Linq::group_by).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grouping<K, T> {
    key: K,
    elements: Vec<T>,
}

impl<K, T> Grouping<K, T> {
    /// The key that the group's elements share.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// assert_eq!(*group.key(), 1);
    /// ```
    pub fn key(&self) -> &K {
        &self.key
    }

    /// The group's elements, in source order.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// assert_eq!(group.elements(), [1, 3]);
    /// ```
    pub fn elements(&self) -> &[T] {
        &self.elements
    }

    /// The number of elements in the group.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// assert_eq!(group.len(), 2);
    /// ```
    pub fn len(&self) -> usize {
        self.elements.len()
    }

    /// Whether the group has no elements. A group from `group_by` always has one.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// assert!(!group.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Iterates over the group's elements by reference.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// assert_eq!(group.iter().sum::<i32>(), 4);
    /// ```
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.elements.iter()
    }

    /// Splits the group into its key and its elements.
    ///
    /// ```no_run
    /// use linqrs::Linq;
    ///
    /// let group = [1, 2, 3, 4].into_iter().group_by(|x| x % 2).first().unwrap();
    /// let (key, elements) = group.into_parts();
    /// assert_eq!((key, elements), (1, vec![1, 3]));
    /// ```
    pub fn into_parts(self) -> (K, Vec<T>) {
        (self.key, self.elements)
    }
}

impl<K, T> IntoIterator for Grouping<K, T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        self.elements.into_iter()
    }
}

impl<'a, K, T> IntoIterator for &'a Grouping<K, T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.elements.iter()
    }
}

/// Folds the values of each key into an accumulator. Keys come in the order they first
/// appear.
pub(crate) fn fold_by<I, K, V, A, S, F>(pairs: I, mut seed: S, mut func: F) -> Vec<(K, A)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Eq + Hash,
    S: FnMut(&K) -> A,
    F: FnMut(A, V) -> A,
{
    let mut index: HashMap<K, usize> = HashMap::new();
    let mut accumulators: Vec<Option<A>> = Vec::new();
    for (key, value) in pairs {
        let slot = match index.get(&key) {
            Some(slot) => *slot,
            None => {
                accumulators.push(Some(seed(&key)));
                index.insert(key, accumulators.len() - 1);
                accumulators.len() - 1
            }
        };
        let accumulator = accumulators[slot].take().expect("accumulator is present between items");
        accumulators[slot] = Some(func(accumulator, value));
    }
    let mut keys: Vec<Option<K>> = std::iter::repeat_with(|| None).take(accumulators.len()).collect();
    for (key, slot) in index {
        keys[slot] = Some(key);
    }
    keys.into_iter()
        .zip(accumulators)
        .map(|(key, accumulator)| (key.expect("every slot has a key"), accumulator.expect("every slot has an accumulator")))
        .collect()
}

pub(crate) fn group_pairs<I, K, V>(pairs: I) -> Vec<Grouping<K, V>>
where
    I: IntoIterator<Item = (K, V)>,
    K: Eq + Hash,
{
    fold_by(pairs, |_| Vec::new(), |mut elements, value| {
        elements.push(value);
        elements
    })
    .into_iter()
    .map(|(key, elements)| Grouping { key, elements })
    .collect()
}

pub(crate) fn group<I, K, F>(source: I, mut key_selector: F) -> Vec<Grouping<K, I::Item>>
where
    I: Iterator,
    K: Eq + Hash,
    F: FnMut(&I::Item) -> K,
{
    group_pairs(source.map(|item| (key_selector(&item), item)))
}

pub(crate) fn lookup<I, K, F>(source: I, mut key_selector: F) -> HashMap<K, Vec<I::Item>>
where
    I: IntoIterator,
    K: Eq + Hash,
    F: FnMut(&I::Item) -> K,
{
    let mut map: HashMap<K, Vec<I::Item>> = HashMap::new();
    for item in source {
        map.entry(key_selector(&item)).or_default().push(item);
    }
    map
}
