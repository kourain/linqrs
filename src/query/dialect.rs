use super::stored_times::{DAY, date_time_text, parse_date_time, parse_interval};
use super::{DateMath, DatePart, DurationUnit, Function, JsonFunction, LikeKind, NumberType, StoreType, Value, ValueKind};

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

    /// Whether a database has schemas for its tables. If not, the names of tables are written without theirs.
    fn has_schemas(&self) -> bool {
        true
    }

    /// Quotes the name of a table as [`Entity::TABLE`](super::Entity::TABLE) has it, with its schema.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite, SqlServer};
    ///
    /// assert_eq!(Postgres.quote_table("sales.orders"), r#""sales"."orders""#);
    /// assert_eq!(SqlServer.quote_table("orders"), "[orders]");
    /// assert_eq!(Sqlite.quote_table("sales.orders"), r#""orders""#);
    /// ```
    fn quote_table(&self, table: &str) -> String {
        let (schema, name) = super::table_name::split(table);
        match schema.filter(|_| self.has_schemas()) {
            Some(schema) => format!("{}.{}", self.quote_identifier(&schema), self.quote_identifier(&name)),
            None => self.quote_identifier(&name),
        }
    }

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
        date_part(part, operand)
    }

    /// The SQL expression that calculates with dates, times and durations, or `None` when this crate does not
    /// calculate with them on the database: a query that does then panics when it becomes SQL.
    /// On SQLite, it is a function that this crate defines on the connection. `of` tells what the date or time
    /// is: a [`StoreType::Date`], [`Time`](StoreType::Time), [`DateTime`](StoreType::DateTime) or
    /// [`Instant`](StoreType::Instant), or a [`Duration`](StoreType::Duration) where there is only one.
    ///
    /// ```no_run
    /// use linqrs::query::{DateMath, Dialect, MySql, Postgres, Sqlite, StoreType};
    ///
    /// assert_eq!(Sqlite.date_math(DateMath::After, &["a", "b"], StoreType::DateTime).unwrap(), "linqrs_date_add(a, b)");
    /// assert_eq!(Postgres.date_math(DateMath::After, &["a", "b"], StoreType::DateTime).unwrap(), "(a + b)");
    /// assert_eq!(MySql.date_math(DateMath::After, &["a", "b"], StoreType::DateTime).unwrap(), "DATE_ADD(a, INTERVAL b MICROSECOND)");
    /// ```
    fn date_math(&self, math: DateMath, operands: &[&str], of: StoreType) -> Option<String> {
        let _ = (math, operands, of);
        None
    }

    /// The rows of the elements of the JSON list `list` for `FROM`, without a name of its own, or `None` when the database
    /// has none. Each element is a document in the only column `value`, which is quoted.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Sqlite};
    ///
    /// assert_eq!(Sqlite.json_elements("a", "\"value\"").unwrap(), "JSON_EACH(a)");
    /// ```
    fn json_elements(&self, list: &str, value: &str) -> Option<String> {
        let _ = (list, value);
        None
    }

    /// Whether a comparison is a value, which a column can hold. SQL Server has only the numbers 1 and 0 of the type `BIT`, so
    /// that a condition becomes a `CASE` where a value is needed, and a value is compared with 1 where a condition is.
    fn has_booleans(&self) -> bool {
        true
    }

    /// Whether a query in the `FROM` of another one needs a name for each of its columns and has no order of its own.
    fn has_strict_subqueries(&self) -> bool {
        false
    }

    /// Whether `(a, b) IN (SELECT ...)` compares several columns.
    fn compares_tuples(&self) -> bool {
        true
    }

    /// Whether the type of a parameter that is `NULL` fits every column. If not, the statement says `NULL`.
    fn binds_null(&self) -> bool {
        true
    }

    /// Whether what a change returns stands before its rows, as `OUTPUT INSERTED."id"`, and not after them as `RETURNING "id"`.
    fn returns_before_rows(&self) -> bool {
        false
    }

    /// The `INSERT` of a row into `table`, whose key the program has chosen although the database generates it.
    fn with_chosen_key(&self, table: &str, insert: String) -> String {
        let _ = table;
        insert
    }

    /// What comes after `SELECT` for the first `limit` rows, with a space at its end, or `None` for a database that has only
    /// [`limit_offset`](Self::limit_offset).
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, SqlServer};
    ///
    /// assert_eq!((SqlServer.top(5).as_deref(), Postgres.top(5)), (Some("TOP(5) "), None));
    /// ```
    fn top(&self, limit: u64) -> Option<String> {
        let _ = limit;
        None
    }

    /// The number of characters in `text`.
    fn length(&self, text: &str) -> String {
        format!("{}({text})", self.length_function())
    }

    /// The position of `part` in `text`, from 1 on, or 0.
    fn position(&self, text: &str, part: &str) -> String {
        format!("{}({text}, {part})", self.position_function())
    }

    /// The condition that `part` is in `text`.
    fn contains(&self, text: &str, part: &str) -> String {
        format!("{} > 0", self.position(text, part))
    }

    /// The pattern of `LIKE` for `text` at the place that `kind` tells, whose wildcards [`like_escape`](Self::like_escape)
    /// takes for letters.
    fn like_pattern(&self, kind: LikeKind, text: &str) -> String {
        kind.pattern(text)
    }

    /// The remainder of `left / right` with the sign of `left`, when the operator `%` does not calculate it for `of`.
    fn remainder(&self, left: &str, right: &str, of: StoreType) -> Option<String> {
        let _ = (left, right, of);
        None
    }

    /// The same as [`typed_placeholder`](Self::typed_placeholder) for a `value` that is known.
    fn typed_value(&self, placeholder: &str, value: &Value, of: StoreType) -> String {
        let _ = value;
        self.typed_placeholder(placeholder, of)
    }

    /// What comes after `SELECT` in a subquery that reads the elements of a list, also in one of its own, with a space at
    /// its end. MySQL needs a hint there, and otherwise finds none.
    fn hint_for_elements(&self) -> &'static str {
        ""
    }

    /// The JSON `document` of a column with other `parts`, each a path as a literal text and a document, when it has all of
    /// them already, and otherwise the document `whole`: what `update` writes when a part of a document has changed. The
    /// parts and `whole` are texts, and come in this order. `None` makes `update` write the document as a whole.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Sqlite};
    ///
    /// let sql = Sqlite.json_with_parts("a", &[("'$.b'", "?")], "?").unwrap();
    /// assert_eq!(sql, "CASE WHEN JSON_TYPE(a, '$.b') IS NOT NULL THEN JSON_SET(a, '$.b', JSON(?)) ELSE ? END");
    /// ```
    fn json_with_parts(&self, document: &str, parts: &[(&str, &str)], whole: &str) -> Option<String> {
        let _ = (document, parts, whole);
        None
    }

    /// The SQL expression that asks a JSON document, the first of the `operands`, or `None` when the database cannot. The
    /// second one is an element as a document, or a path as a literal text. The answer is `of`.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, JsonFunction, MySql, Postgres, Sqlite, StoreType};
    ///
    /// assert_eq!(Sqlite.json(JsonFunction::Length, &["a"], StoreType::Int32).unwrap(), "JSON_ARRAY_LENGTH(a)");
    /// assert_eq!(Postgres.json(JsonFunction::Contains, &["a", "$1"], StoreType::Bool).unwrap(), "(a @> CAST($1 AS JSONB))");
    /// assert_eq!(MySql.json(JsonFunction::Contains, &["a", "?"], StoreType::Bool).unwrap(), "JSON_CONTAINS(a, ?)");
    /// ```
    fn json(&self, function: JsonFunction, operands: &[&str], of: StoreType) -> Option<String> {
        let _ = (function, operands, of);
        None
    }

    /// The sum of `argument`, whose values are `of`. PostgreSQL adds up a `bigint` as `numeric`, which becomes a `bigint`
    /// again, as in Entity Framework.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite, StoreType};
    ///
    /// assert_eq!(Sqlite.sum("a", StoreType::Int64), "SUM(a)");
    /// assert_eq!(Postgres.sum("a", StoreType::Int64), "CAST(SUM(a) AS BIGINT)");
    /// ```
    fn sum(&self, argument: &str, of: StoreType) -> String {
        let _ = of;
        format!("SUM({argument})")
    }

    /// The SQL of a function whose name or result differs from that of most databases, or `None`. The result is `of`.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Function, MySql, Postgres, Sqlite, StoreType};
    ///
    /// assert_eq!(Sqlite.function(Function::Least, &["a", "b"], StoreType::Int32).unwrap(), "MIN(a, b)");
    /// assert_eq!(MySql.function(Function::Truncate, &["a"], StoreType::Float64).unwrap(), "TRUNCATE(a, 0)");
    /// assert_eq!(Postgres.function(Function::Least, &["a", "b"], StoreType::Int32), None);
    /// ```
    fn function(&self, function: Function, operands: &[&str], of: StoreType) -> Option<String> {
        let _ = (function, operands, of);
        None
    }

    /// The texts of a group in one, with `separator` between them.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.join_text("a", "?"), "GROUP_CONCAT(a, ?)");
    /// assert_eq!(Postgres.join_text("a", "$1"), "STRING_AGG(a, $1)");
    /// assert_eq!(MySql.join_text("a", "0x2c"), "GROUP_CONCAT(a SEPARATOR 0x2c)");
    /// ```
    fn join_text(&self, text: &str, separator: &str) -> String {
        format!("STRING_AGG({text}, {separator})")
    }

    /// The average of `argument` as a `double`.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.average("a"), "AVG(a)");
    /// assert_eq!(Postgres.average("a"), "CAST(AVG(a) AS DOUBLE PRECISION)");
    /// ```
    fn average(&self, argument: &str) -> String {
        format!("AVG({argument})")
    }

    /// The part of `text` from the character at `start`, counted from 1.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres, Sqlite};
    ///
    /// assert_eq!(Sqlite.substring("a", "1", "2"), "SUBSTR(a, 1, 2)");
    /// assert_eq!(Postgres.substring("a", "1", "2"), "SUBSTR(a, CAST(1 AS INTEGER), CAST(2 AS INTEGER))");
    /// ```
    fn substring(&self, text: &str, start: &str, length: &str) -> String {
        format!("SUBSTR({text}, {start}, {length})")
    }

    /// The parameter for `value`, which goes with a column or expression that holds `of`. MySQL does not know what a
    /// parameter is, and reads durations and times with an offset from other texts than SQLite.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, StoreType, Value};
    ///
    /// let day = Value::Text("1.02:00:00".into());
    /// assert_eq!(MySql.parameter(day, StoreType::Duration), Value::Text("26:00:00".into()));
    /// ```
    fn parameter(&self, value: Value, of: StoreType) -> Value {
        let _ = of;
        value
    }

    /// The SQL of a parameter with a value that holds `of`, where nothing beside it tells its type: between two others, or
    /// where the type of the whole expression depends on it.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres, StoreType};
    ///
    /// assert_eq!(MySql.typed_placeholder("?", StoreType::Decimal), "CAST(? AS DECIMAL(65, 30))");
    /// assert_eq!(Postgres.typed_placeholder("$1", StoreType::Decimal), "$1");
    /// ```
    fn typed_placeholder(&self, placeholder: &str, of: StoreType) -> String {
        let _ = of;
        placeholder.to_owned()
    }

    /// The SQL of `value` where the database takes two parameters with the same value for different ones, in `GROUP BY` and
    /// in what repeats it. `None` where it does not matter or where a parameter has a number.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Sqlite, Value};
    ///
    /// assert_eq!(MySql.literal(&Value::Int(5)), Some("5".into()));
    /// assert_eq!(Sqlite.literal(&Value::Int(5)), None);
    /// ```
    fn literal(&self, value: &Value) -> Option<String> {
        let _ = value;
        None
    }

    /// The number of microseconds in `operand`, a column with a duration, for a database that calculates with such numbers.
    /// The functions of [`date_math`](Self::date_math) then take and return them.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, Postgres};
    ///
    /// assert_eq!(Postgres.microseconds("a"), None);
    /// ```
    fn microseconds(&self, operand: &str) -> Option<String> {
        let _ = operand;
        None
    }

    /// The value for a column with a duration from a number of [`microseconds`](Self::microseconds).
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql};
    ///
    /// assert_eq!(MySql.duration("a"), "SEC_TO_TIME((a) * 0.000001)");
    /// ```
    fn duration(&self, microseconds: &str) -> String {
        microseconds.to_owned()
    }

    /// The operator that divides two integers and cuts the fraction off.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres};
    ///
    /// assert_eq!((Postgres.integer_division(), MySql.integer_division()), ("/", "DIV"));
    /// ```
    fn integer_division(&self) -> &'static str {
        "/"
    }

    /// Whether a subquery of an `UPDATE` or `DELETE` can read the table that the statement changes, and one in `IN` can have
    /// a `LIMIT`. Where it cannot, the rows are read in a subquery of the subquery first.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres};
    ///
    /// assert!(Postgres.reads_changed_table());
    /// assert!(!MySql.reads_changed_table());
    /// ```
    fn reads_changed_table(&self) -> bool {
        true
    }

    /// What stands after the name of the table in an `INSERT` of a row that is all defaults.
    ///
    /// ```no_run
    /// use linqrs::query::{Dialect, MySql, Postgres};
    ///
    /// assert_eq!((Postgres.default_values(), MySql.default_values()), ("DEFAULT VALUES", "() VALUES ()"));
    /// ```
    fn default_values(&self) -> &'static str {
        "DEFAULT VALUES"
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
    /// statement has already changed, and MySQL reads a column that it has set before in the same row. So
    /// `execute_update` reads the values first there, in a subquery beside the table.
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A part of a date or time in standard SQL.
fn date_part(part: DatePart, operand: &str) -> String {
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

fn quote_with(name: &str, quote: char) -> String {
    let escaped = name.replace(quote, &format!("{quote}{quote}"));
    format!("{quote}{escaped}{quote}")
}

/// PostgreSQL: `"identifier"` and `$1` placeholders.
#[derive(Debug, Clone, Copy, Default)]
pub struct Postgres;

/// The value that a document is on PostgreSQL.
fn value_of(document: &str, of: StoreType) -> String {
    let text = format!("({document} #>> '{{}}')");
    match (of, name_in_document(of)) {
        // A `null` in the document is a value there.
        (StoreType::Json, _) => format!("NULLIF({document}, 'null')"),
        (_, Some(name)) => format!("CAST({text} AS {name})"),
        (_, None) => text,
    }
}

/// The type on PostgreSQL of a value in a document that is no text there.
fn name_in_document(of: StoreType) -> Option<&'static str> {
    Some(match of {
        StoreType::Bool => "BOOLEAN",
        StoreType::Int16 => "SMALLINT",
        StoreType::Int32 => "INTEGER",
        StoreType::Int64 => "BIGINT",
        StoreType::Float32 => "REAL",
        StoreType::Float64 => "DOUBLE PRECISION",
        StoreType::Decimal => "NUMERIC",
        StoreType::Date => "DATE",
        StoreType::Time => "TIME",
        StoreType::DateTime => "TIMESTAMP",
        StoreType::Instant => "TIMESTAMP WITH TIME ZONE",
        StoreType::Uuid => "UUID",
        _ => return None,
    })
}

