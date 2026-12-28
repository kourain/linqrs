//! The names of tables that may have a schema, as [`Entity::TABLE`](super::Entity::TABLE) has them: `sales.orders`. A dot
//! that belongs to a name is doubled there, so that `a..b` is the table `a.b`.

// Each feature needs some of them.
#![allow(dead_code)]

/// The position of the dot after the schema.
const fn separator(name: &str) -> Option<usize> {
    let bytes = name.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'.' {
            if index + 1 == bytes.len() || bytes[index + 1] != b'.' {
                return Some(index);
            }
            index += 1;
        }
        index += 1;
    }
    None
}

/// The schema of `name`, if it has one, and the table, as the database knows them.
pub(crate) fn split(name: &str) -> (Option<String>, String) {
    let plain = |part: &str| part.replace("..", ".");
    match separator(name) {
        Some(dot) => (Some(plain(&name[..dot])), plain(&name[dot + 1..])),
        None => (None, plain(name)),
    }
}

/// The table alone, as the database knows it.
pub(crate) fn bare(name: &str) -> String {
    split(name).1
}

pub(crate) fn qualified(schema: Option<&str>, table: &str) -> String {
    let table = table.replace('.', "..");
    schema.map_or(table.clone(), |schema| format!("{}.{table}", schema.replace('.', "..")))
}

/// Another thing of the schema of `table`, such as an index.
pub(crate) fn beside(table: &str, name: &str) -> String {
    qualified(split(table).0.as_deref(), name)
}

/// The schema that both tables have, with its dot, or nothing.
const fn shared<'a>(one: &'a str, other: &str) -> &'a [u8] {
    let (Some(end), Some(other_end)) = (separator(one), separator(other)) else {
        return &[];
    };
    let (bytes, others) = (one.as_bytes(), other.as_bytes());
    let mut index = 0;
    while index <= end {
        if end != other_end || bytes[index] != others[index] {
            return &[];
        }
        index += 1;
    }
    bytes.split_at(end + 1).0
}

/// The length of the name of the table between two others.
pub const fn length_between(one: &str, other: &str, table: &str) -> usize {
    shared(one, other).len() + table.len()
}

/// `table` in the schema that both others have, as Entity Framework names the table between two entities.
pub const fn between<const LENGTH: usize>(one: &str, other: &str, table: &str) -> [u8; LENGTH] {
    let (schema, table) = (shared(one, other), table.as_bytes());
    let mut name = [0; LENGTH];
    let mut index = 0;
    while index < LENGTH {
        name[index] = if index < schema.len() { schema[index] } else { table[index - schema.len()] };
        index += 1;
    }
    name
}

/// The name of the table between the entities `$one` and `$other`.
#[doc(hidden)]
#[macro_export]
macro_rules! __name_between {
    ($one:ty, $other:ty, $table:literal) => {{
        const ONE: &str = <$one as $crate::query::Entity>::TABLE;
        const OTHER: &str = <$other as $crate::query::Entity>::TABLE;
        const NAME: &[u8] = &$crate::query::macro_support::between::<{ $crate::query::macro_support::length_between(ONE, OTHER, $table) }>(ONE, OTHER, $table);
        match ::core::str::from_utf8(NAME) {
            ::core::result::Result::Ok(name) => name,
            ::core::result::Result::Err(_) => ::core::panic!(),
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_told_apart() {
        for (schema, table, name) in [(None, "orders", "orders"), (Some("sales"), "orders", "sales.orders"), (None, "a.b", "a..b"), (Some("a.b"), "c.d", "a..b.c..d"), (Some("a."), "b", "a...b"), (None, ".", ".."), (Some("bán"), "đơn", "bán.đơn")] {
            assert_eq!(qualified(schema, table), name);
            assert_eq!(split(name), (schema.map(str::to_owned), table.to_owned()), "{name}");
        }
        assert_eq!(beside("sales.orders", "IX_a.b"), "sales.IX_a..b");
        assert_eq!(beside("orders", "IX"), "IX");
    }

    #[test]
    fn a_table_between_has_the_schema_of_both() {
        for (one, other, expected) in [("a.x", "a.y", "a.t"), ("a.x", "b.y", "t"), ("a.x", "ab.y", "t"), ("x", "a.y", "t"), ("x", "y", "t"), ("a..x", "a..y", "t")] {
            assert_eq!(length_between(one, other, "t"), expected.len(), "{one} {other}");
            assert_eq!([between::<1>("x", "y", "t").as_slice(), &between::<3>("a.x", "a.y", "t")], [b"t".as_slice(), b"a.t"]);
        }
    }
}
