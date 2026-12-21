/// Returns `count` consecutive integers starting at `start`, like `Enumerable.Range`.
///
/// # Panics
///
/// Panics if `count` is negative or `start + count - 1` overflows `i32`.
pub fn range(start: i32, count: i32) -> impl DoubleEndedIterator<Item = i32> + ExactSizeIterator + Clone {
    assert!(count >= 0, "range count must not be negative");
    assert!(count == 0 || start.checked_add(count - 1).is_some(), "range start + count - 1 overflows i32");
    (0..count).map(move |offset| start + offset)
}

/// Returns `value` repeated `count` times, like `Enumerable.Repeat`.
pub fn repeat<T: Clone>(value: T, count: usize) -> std::iter::RepeatN<T> {
    std::iter::repeat_n(value, count)
}

/// Returns an empty sequence, like `Enumerable.Empty`.
pub fn empty<T>() -> std::iter::Empty<T> {
    std::iter::empty()
}