/// Where the last step of the path `'$.a[0].b'` starts, when it is not the only one.
fn last_step(path: &str) -> Option<usize> {
    let (mut last, mut count, mut is_quoted) = (0, 0, false);
    for (position, letter) in path.char_indices() {
        match letter {
            '"' => is_quoted = !is_quoted,
            '.' | '[' if !is_quoted => (last, count) = (position, count + 1),
            _ => {}
        }
    }
    (count > 1).then_some(last)
}

/// The path `'$.a[0]."b c"'` as an array of texts, `'{"a","0","b c"}'`.
fn path_array(path: &str) -> String {
    let (mut parts, mut part, mut is_quoted) = (Vec::new(), String::new(), false);
    for letter in path.trim_matches('\'').trim_start_matches('$').chars() {
        match letter {
            '"' => is_quoted = !is_quoted,
            '.' | '[' | ']' if !is_quoted => parts.extend((!part.is_empty()).then(|| std::mem::take(&mut part))),
            letter => part.push(letter),
        }
    }
    parts.extend((!part.is_empty()).then_some(part));
    format!("'{{{}}}'", parts.iter().map(|part| format!("\"{part}\"")).collect::<Vec<_>>().join(","))
}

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

    fn json_elements(&self, list: &str, value: &str) -> Option<String> {
        Some(format!("(SELECT * FROM JSONB_ARRAY_ELEMENTS({list}) AS e({value}))"))
    }

    fn json_with_parts(&self, document: &str, parts: &[(&str, &str)], whole: &str) -> Option<String> {
        let has: Vec<String> = parts.iter().map(|(path, _)| format!("{document} #> {} IS NOT NULL", path_array(path))).collect();
        let set = parts.iter().fold(document.to_owned(), |set, (path, value)| format!("JSONB_SET({set}, {}, CAST({value} AS JSONB))", path_array(path)));
        Some(format!("CASE WHEN {} THEN {set} ELSE CAST({whole} AS JSONB) END", has.join(" AND ")))
    }

    fn json(&self, function: JsonFunction, operands: &[&str], of: StoreType) -> Option<String> {
        Some(match (function, operands) {
            (JsonFunction::Contains, [list, element]) => format!("({list} @> CAST({element} AS JSONB))"),
            (JsonFunction::Length, [list]) => format!("JSONB_ARRAY_LENGTH({list})"),
            (JsonFunction::Value, [document, path]) => value_of(&format!("JSONB_PATH_QUERY_FIRST({document}, {path})"), of),
            (JsonFunction::Element, [element]) => value_of(element, of),
            (JsonFunction::Set, [document, path, value]) => {
                let value = match of {
                    StoreType::Json => format!("CAST({value} AS JSONB)"),
                    // `serde` writes these as texts.
                    StoreType::Decimal | StoreType::Uuid => format!("TO_JSONB(CAST({value} AS TEXT))"),
                    _ => format!("TO_JSONB(CAST({value} AS {}))", name_in_document(of).unwrap_or("TEXT")),
                };
                format!("JSONB_SET({document}, {}, COALESCE({value}, CAST('null' AS JSONB)))", path_array(path))
            }
            _ => return None,
        })
    }

    fn date_part(&self, part: DatePart, operand: &str, kind: ValueKind) -> String {
        // Otherwise the time zone of the session would decide.
        let operand = if kind == ValueKind::Instant { in_utc(operand) } else { operand.to_owned() };
        date_part(part, &operand)
    }

    fn sum(&self, argument: &str, of: StoreType) -> String {
        if of == StoreType::Int64 { format!("CAST(SUM({argument}) AS BIGINT)") } else { format!("SUM({argument})") }
    }

    fn average(&self, argument: &str) -> String {
        format!("CAST(AVG({argument}) AS DOUBLE PRECISION)")
    }

    fn function(&self, function: Function, operands: &[&str], of: StoreType) -> Option<String> {
        let name = match of {
            StoreType::Int16 => "SMALLINT",
            StoreType::Int32 => "INTEGER",
            _ => "BIGINT",
        };
        match (function, operands) {
            // It is the one to the base 10.
            (Function::Log10, [number]) => Some(format!("LOG({number})")),
            // The sign of an integer is a floating-point number.
            (Function::Sign, [number]) if matches!(of, StoreType::Int16 | StoreType::Int32 | StoreType::Int64) => Some(format!("CAST(SIGN({number}) AS {name})")),
            _ => None,
        }
    }

    fn substring(&self, text: &str, start: &str, length: &str) -> String {
        format!("SUBSTR({text}, CAST({start} AS INTEGER), CAST({length} AS INTEGER))")
    }

    fn date_math(&self, math: DateMath, operands: &[&str], of: StoreType) -> Option<String> {
        // The server cannot tell what a parameter is between two others.
        let typed = |operand: &str, of: StoreType| match of {
            _ if !operand.strip_prefix('$').is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit())) => operand.to_owned(),
            StoreType::Date => format!("CAST({operand} AS DATE)"),
            StoreType::Time => format!("CAST({operand} AS TIME)"),
            StoreType::Instant => format!("CAST({operand} AS TIMESTAMP WITH TIME ZONE)"),
            StoreType::Duration => format!("CAST({operand} AS INTERVAL)"),
            _ => format!("CAST({operand} AS TIMESTAMP)"),
        };
        let moved = |date: &str, sign: &str, by: &str| match of {
            // A day has 24 hours, also where the clock changes.
            StoreType::Instant => format!("(({} {sign} {by}) AT TIME ZONE 'UTC')", in_utc(&typed(date, of))),
            _ => format!("({} {sign} {by})", typed(date, of)),
        };
        let seconds = |duration: &str| format!("EXTRACT(EPOCH FROM {})", typed(duration, StoreType::Duration));
        Some(match (math, operands) {
            (DateMath::After | DateMath::Before, [date, by]) => {
                // Rust counts whole days.
                let by = if of == StoreType::Date { format!("CAST(TRUNC({} / 86400) AS INTEGER)", seconds(by)) } else { typed(by, StoreType::Duration) };
                moved(date, if math == DateMath::After { "+" } else { "-" }, &by)
            }
            (DateMath::Between, [end, start]) => {
                let length = format!("({} - {})", typed(end, of), typed(start, of));
                if of == StoreType::Date { format!("({length} * INTERVAL '1 day')") } else { length }
            }
            (DateMath::AddMonths, [date, months]) => {
                let moved = moved(date, "+", &format!("MAKE_INTERVAL(months => CAST({months} AS INTEGER))"));
                if of == StoreType::Date { format!("CAST({moved} AS DATE)") } else { moved }
            }
            (DateMath::AddDurations | DateMath::SubtractDurations, [left, right]) => {
                let sign = if math == DateMath::AddDurations { "+" } else { "-" };
                format!("({} {sign} {})", typed(left, StoreType::Duration), typed(right, StoreType::Duration))
            }
            (DateMath::Of(unit), [number]) => format!("(CAST({number} AS DOUBLE PRECISION) * INTERVAL '{} microseconds')", unit.ticks() / 10),
            (DateMath::Whole(unit), [duration]) => format!("CAST(TRUNC({} * 1000000 / {}) AS BIGINT)", seconds(duration), unit.ticks() / 10),
            (DateMath::Seconds, [duration]) => format!("CAST({} AS DOUBLE PRECISION)", seconds(duration)),
            _ => return None,
        })
    }
}

