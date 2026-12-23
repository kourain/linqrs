//! Temporary keys. The database generates the key of a row when a save adds it, but entities that
//! are added with it may have to refer to it before. So a number stands for the key until then, as
//! Entity Framework gives such a key a temporary value.

// Only the database drivers use the parts that save.
#![cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), allow(dead_code))]

use std::sync::atomic::{AtomicI64, Ordering};

use super::entity::first_temporary_key;
use super::{EntityValues, ForeignKey, QueryError, Value};

/// The first numbers for each type of key that has temporary ones.
const FIRST: [i64; 4] = [
    first_temporary_key(64, true),
    first_temporary_key(64, false),
    first_temporary_key(32, true),
    first_temporary_key(32, false),
];

/// How many numbers of 32 bits there are. Then they start again at the first one.
const MOST: i64 = 1 << 30;

/// How many numbers the process has given. They are not counted for each context, so that none takes
/// the temporary key of another one for its own.
static GIVEN: AtomicI64 = AtomicI64::new(0);

/// Whether `number` is the first temporary key of a type, as `EntityValues::TEMPORARY_KEY` is.
pub(crate) const fn is_first(number: i64) -> bool {
    number == FIRST[0] || number == FIRST[1] || number == FIRST[2] || number == FIRST[3]
}

/// Whether `number` is one of 32 bits.
fn is_short(number: i64) -> bool {
    (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&number)
}

/// The next temporary key of an entity, whose first one is `first`. An entity without them gets one
/// too, which the context keeps to itself.
pub(crate) fn next(first: i64) -> i64 {
    let first = if is_first(first) { first } else { FIRST[0] };
    let given = GIVEN.fetch_add(1, Ordering::Relaxed);
    let distance = if is_short(first) { given % MOST } else { given };
    if first < 0 { first + distance } else { first - distance }
}

/// Whether the process may have given `number` as a temporary key.
fn is_given(number: i64) -> bool {
    let given = GIVEN.load(Ordering::Relaxed);
    FIRST.iter().any(|&first| {
        let distance = if first < 0 { number.wrapping_sub(first) } else { first.wrapping_sub(number) };
        let most = if is_short(first) { given.min(MOST) } else { given };
        (0..most).contains(&distance)
    })
}

/// A number in a change that may be the temporary key of an added row.
#[derive(Debug, Clone)]
pub(crate) struct Reference {
    /// The position of the column that has it, and its name.
    pub(crate) position: usize,
    pub(crate) column: &'static str,
    pub(crate) number: i64,
    /// Whether the change writes the number or finds its row by it, so that it needs the real key.
    /// Any other number only ties it to a row, such as the one to which its row referred before.
    pub(crate) is_needed: bool,
    /// The tables whose generated keys the column can have.
    tables: Vec<&'static str>,
    /// The table of the row that has the key, when the column cannot have it.
    key_of: Option<&'static str>,
}

impl Reference {
    /// The numbers among `values`, those of the columns of `E`, that may be temporary keys. The
    /// change needs the real ones in the columns at the positions that `is_needed` accepts.
    pub(crate) fn among<E: EntityValues>(values: &[Value], is_needed: impl Fn(usize) -> bool) -> Vec<Self> {
        let mut found = Vec::new();
        for (position, value) in values.iter().enumerate() {
            if let Value::Int(number) = *value
                && is_given(number)
            {
                found.push(Reference {
                    position,
                    column: E::COLUMNS[position],
                    number,
                    is_needed: is_needed(position),
                    tables: tables_of::<E>(position),
                    key_of: None,
                });
            }
        }
        found
    }

    /// Whether the column can have the generated key of a row of `table`: it is that key, or a
    /// foreign key that leads to it.
    pub(crate) fn can_have_key_of(&self, table: &str) -> bool {
        self.tables.contains(&table)
    }

    /// Whether the number is a temporary key for sure, also when the context does not know its row:
    /// one of 64 bits, since no other value comes near them, or one in a column for generated keys.
    /// Any other column may have a number of 32 bits by chance.
    pub(crate) fn is_certain(&self) -> bool {
        !is_short(self.number) || !self.tables.is_empty()
    }

    /// Records that a row of `table` has the key, but that the column cannot.
    pub(crate) fn misplaced(&mut self, table: &'static str) {
        self.key_of = Some(table);
    }

    /// Why a change of `table` with this temporary key cannot be saved.
    pub(crate) fn error(&self, table: &'static str) -> QueryError {
        QueryError::TemporaryKey {
            table,
            column: self.column,
            key_of: self.key_of,
        }
    }
}

/// The tables whose generated keys the column of `E` at `position` can have: its own one when it is
/// the generated key, and those to which its foreign keys lead, also over keys that are foreign keys
/// themselves.
fn tables_of<E: EntityValues>(position: usize) -> Vec<&'static str> {
    struct Column {
        table: &'static str,
        generated: &'static [usize],
        foreign_keys: &'static [ForeignKey],
        position: usize,
    }

    let mut columns = vec![Column {
        table: E::TABLE,
        generated: E::GENERATED,
        foreign_keys: E::FOREIGN_KEYS,
        position,
    }];
    let mut next = 0;
    while next < columns.len() {
        let Column { foreign_keys, position, .. } = columns[next];
        for key in foreign_keys {
            let principal = &key.principal;
            for (_, &position) in key.columns.iter().zip(principal.key).filter(|(column, _)| **column == position) {
                // Two entities may refer to each other.
                if !columns.iter().any(|column| (column.table, column.position) == (principal.table, position)) {
                    columns.push(Column {
                        table: principal.table,
                        generated: principal.generated,
                        foreign_keys: (principal.foreign_keys)(),
                        position,
                    });
                }
            }
        }
        next += 1;
    }
    columns.iter().filter(|column| column.generated.contains(&column.position)).map(|column| column.table).collect()
}
