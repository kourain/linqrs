//! The place of a parameter in a query that is translated before its value is there.

#![cfg_attr(not(feature = "dbctx"), allow(dead_code))]

use super::{StoreType, Value};

const TEXT: &str = "\u{0}linqrs parameter ";
const STORES: [StoreType; 17] = [
    StoreType::Unknown,
    StoreType::Bool,
    StoreType::Int16,
    StoreType::Int32,
    StoreType::Int64,
    StoreType::Float32,
    StoreType::Float64,
    StoreType::Text,
    StoreType::Blob,
    StoreType::Date,
    StoreType::Time,
    StoreType::DateTime,
    StoreType::Instant,
    StoreType::Duration,
    StoreType::Uuid,
    StoreType::Decimal,
    StoreType::Json,
];

/// How the database gets the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Use {
    /// Beside an expression that holds this.
    Beside(StoreType),
    /// As a number of microseconds.
    Microseconds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark {
    pub(crate) index: usize,
    /// What the parameter holds.
    pub(crate) store: StoreType,
    pub(crate) used: Use,
}

impl Mark {
    pub(crate) fn new(index: usize, store: StoreType) -> Self {
        Mark { index, store, used: Use::Beside(StoreType::Unknown) }
    }

    pub(crate) fn to_value(self) -> Value {
        let number = |store| STORES.iter().position(|other| *other == store).unwrap_or(0);
        let used = match self.used {
            Use::Beside(store) => number(store),
            Use::Microseconds => STORES.len(),
        };
        Value::Text(format!("{TEXT}{} {} {used}", self.index, number(self.store)))
    }

    /// The mark that `value` is.
    pub(crate) fn of(value: &Value) -> Option<Self> {
        let Value::Text(text) = value else {
            return None;
        };
        let mut numbers = text.strip_prefix(TEXT)?.split(' ').map(|number| number.parse::<usize>().ok());
        let (index, store, used) = (numbers.next()??, numbers.next()??, numbers.next()??);
        let used = STORES.get(used).map_or(Use::Microseconds, |store| Use::Beside(*store));
        Some(Mark { index, store: *STORES.get(store)?, used })
    }

    /// Whether a mark is in `value` with something else around it.
    pub(crate) fn is_within(value: &Value) -> bool {
        matches!(value, Value::Text(text) if text.contains(TEXT)) && Self::of(value).is_none()
    }
}