/// A `timestamp with time zone` as the date and time in UTC.
fn in_utc(operand: &str) -> String {
    let is_name = operand.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'"' | b'.' | b'_'));
    if is_name { format!("{operand} AT TIME ZONE 'UTC'") } else { format!("({operand}) AT TIME ZONE 'UTC'") }
}

/// SQLite: `"identifier"` and `?` placeholders.
#[derive(Debug, Clone, Copy, Default)]
pub struct Sqlite;

impl Dialect for Sqlite {
    fn quote_identifier(&self, name: &str) -> String {
        quote_with(name, '"')
    }

    fn has_schemas(&self) -> bool {
        false
    }

    fn placeholder(&self, _index: usize) -> String {
        "?".to_owned()
    }

    fn like_ignores_case(&self) -> bool {
        true
    }

    fn function(&self, function: Function, operands: &[&str], _of: StoreType) -> Option<String> {
        match function {
            Function::Least => Some(format!("MIN({})", operands.join(", "))),
            Function::Greatest => Some(format!("MAX({})", operands.join(", "))),
            _ => None,
        }
    }

    fn join_text(&self, text: &str, separator: &str) -> String {
        format!("GROUP_CONCAT({text}, {separator})")
    }

    fn json_elements(&self, list: &str, _value: &str) -> Option<String> {
        Some(format!("JSON_EACH({list})"))
    }

