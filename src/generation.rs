use crate::Number;

/// Returns `count` consecutive integers starting at `start`, like `Enumerable.Range`.
///
/// # Panics
///
/// Panics if `count` is negative or `start + count - 1` overflows `i32`.
///
/// ```no_run
/// use linqrs::Linq;
///
/// assert_eq!(linqrs::range(5, 3).to_vec(), [5, 6, 7]);
/// ```
pub fn range(start: i32, count: i32) -> impl DoubleEndedIterator<Item = i32> + ExactSizeIterator + Clone {
    assert!(count >= 0, "range count must not be negative");
    assert!(count == 0 || start.checked_add(count - 1).is_some(), "range start + count - 1 overflows i32");
    (0..count).map(move |offset| start + offset)
}

/// Returns `value` repeated `count` times, like `Enumerable.Repeat`.
///
/// ```no_run
/// use linqrs::Linq;
///
/// assert_eq!(linqrs::repeat("x", 3).to_vec(), ["x", "x", "x"]);
/// ```
pub fn repeat<T: Clone>(value: T, count: usize) -> std::iter::RepeatN<T> {
    std::iter::repeat_n(value, count)
}

/// Returns an empty sequence, like `Enumerable.Empty`.
///
/// ```no_run
/// use linqrs::Linq;
///
/// assert_eq!(linqrs::empty::<i32>().count(), 0);
/// ```
pub fn empty<T>() -> std::iter::Empty<T> {
    std::iter::empty()
}

/// Returns `start`, `start + step` and so on while the value does not pass `end_inclusive`,
/// like `Enumerable.Sequence` in .NET 10.
///
/// # Panics
///
/// Panics if `step` is zero while `start` differs from `end_inclusive`, or if `step` moves
/// away from `end_inclusive`.
///
/// ```no_run
/// use linqrs::Linq;
///
/// assert_eq!(linqrs::sequence(1, 10, 3).to_vec(), [1, 4, 7, 10]);
/// assert_eq!(linqrs::sequence(1.0, 0.0, -0.5).to_vec(), [1.0, 0.5, 0.0]);
/// ```
pub fn sequence<T: Number>(start: T, end_inclusive: T, step: T) -> impl Iterator<Item = T> + Clone {
    let ascending = step > T::ZERO;
    if step == T::ZERO {
        assert!(start == end_inclusive, "sequence step must not be zero unless start equals end_inclusive");
    } else if ascending {
        assert!(start <= end_inclusive, "a positive sequence step needs start <= end_inclusive");
    } else {
        assert!(start >= end_inclusive, "a negative sequence step needs start >= end_inclusive");
    }
    let mut next = Some(start);
    std::iter::from_fn(move || {
        let current = next?;
        next = current
            .checked_step(step)
            .filter(|value| if ascending { *value <= end_inclusive && *value > current } else { *value >= end_inclusive && *value < current });
        Some(current)
    })
}

/// Returns `start`, `start + step` and so on without end, like
/// `Enumerable.InfiniteSequence` in .NET 10. It stops if the next value would overflow.
///
/// ```no_run
/// use linqrs::Linq;
///
/// assert_eq!(linqrs::infinite_sequence(0, 5).take(3).to_vec(), [0, 5, 10]);
/// ```
pub fn infinite_sequence<T: Number>(start: T, step: T) -> impl Iterator<Item = T> + Clone {
    std::iter::successors(Some(start), move |current: &T| current.checked_step(step))
}
