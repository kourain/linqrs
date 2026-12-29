use std::fmt;

/// What the operators return that throw in .NET LINQ: the value, or the [`LinqError`] that
/// says why there is none.
pub type LinqResult<T> = Result<T, LinqError>;

/// Failures of the operators that throw `InvalidOperationException`,
/// `ArgumentOutOfRangeException` or `ArgumentException` in .NET LINQ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum LinqError {
    /// The sequence has no elements.
    NoElements,
    /// The sequence has more than one element.
    MoreThanOneElement,
    /// The sequence has no element at the index.
    IndexOutOfRange,
    /// Two elements produced the same dictionary key.
    DuplicateKey,
}

impl fmt::Display for LinqError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LinqError::NoElements => "sequence contains no elements",
            LinqError::MoreThanOneElement => "sequence contains more than one element",
            LinqError::IndexOutOfRange => "index was out of range of the sequence",
            LinqError::DuplicateKey => "an element with the same key has already been added",
        })
    }
}

impl std::error::Error for LinqError {}