    fn json_with_parts(&self, document: &str, parts: &[(&str, &str)], whole: &str) -> Option<String> {
        let has: Vec<String> = parts.iter().map(|(path, _)| format!("JSON_TYPE({document}, {path}) IS NOT NULL")).collect();
        let set: String = parts.iter().map(|(path, value)| format!(", {path}, JSON({value})")).collect();
        Some(format!("CASE WHEN {} THEN JSON_SET({document}{set}) ELSE {whole} END", has.join(" AND ")))
    }

    fn json(&self, function: JsonFunction, operands: &[&str], of: StoreType) -> Option<String> {
        Some(match (function, operands) {
            // An element is a value of SQL there, unless it is a list or an object.
            (JsonFunction::Element, [element]) if of == StoreType::Uuid => format!("UPPER({element})"),
            (JsonFunction::Element, [element]) => (*element).to_owned(),
            (JsonFunction::Contains, [list, element]) => format!("EXISTS (SELECT 1 FROM JSON_EACH({list}) WHERE value = JSON_EXTRACT({element}, '$'))"),
            (JsonFunction::Length, [list]) => format!("JSON_ARRAY_LENGTH({list})"),
            // `serde` writes lowercase letters, and a column has uppercase ones.
            (JsonFunction::Value, [document, path]) if of == StoreType::Uuid => format!("UPPER(JSON_EXTRACT({document}, {path}))"),
            (JsonFunction::Value, [document, path]) => format!("JSON_EXTRACT({document}, {path})"),
            (JsonFunction::Set, [document, path, value]) => {
                let part = |value: &str| match of {
                    StoreType::Json => format!("JSON({value})"),
                    StoreType::Bool => format!("JSON(CASE {value} WHEN 1 THEN 'true' WHEN 0 THEN 'false' END)"),
                    StoreType::Uuid => format!("LOWER({value})"),
                    _ => value.to_owned(),
                };
                match last_step(path) {
                    // SQLite would make what is missing around the value, with nothing else in it.
                    Some(last) => format!(
                        "(SELECT CASE WHEN JSON_TYPE(d, {}') IN ('object', 'array') THEN JSON_SET(d, {path}, {}) ELSE d END FROM (SELECT {document} AS d, {value} AS v))",
                        &path[..last],
                        part("v")
                    ),
                    None => format!("JSON_SET({document}, {path}, {})", part(value)),
                }
            }
            _ => return None,
        })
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

    fn date_math(&self, math: DateMath, operands: &[&str], _of: StoreType) -> Option<String> {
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

    // What is a schema elsewhere is a database there.
    fn has_schemas(&self) -> bool {
        false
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

    fn sum(&self, argument: &str, of: StoreType) -> String {
        match of {
            StoreType::Int16 | StoreType::Int32 | StoreType::Int64 | StoreType::Duration => format!("CAST(SUM({argument}) AS SIGNED)"),
            _ => format!("SUM({argument})"),
        }
    }

    fn function(&self, function: Function, operands: &[&str], _of: StoreType) -> Option<String> {
        match (function, operands) {
            (Function::Truncate, [number]) => Some(format!("TRUNCATE({number}, 0)")),
            _ => None,
        }
    }

    fn join_text(&self, text: &str, separator: &str) -> String {
        let separator = if separator == "0x" { "''" } else { separator };
        format!("GROUP_CONCAT({text} SEPARATOR {separator})")
    }

    fn average(&self, argument: &str) -> String {
        // The average of integers has only four digits after the point.
        format!("AVG(CAST({argument} AS DOUBLE))")
    }

    fn date_math(&self, math: DateMath, operands: &[&str], of: StoreType) -> Option<String> {
        let moved = |date: &str, sign: &str, by: &str| match of {
            // Rust counts whole days.
            StoreType::Date => format!("DATE_ADD({date}, INTERVAL {sign}(({by}) DIV {DAY}) DAY)"),
            StoreType::Time => format!("TIME(DATE_ADD(TIMESTAMP('2000-01-01', {date}), INTERVAL {sign}(({by}) MOD {DAY}) MICROSECOND))"),
            _ if sign.is_empty() => format!("DATE_ADD({date}, INTERVAL {by} MICROSECOND)"),
            _ => format!("DATE_SUB({date}, INTERVAL {by} MICROSECOND)"),
        };
        let units = |unit: DurationUnit| unit.ticks() / 10;
        Some(match (math, operands) {
            (DateMath::After, [date, by]) => moved(date, "", by),
            (DateMath::Before, [date, by]) => moved(date, "-", by),
            (DateMath::Between, [end, start]) => match of {
                StoreType::Date => format!("(DATEDIFF({end}, {start}) * {DAY})"),
                StoreType::Time => format!("TIMESTAMPDIFF(MICROSECOND, TIMESTAMP('2000-01-01', {start}), TIMESTAMP('2000-01-01', {end}))"),
                _ => format!("TIMESTAMPDIFF(MICROSECOND, {start}, {end})"),
            },
            (DateMath::AddMonths, [date, months]) => format!("DATE_ADD({date}, INTERVAL {months} MONTH)"),
            (DateMath::AddDurations, [left, right]) => format!("({left} + {right})"),
            (DateMath::SubtractDurations, [left, right]) => format!("({left} - {right})"),
            (DateMath::Of(unit), [number]) => format!("(({number}) * {})", units(unit)),
            (DateMath::Whole(unit), [duration]) => format!("(({duration}) DIV {})", units(unit)),
            (DateMath::Seconds, [duration]) => format!("CAST(({duration}) * 0.000001 AS DOUBLE)"),
            _ => return None,
        })
    }

    fn parameter(&self, value: Value, of: StoreType) -> Value {
        let Value::Text(text) = &value else {
            return value;
        };
        let text = match of {
            StoreType::Duration => parse_interval(text).map(|length| {
                let (sign, length) = (if length < 0 { "-" } else { "" }, length.unsigned_abs());
                let (seconds, fraction) = (length / 1_000_000, length % 1_000_000);
                let fraction = if fraction == 0 { String::new() } else { format!(".{fraction:06}") };
                format!("{sign}{:02}:{:02}:{:02}{fraction}", seconds / 3600, seconds / 60 % 60, seconds % 60)
            }),
            StoreType::Instant => parse_date_time(text).map(|(time, offset)| date_time_text(time - offset.unwrap_or(0))),
            _ => None,
        };
        text.map_or(value, Value::Text)
    }

    fn typed_placeholder(&self, placeholder: &str, of: StoreType) -> String {
        let name = match of {
            StoreType::Decimal => "DECIMAL(65, 30)",
            StoreType::Json => "JSON",
            StoreType::Date => "DATE",
            // MySQL takes the parameter of such a cast for a date and time.
            StoreType::Time | StoreType::Duration => return format!("CAST(CAST({placeholder} AS CHAR) AS TIME(6))"),
            StoreType::DateTime | StoreType::Instant => "DATETIME(6)",
            _ => return placeholder.to_owned(),
        };
        format!("CAST({placeholder} AS {name})")
    }

    fn json_elements(&self, list: &str, value: &str) -> Option<String> {
        Some(format!("JSON_TABLE({list}, '$[*]' COLUMNS ({value} JSON PATH '$'))"))
    }

    fn json_with_parts(&self, document: &str, parts: &[(&str, &str)], whole: &str) -> Option<String> {
        let paths: Vec<&str> = parts.iter().map(|(path, _)| *path).collect();
        let set: String = parts.iter().map(|(path, value)| format!(", {path}, CAST({value} AS JSON)")).collect();
        Some(format!("CASE WHEN JSON_CONTAINS_PATH({document}, 'all', {}) THEN JSON_SET({document}{set}) ELSE CAST({whole} AS JSON) END", paths.join(", ")))
    }

    /// MySQL 8.4 reads the function before the row whose list it is when it makes a semijoin of `EXISTS`.
    fn hint_for_elements(&self) -> &'static str {
        "/*+ NO_SEMIJOIN() */ "
    }

    fn json(&self, function: JsonFunction, operands: &[&str], of: StoreType) -> Option<String> {
        Some(match (function, operands) {
            (JsonFunction::Element, [element]) => return self.json(JsonFunction::Value, &[element, "'$'"], of),
            (JsonFunction::Contains, [list, element]) => format!("JSON_CONTAINS({list}, {element})"),
            (JsonFunction::Length, [list]) => format!("JSON_LENGTH({list})"),
            (JsonFunction::Value, [document, path]) => {
                if of == StoreType::Json {
                    // What `NULLIF` returns is no document any more, but its bytes.
                    let found = format!("JSON_EXTRACT({document}, {path})");
                    return Some(format!("CASE WHEN JSON_TYPE({found}) <> 'NULL' THEN {found} END"));
                }
                // A `null` in the document is a value there.
                let found = format!("NULLIF(JSON_EXTRACT({document}, {path}), CAST('null' AS JSON))");
                match of {
                    StoreType::Bool => format!("({found} = CAST('true' AS JSON))"),
                    StoreType::Int16 | StoreType::Int32 | StoreType::Int64 => format!("CAST({found} AS SIGNED)"),
                    StoreType::Float32 | StoreType::Float64 => format!("CAST({found} AS DOUBLE)"),
                    StoreType::Decimal => format!("CAST({found} AS DECIMAL(65, 30))"),
                    StoreType::Date => format!("CAST(JSON_UNQUOTE({found}) AS DATE)"),
                    StoreType::Time => format!("CAST(JSON_UNQUOTE({found}) AS TIME(6))"),
                    StoreType::DateTime | StoreType::Instant => format!("CAST(JSON_UNQUOTE({found}) AS DATETIME(6))"),
                    _ => format!("CONVERT(JSON_UNQUOTE({found}) USING utf8mb4)"),
                }
            }
            (JsonFunction::Set, [document, path, value]) => {
                let value = match of {
                    StoreType::Json => format!("CAST({value} AS JSON)"),
                    StoreType::Bool => format!("CAST(CASE {value} WHEN 1 THEN 'true' WHEN 0 THEN 'false' END AS JSON)"),
                    StoreType::Decimal | StoreType::Uuid => format!("CAST({value} AS CHAR)"),
                    _ => (*value).to_owned(),
                };
                format!("JSON_SET({document}, {path}, {value})")
            }
            _ => return None,
        })
    }

    fn literal(&self, value: &Value) -> Option<String> {
        Some(match value {
            Value::Null => "NULL".to_owned(),
            Value::Bool(flag) => i32::from(*flag).to_string(),
            Value::Int(number) => number.to_string(),
            Value::Float(number) => format!("{number:e}"),
            // Whatever is in it, this is no other SQL.
            Value::Text(text) if text.is_empty() => "''".to_owned(),
            Value::Text(text) => format!("CONVERT(0x{} USING utf8mb4)", hex(text.as_bytes())),
            Value::Blob(bytes) => format!("x'{}'", hex(bytes)),
        })
    }

    fn microseconds(&self, operand: &str) -> Option<String> {
        Some(format!("TIMESTAMPDIFF(MICROSECOND, '2000-01-01', TIMESTAMP('2000-01-01', {operand}))"))
    }

    fn duration(&self, microseconds: &str) -> String {
        format!("SEC_TO_TIME(({microseconds}) * 0.000001)")
    }

    fn integer_division(&self) -> &'static str {
        "DIV"
    }

    fn reads_changed_table(&self) -> bool {
        false
    }

    fn reads_before_update(&self) -> bool {
        false
    }

    fn default_values(&self) -> &'static str {
        "() VALUES ()"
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

/// SQL Server: `[identifiers]`, `@P1` placeholders, `TOP` and `OFFSET ... FETCH`, and conditions that are no values. It needs
/// SQL Server 2022 for `min` and `max` of two values and for `set` in a JSON document, and 2017 for the rest.
///
/// ```no_run
/// use linqrs::query::{Entity, Queryable, SqlServer};
///
/// #[derive(Entity)]
/// #[entity(table = "users")]
/// struct User { id: i64, name: String }
///
/// let sql = linqrs::query!(User::query().where_(|u| u.id > 3).take(2)).to_sql(&SqlServer);
/// assert_eq!(sql.sql, "SELECT TOP(2) [id], [name] FROM [users] WHERE [id] > @P1");
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct SqlServer;

/// A number that T-SQL would take for a decimal when it is written as it is.
fn big(number: i64) -> String {
    format!("CAST({number} AS BIGINT)")
}

/// A whole number of microseconds that is added to a date, in parts that `DATEADD` can take.
fn moved(date: &str, sign: &str, by: &str, has_date: bool) -> String {
    let days = if has_date { format!("DATEADD(DAY, {sign}(({by}) / {}), {date})", big(DAY)) } else { date.to_owned() };
    let seconds = format!("DATEADD(SECOND, {sign}((({by}) / {}) % 86400), {days})", big(1_000_000));
    format!("DATEADD(MICROSECOND, {sign}(({by}) % {}), {seconds})", big(1_000_000))
}

impl Dialect for SqlServer {
    fn quote_identifier(&self, name: &str) -> String {
        format!("[{}]", name.replace(']', "]]"))
    }

    fn placeholder(&self, index: usize) -> String {
        format!("@P{index}")
    }

    fn concat(&self, left: &str, right: &str) -> String {
        format!("{left} + {right}")
    }

    fn has_booleans(&self) -> bool {
        false
    }

    fn has_strict_subqueries(&self) -> bool {
        true
    }

    fn compares_tuples(&self) -> bool {
        false
    }

    fn binds_null(&self) -> bool {
        false
    }

    fn returns_before_rows(&self) -> bool {
        true
    }

    fn with_chosen_key(&self, table: &str, insert: String) -> String {
        // It is an error for a table that numbers nothing.
        let when = format!("IF OBJECTPROPERTY(OBJECT_ID(N'{}'), 'TableHasIdentity') = 1 SET IDENTITY_INSERT {table}", table.replace('\'', "''"));
        format!("{when} ON; {}; {when} OFF", insert.trim_end_matches(';'))
    }

    fn top(&self, limit: u64) -> Option<String> {
        Some(format!("TOP({limit}) "))
    }

    fn limit_offset(&self, limit: Option<u64>, offset: Option<u64>) -> String {
        match (limit, offset) {
            (Some(limit), Some(offset)) => format!(" OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY"),
            (None, Some(offset)) => format!(" OFFSET {offset} ROWS"),
            (Some(limit), None) => format!(" OFFSET 0 ROWS FETCH NEXT {limit} ROWS ONLY"),
            (None, None) => String::new(),
        }
    }

    /// `LEN` does not count the spaces at the end.
    fn length(&self, text: &str) -> String {
        format!("(LEN(({text}) + N'.') - 1)")
    }

    fn length_function(&self) -> &'static str {
        "LEN"
    }

    fn position_function(&self) -> &'static str {
        "CHARINDEX"
    }

