use super::{DateMath, DatePart, NumberType, ValueKind};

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

    /// Joins two SQL string expressions, as `+` between texts does: `||` by default, `CONCAT` on MySQL.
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

    /// Whether `LIKE` ignores the case of letters where `=` does not, as on SQLite. `contains` then
    /// looks for the text with [`position_function`](Self::position_function), as Entity Framework
    /// does there. `starts_with` and `ends_with` of a value stay a `LIKE`, as they are one in Entity
    /// Framework.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite};
    ///
    /// assert!(Sqlite.like_ignores_case());
    /// assert!(!Postgres.like_ignores_case());
    /// ```
    fn like_ignores_case(&self) -> bool {
        false
    }

    /// The function that returns where its second argument is in the first, a string, counted from 1,
    /// or 0 when it is not there. `contains` uses it to look for a column or another expression, in
    /// which `LIKE` would take `%` and `_` for wildcards.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!((Sqlite.position_function(), MySql.position_function()), ("INSTR", "INSTR"));
    /// assert_eq!(Postgres.position_function(), "STRPOS");
    /// ```
    fn position_function(&self) -> &'static str {
        "INSTR"
    }

    /// The SQL expression `operand`, a number of type `from`, as a number of type `to`, or
    /// `None` when the database has one type for both. A fraction is cut off, as `as` does in
    /// Rust, where the database would round it.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, NumberType, Postgres, Sqlite};
    ///
    /// assert_eq!(Postgres.cast("a", NumberType::Integer, NumberType::Double).unwrap(), "CAST(a AS DOUBLE PRECISION)");
    /// assert_eq!(Postgres.cast("a", NumberType::Double, NumberType::BigInt).unwrap(), "CAST(TRUNC(a) AS BIGINT)");
    /// assert_eq!(MySql.cast("a", NumberType::Integer, NumberType::Double).unwrap(), "CAST(a AS DOUBLE)");
    /// assert_eq!(Sqlite.cast("a", NumberType::Integer, NumberType::BigInt), None);
    /// ```
    fn cast(&self, operand: &str, from: NumberType, to: NumberType) -> Option<String> {
        let name = match to {
            NumberType::SmallInt => "SMALLINT",
            NumberType::Integer => "INTEGER",
            NumberType::BigInt => "BIGINT",
            NumberType::Real => "REAL",
            NumberType::Double => "DOUBLE PRECISION",
            NumberType::Decimal => "DECIMAL",
        };
        match (from.is_integer(), to.is_integer()) {
            _ if from == to => None,
            (false, true) => Some(format!("CAST(TRUNC({operand}) AS {name})")),
            _ => Some(format!("CAST({operand} AS {name})")),
        }
    }

    /// The SQL expression for a part of `operand`, a date, a time or both, whose values are of `kind`:
    /// [`ValueKind::Instant`] for a time with an offset. SQLite stores these as text. For what its own
    /// functions round or do not read, queries use functions that this crate defines on the connection.
    ///
    /// ```no_run
    /// use linqrs::query::{DatePart, Dialect, MySql, Postgres, Sqlite, ValueKind};
    ///
    /// assert_eq!(Postgres.date_part(DatePart::Year, "a", ValueKind::Plain), "CAST(EXTRACT(YEAR FROM a) AS INTEGER)");
    /// assert_eq!(MySql.date_part(DatePart::Ordinal, "a", ValueKind::Plain), "DAYOFYEAR(a)");
    /// assert_eq!(Sqlite.date_part(DatePart::Year, "a", ValueKind::Plain), "CAST(strftime('%Y', a) AS INTEGER)");
    /// ```
    fn date_part(&self, part: DatePart, operand: &str, kind: ValueKind) -> String {
        let _ = kind;
        let integer = |field: &str| format!("CAST(EXTRACT({field} FROM {operand}) AS INTEGER)");
        // The seconds count too in these.
        let fraction = || format!("{} % 1000000", integer("MICROSECONDS"));
        match part {
            DatePart::Year => integer("YEAR"),
            DatePart::Month => integer("MONTH"),
            DatePart::Day => integer("DAY"),
            DatePart::Ordinal => integer("DOY"),
            DatePart::Weekday => integer("DOW"),
            DatePart::Hour => integer("HOUR"),
            DatePart::Minute => integer("MINUTE"),
            // A cast rounds a fraction.
            DatePart::Second => format!("CAST(TRUNC(EXTRACT(SECOND FROM {operand})) AS INTEGER)"),
            DatePart::Millisecond => format!("({} / 1000)", fraction()),
            DatePart::Microsecond => format!("({})", fraction()),
            DatePart::Nanosecond => format!("({} * 1000)", fraction()),
            DatePart::Date => format!("CAST({operand} AS DATE)"),
            DatePart::Time => format!("CAST({operand} AS TIME)"),
        }
    }

    /// The SQL expression that calculates with dates, times and durations, or `None` when this crate does not
    /// calculate with them on the database: a query that does then panics when it becomes SQL. That is so for
    /// PostgreSQL and MySQL. On SQLite, it is a function that this crate defines on the connection.
    ///
    /// ```no_run
    /// use linqrs::query::{DateMath, Dialect, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.date_math(DateMath::After, &["a", "b"]).unwrap(), "linqrs_date_add(a, b)");
    /// assert_eq!(Postgres.date_math(DateMath::After, &["a", "b"]), None);
    /// ```
    fn date_math(&self, math: DateMath, operands: &[&str]) -> Option<String> {
        let _ = (math, operands);
        None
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

    /// Whether an `UPDATE` reads all that it needs before it changes the first row, as the SQL
    /// standard says. On SQLite, a subquery in `SET` that reads the same table sees the rows that the
    /// statement has already changed, so `execute_update` reads the values first, with
    /// `UPDATE ... FROM`.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite};
    ///
    /// assert!(Postgres.reads_before_update());
    /// assert!(!Sqlite.reads_before_update());
    /// ```
    fn reads_before_update(&self) -> bool {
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

    fn position_function(&self) -> &'static str {
        "STRPOS"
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

    fn like_ignores_case(&self) -> bool {
        true
    }

    fn has_decimals(&self) -> bool {
        false
    }

    fn reads_before_update(&self) -> bool {
        false
    }

    fn date_part(&self, part: DatePart, operand: &str, kind: ValueKind) -> String {
        // SQLite reads a time with an offset as the moment in UTC.
        let local = if kind == ValueKind::Instant { format!("linqrs_local({operand})") } else { operand.to_owned() };
        let number = |format: &str| format!("CAST(strftime('{format}', {local}) AS INTEGER)");
        match part {
            DatePart::Year => number("%Y"),
            DatePart::Month => number("%m"),
            DatePart::Day => number("%d"),
            DatePart::Ordinal => number("%j"),
            DatePart::Weekday => number("%w"),
            DatePart::Hour => number("%H"),
            DatePart::Minute => number("%M"),
            DatePart::Second => number("%S"),
            // `%f` rounds to milliseconds.
            DatePart::Millisecond => format!("(linqrs_nanosecond({operand}) / 1000000)"),
            DatePart::Microsecond => format!("(linqrs_nanosecond({operand}) / 1000)"),
            DatePart::Nanosecond => format!("linqrs_nanosecond({operand})"),
            DatePart::Date => format!("date({local})"),
            DatePart::Time => format!("linqrs_time({operand})"),
        }
    }

    fn date_math(&self, math: DateMath, operands: &[&str]) -> Option<String> {
        let call = |function: &str| format!("{function}({})", operands.join(", "));
        Some(match (math, operands) {
            (DateMath::After, _) => call("linqrs_date_add"),
            (DateMath::Before, _) => call("linqrs_date_sub"),
            (DateMath::Between, _) => call("linqrs_date_diff"),
            (DateMath::AddMonths, _) => call("linqrs_add_months"),
            (DateMath::AddDurations, [left, right]) => format!("linqrs_duration(linqrs_ticks({left}) + linqrs_ticks({right}))"),
            (DateMath::SubtractDurations, [left, right]) => format!("linqrs_duration(linqrs_ticks({left}) - linqrs_ticks({right}))"),
            (DateMath::Of(unit), [number]) => format!("linqrs_duration(({number}) * {})", unit.ticks()),
            (DateMath::Whole(unit), _) => format!("({} / {})", call("linqrs_ticks"), unit.ticks()),
            (DateMath::Seconds, _) => format!("({} / 10000000.0)", call("linqrs_ticks")),
            _ => return None,
        })
    }

    fn cast(&self, operand: &str, from: NumberType, to: NumberType) -> Option<String> {
        match (from.is_integer(), to.is_integer()) {
            _ if from == to => None,
            (true, true) => None,
            (false, false) if from != NumberType::Decimal => None,
            (_, true) => Some(format!("CAST({operand} AS INTEGER)")),
            (_, false) => Some(format!("CAST({operand} AS REAL)")),
        }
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

    fn cast(&self, operand: &str, from: NumberType, to: NumberType) -> Option<String> {
        match (from.is_integer(), to) {
            _ if from == to || (from.is_integer() && to.is_integer()) => None,
            (_, NumberType::Real) => Some(format!("CAST({operand} AS FLOAT)")),
            (_, NumberType::Double) => Some(format!("CAST({operand} AS DOUBLE)")),
            // The scale of a `decimal` in Entity Framework's provider.
            (_, NumberType::Decimal) => Some(format!("CAST({operand} AS DECIMAL(65, 30))")),
            _ => Some(format!("CAST(TRUNCATE({operand}, 0) AS SIGNED)")),
        }
    }

    fn date_part(&self, part: DatePart, operand: &str, _kind: ValueKind) -> String {
        let call = |function: &str| format!("{function}({operand})");
        match part {
            DatePart::Year => call("YEAR"),
            DatePart::Month => call("MONTH"),
            DatePart::Day => call("DAYOFMONTH"),
            DatePart::Ordinal => call("DAYOFYEAR"),
            DatePart::Weekday => format!("(DAYOFWEEK({operand}) - 1)"),
            DatePart::Hour => call("HOUR"),
            DatePart::Minute => call("MINUTE"),
            DatePart::Second => call("SECOND"),
            DatePart::Millisecond => format!("(MICROSECOND({operand}) DIV 1000)"),
            DatePart::Microsecond => call("MICROSECOND"),
            DatePart::Nanosecond => format!("(MICROSECOND({operand}) * 1000)"),
            DatePart::Date => call("DATE"),
            DatePart::Time => call("TIME"),
        }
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
