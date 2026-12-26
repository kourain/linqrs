/// A value bound to a query parameter.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// SQL `NULL`, from `None`.
    Null,
    /// A boolean, from `bool`. MySQL and SQLite store it as the integer `1` or `0`.
    Bool(bool),
    /// An integer, from any Rust integer type up to 64 bits. A `u64` or `usize` above
    /// `i64::MAX` panics when it is converted.
    Int(i64),
    /// A floating-point number, from `f32` or `f64`.
    Float(f64),
    /// A string, from `String` or `&str`.
    Text(String),
    /// Binary data, from `Vec<u8>` or `&[u8]`.
    Blob(Vec<u8>),
}

/// How the values of a Rust type compare in a query, for a database that stores them as text.
/// SQLite has no type for decimals and for times with an offset: queries on it compare, sort and
/// calculate them with functions that this crate defines on the connection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValueKind {
    /// As the database compares the stored value.
    #[default]
    Plain,
    /// As decimal numbers: `rust_decimal::Decimal`.
    Decimal,
    /// As points in time, whatever their offsets: `time::OffsetDateTime`.
    Instant,
    /// As lengths of time: `time::Duration`.
    Duration,
}

/// Rust values that can be bound as a parameter of SQL type `T`.
///
/// Values captured by a query closure are converted with this trait, so they reach the
/// database as parameters and never as SQL text. `#[derive(DbEnum)]` implements it for an enum.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a value for a column of type `{T}`",
    note = "an enum is one with `#[derive(DbEnum)]`, and a type of your own when it implements `SqlValue`",
    note = "a field of an entity that holds a related entity is no column: mark it with `#[entity(navigation)]`",
    note = "a set of flags is compared with a set: `BitFlags::from(flag)`"
)]
pub trait SqlValue<T> {
    /// Converts `self` into the value bound to the parameter.
    ///
    /// ```no_run
    /// use linqrs::query::{SqlValue, Value};
    ///
    /// assert_eq!(7i32.to_value(), Value::Int(7));
    /// assert_eq!(Some("a").to_value(), Value::Text("a".into()));
    /// assert_eq!(None::<f64>.to_value(), Value::Null);
    /// ```
    fn to_value(&self) -> Value;
}

macro_rules! impl_int {
    ($($ty:ty),*) => {
        $(
            impl SqlValue<$ty> for $ty {
                fn to_value(&self) -> Value {
                    Value::Int(i64::from(*self))
                }
            }
        )*
    };
}

impl_int!(i8, i16, i32, i64, u8, u16, u32);

macro_rules! impl_wide_int {
    ($($ty:ty),*) => {
        $(
            impl SqlValue<$ty> for $ty {
                fn to_value(&self) -> Value {
                    Value::Int(i64::try_from(*self).expect(concat!(stringify!($ty), " parameter exceeds i64::MAX")))
                }
            }
        )*
    };
}

impl_wide_int!(u64, usize);

impl SqlValue<f32> for f32 {
    fn to_value(&self) -> Value {
        Value::Float(f64::from(*self))
    }
}

impl SqlValue<f64> for f64 {
    fn to_value(&self) -> Value {
        Value::Float(*self)
    }
}

impl SqlValue<bool> for bool {
    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }
}

impl SqlValue<String> for String {
    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }
}

impl SqlValue<String> for str {
    fn to_value(&self) -> Value {
        Value::Text(self.to_owned())
    }
}

impl SqlValue<Vec<u8>> for Vec<u8> {
    fn to_value(&self) -> Value {
        Value::Blob(self.clone())
    }
}

impl SqlValue<Vec<u8>> for [u8] {
    fn to_value(&self) -> Value {
        Value::Blob(self.to_vec())
    }
}

impl<T, V: SqlValue<T>> SqlValue<Option<T>> for Option<V> {
    fn to_value(&self) -> Value {
        match self {
            Some(value) => value.to_value(),
            None => Value::Null,
        }
    }
}

impl<T, V: SqlValue<T> + ?Sized> SqlValue<T> for &V {
    fn to_value(&self) -> Value {
        (**self).to_value()
    }
}

/// A value that keys a map: equal and hashed as it reads, with floats compared by their bits so
/// that every value hashes.
#[derive(Debug, Clone)]
pub(crate) struct ValueKey(pub(crate) Value);

/// Whether two values are the same, also when both are `NaN`.
pub(crate) fn is_same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Float(left), Value::Float(right)) => left.to_bits() == right.to_bits(),
        (left, right) => left == right,
    }
}

/// Whether a value is the one that its type begins with.
pub(crate) fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) | Value::Int(0) => true,
        Value::Float(number) => *number == 0.0,
        Value::Text(text) => text.is_empty(),
        Value::Blob(bytes) => bytes.is_empty(),
        Value::Bool(true) | Value::Int(_) => false,
    }
}

impl PartialEq for ValueKey {
    fn eq(&self, other: &Self) -> bool {
        is_same(&self.0, &other.0)
    }
}

impl Eq for ValueKey {}

impl std::hash::Hash for ValueKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        match &self.0 {
            Value::Null => 0u8.hash(state),
            Value::Bool(flag) => (1u8, flag).hash(state),
            Value::Int(number) => (2u8, number).hash(state),
            Value::Float(number) => (3u8, number.to_bits()).hash(state),
            Value::Text(text) => (4u8, text).hash(state),
            Value::Blob(bytes) => (5u8, bytes).hash(state),
        }
    }
}
