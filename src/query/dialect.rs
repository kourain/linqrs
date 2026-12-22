/// SQL syntax that differs between databases.
pub trait Dialect {
    /// Quotes a table or column name, doubling any quote character inside it.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.quote_identifier("order"), r#""order""#);
    /// assert_eq!(MySql.quote_identifier("a`b"), "`a``b`");
    /// ```
    fn quote_identifier(&self, name: &str) -> String;

    /// The placeholder for the parameter at `index`, counted from 1.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.placeholder(2), "$2");
    /// assert_eq!(Sqlite.placeholder(2), "?");
    /// ```
    fn placeholder(&self, index: usize) -> String;

    /// Concatenates two SQL string expressions: `||` by default, `CONCAT` on MySQL.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.concat("a", "b"), "a || b");
    /// assert_eq!(MySql.concat("a", "b"), "CONCAT(a, b)");
    /// ```
    fn concat(&self, left: &str, right: &str) -> String {
        format!("{left} || {right}")
    }

    /// The clause that makes `\` escape `%` and `_` in a `LIKE` pattern.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.like_escape(), r" ESCAPE '\'");
    /// assert_eq!(MySql.like_escape(), r" ESCAPE '\\'");
    /// ```
    fn like_escape(&self) -> &'static str {
        " ESCAPE '\\'"
    }

    /// The function that counts the characters of a string.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.length_function(), "LENGTH");
    /// assert_eq!(MySql.length_function(), "CHAR_LENGTH");
    /// ```
    fn length_function(&self) -> &'static str {
        "LENGTH"
    }

    /// The function that returns a random number.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.random_function(), "RANDOM");
    /// assert_eq!(MySql.random_function(), "RAND");
    /// ```
    fn random_function(&self) -> &'static str {
        "RANDOM"
    }

    /// Whether `INSERT ... RETURNING` reads back the columns of the inserted row, as
    /// PostgreSQL and SQLite 3.35 and later do. `save_changes` reads a generated key with it.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert!(Sqlite.supports_returning());
    /// assert!(!MySql.supports_returning());
    /// ```
    fn supports_returning(&self) -> bool {
        true
    }

    /// Whether the database has types for decimals and for times with an offset. SQLite has
    /// neither and stores both as text, so queries compare, sort and calculate them with
    /// functions that this crate defines on the connections it runs them on.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite};
    ///
    /// assert!(Postgres.has_decimals());
    /// assert!(!Sqlite.has_decimals());
    /// ```
    fn has_decimals(&self) -> bool {
        true
    }

    /// The `LIMIT` and `OFFSET` clauses, with a leading space, or an empty string.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.limit_offset(Some(10), Some(5)), " LIMIT 10 OFFSET 5");
    /// assert_eq!(Sqlite.limit_offset(None, Some(5)), " LIMIT -1 OFFSET 5");
    /// assert_eq!(Postgres.limit_offset(None, None), "");
    /// ```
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

    fn has_decimals(&self) -> bool {
        false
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

    fn random_function(&self) -> &'static str {
        "RAND"
    }

    fn supports_returning(&self) -> bool {
        false
    }

    fn limit_offset(&self, limit: Option<u64>, offset: Option<u64>) -> String {
        match (limit, offset) {
            (None, Some(offset)) => format!(" LIMIT 18446744073709551615 OFFSET {offset}"),
            _ => Postgres.limit_offset(limit, offset),
        }
    }
}