    /// An empty text is at the start of every other one, which `CHARINDEX` does not know.
    fn position(&self, text: &str, part: &str) -> String {
        format!("CASE WHEN DATALENGTH({part}) = 0 AND {text} IS NOT NULL THEN 1 ELSE CHARINDEX({part}, {text}) END")
    }

    fn contains(&self, text: &str, part: &str) -> String {
        format!("{} > 0", self.position(text, part))
    }

    fn substring(&self, text: &str, start: &str, length: &str) -> String {
        format!("SUBSTRING({text}, {start}, {length})")
    }

    /// `[` begins a set of letters there.
    fn like_pattern(&self, kind: LikeKind, text: &str) -> String {
        kind.pattern(text).replace('[', "\\[")
    }

    fn random_function(&self) -> &'static str {
        "NEWID"
    }

    fn cast(&self, operand: &str, from: NumberType, to: NumberType) -> Option<String> {
        let name = match to {
            NumberType::SmallInt => "SMALLINT",
            NumberType::Integer => "INT",
            NumberType::BigInt => "BIGINT",
            NumberType::Real => "REAL",
            NumberType::Double => "FLOAT",
            NumberType::Decimal => "DECIMAL(38, 10)",
        };
        (from != to).then(|| format!("CAST({operand} AS {name})"))
    }

    fn remainder(&self, left: &str, right: &str, of: StoreType) -> Option<String> {
        matches!(of, StoreType::Float32 | StoreType::Float64).then(|| format!("(({left}) - ({right}) * ROUND(({left}) / ({right}), 0, 1))"))
    }

    fn sum(&self, argument: &str, of: StoreType) -> String {
        match of {
            StoreType::Int16 | StoreType::Int32 => format!("SUM(CAST({argument} AS BIGINT))"),
            _ => format!("SUM({argument})"),
        }
    }

    fn average(&self, argument: &str) -> String {
        format!("AVG(CAST({argument} AS FLOAT))")
    }

    fn join_text(&self, text: &str, separator: &str) -> String {
        format!("STRING_AGG(CAST({text} AS NVARCHAR(MAX)), {separator})")
    }

    fn function(&self, function: Function, operands: &[&str], _of: StoreType) -> Option<String> {
        Some(match (function, operands) {
            (Function::Round, [number]) => format!("ROUND({number}, 0)"),
            (Function::Truncate, [number]) => format!("ROUND({number}, 0, 1)"),
            (Function::Ln, [number]) => format!("LOG({number})"),
            (Function::Atan2, [y, x]) => format!("ATN2({y}, {x})"),
            // It has the type of the base.
            (Function::Power, [base, exponent]) => format!("POWER(CAST({base} AS FLOAT), {exponent})"),
            _ => return None,
        })
    }

    fn date_part(&self, part: DatePart, operand: &str, kind: ValueKind) -> String {
        let operand = if kind == ValueKind::Instant { format!("SWITCHOFFSET({operand}, '+00:00')") } else { operand.to_owned() };
        let call = |name: &str| format!("DATEPART({name}, {operand})");
        match part {
            DatePart::Year => call("YEAR"),
            DatePart::Month => call("MONTH"),
            DatePart::Day => call("DAY"),
            DatePart::Ordinal => call("DAYOFYEAR"),
            // The language of the connection decides which day is the first one.
            DatePart::Weekday => format!("(({} + @@DATEFIRST - 1) % 7)", call("WEEKDAY")),
            DatePart::Hour => call("HOUR"),
            DatePart::Minute => call("MINUTE"),
            DatePart::Second => call("SECOND"),
            DatePart::Millisecond => call("MILLISECOND"),
            DatePart::Microsecond => call("MICROSECOND"),
            DatePart::Nanosecond => call("NANOSECOND"),
            DatePart::Date => format!("CAST({operand} AS DATE)"),
            DatePart::Time => format!("CAST({operand} AS TIME)"),
        }
    }

    fn date_math(&self, math: DateMath, operands: &[&str], of: StoreType) -> Option<String> {
        let moved = |date: &str, sign: &str, by: &str| match of {
            // Rust counts whole days.
            StoreType::Date => format!("DATEADD(DAY, {sign}(({by}) / {}), {date})", big(DAY)),
            StoreType::Time => moved(date, sign, by, false),
            _ => moved(date, sign, by, true),
        };
        let units = |unit: DurationUnit| big(unit.ticks() / 10);
        Some(match (math, operands) {
            (DateMath::After, [date, by]) => moved(date, "", by),
            (DateMath::Before, [date, by]) => moved(date, "-", by),
            (DateMath::Between, [end, start]) => match of {
                StoreType::Date => format!("(CAST(DATEDIFF(DAY, {start}, {end}) AS BIGINT) * {})", big(DAY)),
                _ => format!("DATEDIFF_BIG(MICROSECOND, {start}, {end})"),
            },
            (DateMath::AddMonths, [date, months]) => format!("DATEADD(MONTH, {months}, {date})"),
            (DateMath::AddDurations, [left, right]) => format!("({left} + {right})"),
            (DateMath::SubtractDurations, [left, right]) => format!("({left} - {right})"),
            (DateMath::Of(unit), [number]) => format!("(CAST({number} AS BIGINT) * {})", units(unit)),
            (DateMath::Whole(unit), [duration]) => format!("(({duration}) / {})", units(unit)),
            (DateMath::Seconds, [duration]) => format!("(CAST({duration} AS FLOAT) / 1000000)"),
            _ => return None,
        })
    }

    /// A duration is a number of microseconds there.
    fn microseconds(&self, operand: &str) -> Option<String> {
        Some(operand.to_owned())
    }

    fn parameter(&self, value: Value, of: StoreType) -> Value {
        match (&value, of) {
            (Value::Text(text), StoreType::Duration) => parse_interval(text).map_or(value, Value::Int),
            _ => value,
        }
    }

    fn typed_placeholder(&self, placeholder: &str, of: StoreType) -> String {
        let name = match of {
            StoreType::Decimal => "DECIMAL(38, 18)",
            StoreType::Date => "DATE",
            StoreType::Time => "TIME",
            StoreType::DateTime => "DATETIME2",
            StoreType::Instant => "DATETIMEOFFSET",
            StoreType::Uuid => "UNIQUEIDENTIFIER",
            _ => return placeholder.to_owned(),
        };
        format!("CAST({placeholder} AS {name})")
    }

    /// The digits of a decimal decide how many a calculation with it has.
    fn typed_value(&self, placeholder: &str, value: &Value, of: StoreType) -> String {
        if let (StoreType::Decimal, Value::Text(text)) = (of, value) {
            let digits = text.bytes().filter(u8::is_ascii_digit).count();
            let scale = text.split_once('.').map_or(0, |(_, fraction)| fraction.len());
            if (1..=38).contains(&digits) && scale <= digits {
                return format!("CAST({placeholder} AS DECIMAL({digits}, {scale}))");
            }
        }
        self.typed_placeholder(placeholder, of)
    }

    fn json_elements(&self, list: &str, _value: &str) -> Option<String> {
        Some(format!("OPENJSON({list})"))
    }

    fn json(&self, function: JsonFunction, operands: &[&str], of: StoreType) -> Option<String> {
        let typed = |text: String| match of {
            StoreType::Bool => format!("CAST({text} AS BIT)"),
            StoreType::Int16 => format!("CAST({text} AS SMALLINT)"),
            StoreType::Int32 => format!("CAST({text} AS INT)"),
            StoreType::Int64 => format!("CAST({text} AS BIGINT)"),
            StoreType::Float32 => format!("CAST({text} AS REAL)"),
            StoreType::Float64 => format!("CAST({text} AS FLOAT)"),
            StoreType::Duration => text,
            _ => self.typed_placeholder(&text, of),
        };
        Some(match (function, operands) {
            // An element is a text there, whatever it is in the list.
            (JsonFunction::Element, [element]) => typed((*element).to_owned()),
            (JsonFunction::Value, [document, path]) if of == StoreType::Json => format!("JSON_QUERY({document}, {path})"),
            (JsonFunction::Value, [document, path]) => typed(format!("JSON_VALUE({document}, {path})")),
            (JsonFunction::Contains, [list, element]) => format!(
                "CAST(CASE WHEN EXISTS (SELECT 1 FROM OPENJSON({list}) AS l INNER JOIN OPENJSON(N'[' + {element} + N']') AS e ON l.type = e.type AND l.value = e.value COLLATE Latin1_General_100_BIN2) THEN 1 ELSE 0 END AS BIT)"
            ),
            (JsonFunction::Length, [list]) => format!("CASE WHEN {list} IS NOT NULL THEN (SELECT COUNT(*) FROM OPENJSON({list})) END"),
            (JsonFunction::Set, [document, path, value]) => {
                let quoted = |text: &str| format!("N'\"' + STRING_ESCAPE({text}, 'json') + N'\"'");
                let part = match of {
                    StoreType::Json => (*value).to_owned(),
                    StoreType::Bool => format!("CASE {value} WHEN 1 THEN N'true' WHEN 0 THEN N'false' END"),
                    StoreType::Int16 | StoreType::Int32 | StoreType::Int64 => format!("CAST({value} AS NVARCHAR(20))"),
                    // With all 17 digits.
                    StoreType::Float32 | StoreType::Float64 => format!("CONVERT(NVARCHAR(50), CAST({value} AS FLOAT), 3)"),
                    StoreType::Decimal | StoreType::Uuid => quoted(&format!("LOWER(CAST({value} AS NVARCHAR(50)))")),
                    _ => quoted(value),
                };
                json_with(document, path, &format!("COALESCE({part}, N'null')"))
            }
            _ => return None,
        })
    }

    fn json_with_parts(&self, document: &str, parts: &[(&str, &str)], whole: &str) -> Option<String> {
        let has: Vec<String> = parts
            .iter()
            .map(|(path, _)| {
                let path = path.trim_matches('\'');
                let last = last_step(path).unwrap_or(1);
                let name = path[last..].trim_start_matches('.').trim_matches('"');
                format!("EXISTS (SELECT 1 FROM OPENJSON({document}, '{}') WHERE [key] = N'{name}' COLLATE Latin1_General_100_BIN2)", &path[..last])
            })
            .collect();
        let set = parts.iter().fold(document.to_owned(), |set, (path, value)| json_with(&set, path, value));
        Some(format!("CASE WHEN {} THEN {set} ELSE {whole} END", has.join(" AND ")))
    }
}

/// The JSON document of SQL Server with the document `part` at `path`, unless what is around it is missing. `JSON_MODIFY` only
/// takes values of SQL, writes numbers with 16 digits, and takes a field away for `NULL`. So it puts a mark there, in whose
/// place the document comes.
fn json_with(document: &str, path: &str, part: &str) -> String {
    const MARK: &str = "\u{1}linqrs here\u{1}";
    let written = MARK.replace('\u{1}', "\\u0001");
    format!("REPLACE(JSON_MODIFY({document}, {path}, NCHAR(1) + N'linqrs here' + NCHAR(1)), N'\"{written}\"', {part})")
}
