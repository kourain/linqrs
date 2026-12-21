use std::collections::HashMap;
use std::hash::Hash;

/// A key and the elements that share it, produced by [`Linq::group_by`](crate::Linq::group_by).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grouping<K, T> {
    key: K,
    elements: Vec<T>,
}

impl<K, T> Grouping<K, T> {
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn elements(&self) -> &[T] {
        &self.elements
    }

    pub fn len(&self) -> usize {
        self.elements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.elements.iter()
    }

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

pub(crate) fn group<I, K, F>(source: I, mut key_selector: F) -> Vec<Grouping<K, I::Item>>
where
    I: Iterator,
    K: Eq + Hash,
    F: FnMut(&I::Item) -> K,
{
    let mut index: HashMap<K, usize> = HashMap::new();
    let mut groups: Vec<Vec<I::Item>> = Vec::new();
    for item in source {
        let key = key_selector(&item);
        let slot = *index.entry(key).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[slot].push(item);
    }
    let mut keys: Vec<Option<K>> = std::iter::repeat_with(|| None).take(groups.len()).collect();
    for (key, slot) in index {
        keys[slot] = Some(key);
    }
    keys.into_iter()
        .zip(groups)
        .map(|(key, elements)| Grouping {
            key: key.expect("every group has a key"),
            elements,
        })
        .collect()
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
