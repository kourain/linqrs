/// SQL syntax that differs between databases.
pub trait Dialect {
    fn quote_identifier(&self, name: &str) -> String;

    /// The placeholder for the parameter at `index`, counted from 1.
    fn placeholder(&self, index: usize) -> String;

    fn concat(&self, left: &str, right: &str) -> String {
        format!("{left} || {right}")
    }

    /// The clause that makes `\` escape `%` and `_` in a `LIKE` pattern.
    fn like_escape(&self) -> &'static str {
        " ESCAPE '\\'"
    }

    /// The function that counts the characters of a string.
    fn length_function(&self) -> &'static str {
        "LENGTH"
    }

    fn limit_offset(&self, limit: Option<u64>, offset: Option<u64>) -> String {
        match (limit, offset) {
            (Some(limit), Some(offset)) => format!(" LIMIT {limit} OFFSET {offset}"),
            (Some(limit), None) => format!(" LIMIT {limit}"),
            (None, Some(offset)) => format!(" OFFSET {offset}"),
            (None, None) => String::new(),
        }
    }
}

fn quote_with(name: &str, quote: char) -> String {
    let escaped = name.replace(quote, &format!("{quote}{quote}"));
    format!("{quote}{escaped}{quote}")
}

/// PostgreSQL: `"identifier"` and `$1` placeholders.
#[derive(Debug, Clone, Copy, Default)]
pub struct Postgres;

impl Dialect for Postgres {
    fn quote_identifier(&self, name: &str) -> String {
        quote_with(name, '"')
    }

    fn placeholder(&self, index: usize) -> String {
        format!("${index}")
    }
}

/// SQLite: `"identifier"` and `?` placeholders.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sqlite;

impl Dialect for Sqlite {
    fn quote_identifier(&self, name: &str) -> String {
        quote_with(name, '"')
    }

    fn placeholder(&self, _index: usize) -> String {
        "?".to_owned()
    }

    fn limit_offset(&self, limit: Option<u64>, offset: Option<u64>) -> String {
        match (limit, offset) {
            (None, Some(offset)) => format!(" LIMIT -1 OFFSET {offset}"),
            _ => Postgres.limit_offset(limit, offset),
        }
    }
}

/// MySQL and MariaDB: `` `identifier` `` and `?` placeholders.
#[derive(Debug, Clone, Copy, Default)]
pub struct MySql;

impl Dialect for MySql {
    fn quote_identifier(&self, name: &str) -> String {
        quote_with(name, '`')
    }

    fn placeholder(&self, _index: usize) -> String {
        "?".to_owned()
    }

    fn concat(&self, left: &str, right: &str) -> String {
        format!("CONCAT({left}, {right})")
    }

    fn like_escape(&self) -> &'static str {
        " ESCAPE '\\\\'"
    }

    fn length_function(&self) -> &'static str {
        "CHAR_LENGTH"
    }

    fn limit_offset(&self, limit: Option<u64>, offset: Option<u64>) -> String {
        match (limit, offset) {
            (None, Some(offset)) => format!(" LIMIT 18446744073709551615 OFFSET {offset}"),
            _ => Postgres.limit_offset(limit, offset),
        }
    }
}
