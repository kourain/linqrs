use std::fmt;
use std::marker::PhantomData;

use super::{FromRow, Hop, QueryModel, StoreType, Value, ValueKind};

/// The untyped expression tree that a [`Dialect`](super::Dialect) renders as SQL.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Node {
    /// A column, by its SQL name. Rendered as a quoted identifier.
    Column {
        /// The position of the column's table in a join, rendered as the alias `j0`, `j1`
        /// and so on. `None` for the only table of a query, where the column is not qualified, or for
        /// the first table of a query whose entities have navigations without `Option`, which are joined
        /// to it when it is translated.
        table: Option<u8>,
        /// The column's name in SQL.
        name: &'static str,
        /// How the values compare on a database that stores them as text.
        kind: ValueKind,
        /// What the column holds, from which the type of an expression follows.
        store: StoreType,
        /// Whether the column can be `NULL`, which it can when its Rust type is an `Option`.
        nullable: bool,
    },
    /// A column of a related entity, from a navigation such as `p.blog.name`. A query that is translated
    /// has a [`Node::Column`] in its place, of a table that it joins for the navigation.
    Related {
        /// The position of the table that the path starts from, as in a [`Node::Column`].
        table: Option<u8>,
        /// The navigations to the entity that has the column.
        path: Vec<Hop>,
        /// The column's name in SQL.
        name: &'static str,
        /// How the values compare on a database that stores them as text.
        kind: ValueKind,
        /// What the column holds, from which the type of an expression follows.
        store: StoreType,
        /// Whether the column can be `NULL` where there is a related entity.
        nullable: bool,
    },
    /// A value captured from Rust, bound as a query parameter. A literal `None` becomes
    /// [`Value::Null`], and `==` or `!=` against it renders as `IS NULL` or `IS NOT NULL`.
    Value(Value),
    /// `left op right`, from a Rust binary operator such as `==`, `&&` or `+` between numbers.
    Binary(BinaryOp, Box<Node>, Box<Node>),
    /// `NOT operand`, from `!`.
    Not(Box<Node>),
    /// `-operand`, from unary `-`.
    Neg(Box<Node>),
    /// `target LIKE pattern`, from `starts_with`, `ends_with` or `contains` on a string. For a pattern
    /// that is no [`Node::Value`], and for `contains` on SQLite, the built-in translator writes functions
    /// that look for the text as it is, in which `%` and `_` are no wildcards.
    Like {
        /// The string that is matched.
        target: Box<Node>,
        /// The text to look for, without wildcards: `kind` decides where `%` goes.
        pattern: Box<Node>,
        /// Where `pattern` must occur in `target`.
        kind: LikeKind,
    },
    /// `target IS NULL`, from `is_none()`, or `target IS NOT NULL`, from `is_some()`.
    IsNull {
        /// The nullable expression that is tested.
        target: Box<Node>,
        /// `true` for `IS NOT NULL`.
        negated: bool,
    },
    /// `target IN (values)`, from `values.contains(&target)` on a captured collection.
    /// An empty list renders as `1 = 0`, which is always false.
    In {
        /// The expression to look for.
        target: Box<Node>,
        /// The candidates, each bound as a parameter.
        values: Vec<Value>,
    },
    /// An expression of the query around this one, in a subquery: a column of the outer closure's
    /// parameter, such as `b.id` in `db.blog.where_(|b| db.post.where_(|p| p.blog_id == b.id).any())`.
    /// One `Outer` in another is about the query around that one.
    Outer(Box<Node>),
    /// `(SELECT ...)`, from a query in a closure that ends with `count`, `sum`, `first_or_default` or
    /// another operator that returns one value. The query has one column and at most one row; without
    /// a row, the value is `NULL`.
    Subquery(Box<QueryModel>),
    /// `EXISTS (SELECT ...)`, from a query in a closure that ends with `any`, or with `all`.
    Exists {
        /// The query. Its projection is empty when the values it selects do not matter.
        query: Box<QueryModel>,
        /// `true` for `NOT EXISTS`, from `all`, which looks for a row that does not satisfy it.
        negated: bool,
    },
    /// `target IN (SELECT ...)`, from `query.contains(&target)`. A [`Value::Null`] as the target asks
    /// whether one of the values is `NULL`, which `IN` does not find.
    InQuery {
        /// The expression to look for, of the query around the subquery.
        target: Box<Node>,
        /// The query, of one column.
        query: Box<QueryModel>,
    },
    /// A call to a scalar SQL function.
    Function(Function, Vec<Node>),
    /// A call to an aggregate function over the rows of a query or a group. `None` as the
    /// argument means `*`, as in `COUNT(*)`.
    Aggregate(AggregateFunction, Option<Box<Node>>),
    /// `CAST(operand AS type)`, from `operand as f64`, `f64::from(operand)` and other
    /// conversions between numbers.
    Cast {
        /// The number to convert.
        operand: Box<Node>,
        /// Its type.
        from: NumberType,
        /// The type to convert it to.
        to: NumberType,
    },
    /// `COALESCE(value, fallback)`, from `unwrap_or(fallback)` on an `Option` column.
    Coalesce(Box<Node>, Box<Node>),
    /// `CASE WHEN condition THEN value ... ELSE otherwise END`, from `if` and `else if`.
    Case {
        /// The conditions and their values, tested in order.
        branches: Vec<(Node, Node)>,
        /// The value when no condition holds, from the final `else`.
        otherwise: Box<Node>,
    },
}

impl Node {
    /// A column outside a join that is used only by its name.
    pub(crate) fn column(name: &'static str) -> Self {
        Node::Column {
            table: None,
            name,
            kind: ValueKind::Plain,
            store: StoreType::Unknown,
            nullable: false,
        }
    }

    /// The column of the entity to which `hop` leads from the table at position `table`, or an expression of its
    /// columns, as a pattern in `matches!` is one.
    pub(crate) fn through(mut self, table: Option<u8>, hop: Hop) -> Self {
        match self {
            Node::Column { name, kind, store, nullable, .. } => Node::Related {
                table,
                path: vec![hop],
                name,
                kind,
                store,
                nullable,
            },
            Node::Related { mut path, name, kind, store, nullable, .. } => {
                path.insert(0, hop);
                Node::Related { table, path, name, kind, store, nullable }
            }
            _ => {
                for child in self.children_mut() {
                    *child = std::mem::replace(child, Node::Value(Value::Null)).through(table, hop);
                }
                self
            }
        }
    }

    /// The nodes right below this one, without the query of a subquery.
    pub(crate) fn children(&self) -> Vec<&Node> {
        match self {
            Node::Column { .. } | Node::Related { .. } | Node::Value(_) | Node::Aggregate(_, None) | Node::Subquery(_) | Node::Exists { .. } => Vec::new(),
            Node::Binary(_, left, right) | Node::Coalesce(left, right) | Node::Like { target: left, pattern: right, .. } => vec![left, right],
            Node::Not(operand) | Node::Neg(operand) | Node::Outer(operand) | Node::Cast { operand, .. } | Node::Aggregate(_, Some(operand)) => vec![operand],
            Node::IsNull { target, .. } | Node::In { target, .. } | Node::InQuery { target, .. } => vec![target],
            Node::Function(_, args) => args.iter().collect(),
            Node::Case { branches, otherwise } => branches.iter().flat_map(|(condition, value)| [condition, value]).chain([&**otherwise]).collect(),
        }
    }

    /// The same nodes, to change them.
    pub(crate) fn children_mut(&mut self) -> Vec<&mut Node> {
        match self {
            Node::Column { .. } | Node::Related { .. } | Node::Value(_) | Node::Aggregate(_, None) | Node::Subquery(_) | Node::Exists { .. } => Vec::new(),
            Node::Binary(_, left, right) | Node::Coalesce(left, right) | Node::Like { target: left, pattern: right, .. } => vec![left, right],
            Node::Not(operand) | Node::Neg(operand) | Node::Outer(operand) | Node::Cast { operand, .. } | Node::Aggregate(_, Some(operand)) => vec![operand],
            Node::IsNull { target, .. } | Node::In { target, .. } | Node::InQuery { target, .. } => vec![target],
            Node::Function(_, args) => args.iter_mut().collect(),
            Node::Case { branches, otherwise } => branches.iter_mut().flat_map(|(condition, value)| [condition, value]).chain([&mut **otherwise]).collect(),
        }
    }

    /// Calls `visit` with this node and every node below it that is about the rows of the same query,
    /// also with those that a subquery takes from it.
    pub(crate) fn walk(&self, visit: &mut dyn FnMut(&Node)) {
        self.walk_in(0, visit);
    }

    /// `depth` is the number of subqueries around this node, up to the query whose nodes are visited.
    fn walk_in(&self, depth: usize, visit: &mut dyn FnMut(&Node)) {
        if depth == 0 {
            visit(self);
        }
        match self {
            Node::Outer(node) if depth > 0 => return node.walk_in(depth - 1, visit),
            Node::Outer(_) => return,
            Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } => query.expressions(&mut |node| node.walk_in(depth + 1, visit)),
            _ => {}
        }
        for child in self.children() {
            child.walk_in(depth, visit);
        }
    }

    /// Whether a subquery in this node may read `table`.
    #[cfg(feature = "sql")]
    pub(crate) fn reads(&self, table: &str) -> bool {
        let query = match self {
            Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } => Some(query),
            _ => None,
        };
        query.is_some_and(|query| query.reads(table)) || self.children().iter().any(|child| child.reads(table))
    }

    /// Calls `change` with the query of every subquery in this node, but not with those in that query.
    pub(crate) fn subqueries_mut(&mut self, change: &mut dyn FnMut(&mut QueryModel)) {
        if let Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } = self {
            change(query);
        }
        for child in self.children_mut() {
            child.subqueries_mut(change);
        }
    }
}

/// The operator of a [`Node::Binary`], and the Rust operator it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    /// `=`, from `==`.
    Eq,
    /// `<>`, from `!=`.
    Ne,
    /// `<`, from `<`.
    Lt,
    /// `<=`, from `<=`.
    Le,
    /// `>`, from `>`.
    Gt,
    /// `>=`, from `>=`.
    Ge,
    /// `AND`, from `&&`.
    And,
    /// `OR`, from `||`.
    Or,
    /// `+`, from `+` between numbers. `+` between texts is [`Function::Concat`].
    Add,
    /// `-`, from binary `-`.
    Sub,
    /// `*`, from `*`.
    Mul,
    /// `/`, from `/`. Dividing two integers truncates as in Rust, except on MySQL,
    /// where the result is a decimal.
    Div,
    /// `%`, from `%`.
    Rem,
    /// `&`, from `&` between integers or sets of flags.
    BitAnd,
    /// `|`, from `|` between integers or sets of flags.
    BitOr,
}

/// The types of numbers that SQL tells apart, for the conversion of a [`Node::Cast`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum NumberType {
    /// 16 bits, for `i8`, `u8` and `i16`.
    SmallInt,
    /// 32 bits, for `u16` and `i32`.
    Integer,
    /// 64 bits, for `u32`, `i64`, `u64` and `usize`.
    BigInt,
    /// A 32-bit floating-point number, for `f32`.
    Real,
    /// A 64-bit floating-point number, for `f64`.
    Double,
    /// A decimal number, for `rust_decimal::Decimal`.
    Decimal,
}

impl NumberType {
    /// Whether the numbers have no fraction.
    ///
    /// ```no_run
    /// use linqrs::query::NumberType;
    ///
    /// assert!(NumberType::BigInt.is_integer());
    /// assert!(!NumberType::Double.is_integer());
    /// ```
    pub fn is_integer(self) -> bool {
        matches!(self, NumberType::SmallInt | NumberType::Integer | NumberType::BigInt)
    }
}

/// Rust types of numbers, which a query closure can calculate with, and convert into each other with
/// `u.age as f64` or `f64::from(u.age)`. Implement it for a type of your own that wraps a number, such
/// as `struct Price(Decimal)`, to calculate with that type.
///
/// ```no_run
/// use linqrs::query::{Number, NumberType};
///
/// struct Meters(f64);
///
/// impl Number for Meters {
///     const TYPE: NumberType = NumberType::Double;
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a number that a query can convert",
    note = "convert an `Option` after `unwrap_or`, as in `u.age.unwrap_or(0) as f64`"
)]
pub trait Number {
    /// The type of the number in SQL.
    const TYPE: NumberType;
}

macro_rules! impl_number {
    ($($ty:ty => $number:ident),+ $(,)?) => {
        $(
            impl Number for $ty {
                const TYPE: NumberType = NumberType::$number;
            }
        )+
    };
}

impl_number!(i8 => SmallInt, u8 => SmallInt, i16 => SmallInt, u16 => Integer, i32 => Integer);
impl_number!(u32 => BigInt, i64 => BigInt, u64 => BigInt, usize => BigInt, f32 => Real, f64 => Double);
#[cfg(feature = "rust_decimal")]
impl_number!(rust_decimal::Decimal => Decimal);

/// Where a text is looked for in another, from `starts_with`, `ends_with` or `contains`, and the `LIKE`
/// pattern that does it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeKind {
    /// `text%`, from `starts_with`.
    StartsWith,
    /// `%text`, from `ends_with`.
    EndsWith,
    /// `%text%`, from `contains`.
    Contains,
    /// The pattern as written, with its own `%` and `_`, from
    /// [`functions::like`](super::functions::like). Nothing is escaped.
    Pattern,
}

/// The scalar SQL function of a [`Node::Function`], with its arguments in the order the
/// function takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Function {
    /// `LOWER(text)`, from `to_lowercase()`.
    Lower,
    /// `UPPER(text)`, from `to_uppercase()`.
    Upper,
    /// The number of characters in a string, from `len()`: `LENGTH` on PostgreSQL and
    /// SQLite, `CHAR_LENGTH` on MySQL. Rust's `len()` counts bytes instead.
    Length,
    /// `TRIM(text)`, from `trim()`.
    Trim,
    /// `LTRIM(text)`, from `trim_start()`.
    TrimStart,
    /// `RTRIM(text)`, from `trim_end()`.
    TrimEnd,
    /// `REPLACE(text, from, to)`, from `replace(from, to)`.
    Replace,
    /// `a || b`, from `+` between two or more texts, or `CONCAT(a, b)` on MySQL. A text that can be
    /// `NULL` is written as `COALESCE(a, '')`, since `null` is an empty text for `+` in C#.
    Concat,
    /// `SUBSTR(text, start, length)` with `start` counted from 1, from
    /// [`functions::substring`](super::functions::substring).
    Substring,
    /// `ABS(number)`, from `abs()`.
    Abs,
    /// `ROUND(number)`, from `round()`.
    Round,
    /// `FLOOR(number)`, from `floor()`.
    Floor,
    /// `CEILING(number)`, from `ceil()`.
    Ceiling,
    /// `SQRT(number)`, from `sqrt()`.
    Sqrt,
    /// `POWER(base, exponent)`, from `powi(exponent)` or `powf(exponent)`.
    Power,
    /// `TRUNC(number)`, from `trunc()`.
    Truncate,
    /// `SIGN(number)`, from `signum()`.
    Sign,
    /// `EXP(number)`, from `exp()`.
    Exp,
    /// The natural logarithm, from `ln()`.
    Ln,
    /// The logarithm to the base 10, from `log10()`.
    Log10,
    /// `SIN(number)`, from `sin()`.
    Sin,
    /// `COS(number)`, from `cos()`.
    Cos,
    /// `TAN(number)`, from `tan()`.
    Tan,
    /// `ASIN(number)`, from `asin()`.
    Asin,
    /// `ACOS(number)`, from `acos()`.
    Acos,
    /// `ATAN(number)`, from `atan()`.
    Atan,
    /// `ATAN2(y, x)`, from `atan2(x)`.
    Atan2,
    /// The smaller one of two values, from `min(other)`.
    Least,
    /// The larger one of two values, from `max(other)`.
    Greatest,
    /// Where a text is in another one, counted from 0, or `NULL`, from `find(text)`.
    Find,
    /// The text and the separator of an [`AggregateFunction::Join`].
    Separated,
    /// A part of a date or time, from `year()`, `date()` and so on.
    DatePart(DatePart),
    /// A calculation with dates, times and durations, from `+`, `-` and so on.
    /// The second part tells what the date or time is.
    DateMath(DateMath, StoreType),
    /// A question about a JSON document, and what the answer is.
    Json(JsonFunction, StoreType),
    /// A random number without arguments, from `shuffle`: `RANDOM()` on PostgreSQL and
    /// SQLite, `RAND()` on MySQL.
    Random,
}

/// A part of a date, a time or both, from the method of the crate `time` with that name. A time with an
/// offset has the parts of its own offset, as in Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DatePart {
    /// The year, from `year()`.
    Year,
    /// The month from 1 to 12, from `month()`.
    Month,
    /// The day of the month, from `day()`.
    Day,
    /// The day of the year from 1 to 366, from `ordinal()`, like `DayOfYear`.
    Ordinal,
    /// The day of the week from 0 for Sunday to 6, as .NET counts, from `weekday()`.
    Weekday,
    /// The hour from 0 to 23, from `hour()`.
    Hour,
    /// The minute, from `minute()`.
    Minute,
    /// The second without its fraction, from `second()`.
    Second,
    /// The whole milliseconds of the second, from `millisecond()`.
    Millisecond,
    /// The whole microseconds of the second, from `microsecond()`.
    Microsecond,
    /// The nanoseconds of the second, from `nanosecond()`.
    Nanosecond,
    /// The date without the time, from `date()`.
    Date,
    /// The time without the date, from `time()`.
    Time,
}

/// A calculation with dates, times and the durations between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DateMath {
    /// A duration after a date or time, from `p.at + duration`.
    After,
    /// A duration before a date or time, from `p.at - duration`.
    Before,
    /// The duration from the second date or time to the first, from `p.ended - p.at`.
    Between,
    /// A number of months after a date, from [`functions::add_months`](super::functions::add_months).
    AddMonths,
    /// The sum of two durations.
    AddDurations,
    /// The difference of two durations.
    SubtractDurations,
    /// The duration of a number of units, from `Duration::days(p.days)` and so on.
    Of(DurationUnit),
    /// How many whole units a duration has, from `whole_days()` and so on. A fraction is cut off.
    Whole(DurationUnit),
    /// The seconds of a duration with their fraction, from `as_seconds_f64()`.
    Seconds,
}

/// Why a query with a [`DateMath`] is no SQL for a database.
#[cfg_attr(not(any(feature = "sql", feature = "sea-query")), allow(dead_code))]
pub(crate) const NO_DATE_MATH: &str = "calculating with a date or time column is not translated for this database: calculate with the value it is compared with";

/// A unit of a duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationUnit {
    /// Seven days.
    Week,
    /// 24 hours.
    Day,
    /// 60 minutes.
    Hour,
    /// 60 seconds.
    Minute,
    /// A second.
    Second,
    /// A thousandth of a second.
    Millisecond,
    /// A millionth of a second.
    Microsecond,
}

impl DurationUnit {
    /// The unit in ticks of 100 nanoseconds, as .NET counts.
    #[cfg_attr(not(feature = "sql"), allow(dead_code))]
    pub(crate) fn ticks(self) -> i64 {
        match self {
            DurationUnit::Week => 7 * DurationUnit::Day.ticks(),
            DurationUnit::Day => 24 * DurationUnit::Hour.ticks(),
            DurationUnit::Hour => 60 * DurationUnit::Minute.ticks(),
            DurationUnit::Minute => 60 * DurationUnit::Second.ticks(),
            DurationUnit::Second => 10_000_000,
            DurationUnit::Millisecond => 10_000,
            DurationUnit::Microsecond => 10,
        }
    }
}

/// What a query asks of a JSON document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum JsonFunction {
    /// Whether a list has an element, which is a document too, from `p.tags.contains("rust")`.
    Contains,
    /// The number of elements of a list, from `p.tags.len()`.
    Length,
    /// The value at a path, from `p.details.views` and [`functions::json_value`](super::functions::json_value).
    Value,
    /// The value that an element of a list is, from the `tag` of `p.tags.where_(|tag| tag == "rust")`.
    Element,
    /// The document with another value at a path, from `p.details.views.set(1)`.
    Set,
}

/// Why a query with a [`JsonFunction`] is no SQL for a database.
#[cfg_attr(not(any(feature = "sql", feature = "sea-query")), allow(dead_code))]
pub(crate) const NO_JSON: &str = "a question about a JSON document is not translated for this database";

/// The aggregate function of a [`Node::Aggregate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateFunction {
    /// `COUNT`, from `count()` and `long_count()`.
    Count,
    /// `SUM`, from `sum(selector)`.
    Sum,
    /// `MIN`, from `min(selector)`.
    Min,
    /// `MAX`, from `max(selector)`.
    Max,
    /// `AVG`, from `average(selector)`.
    Average,
    /// The texts of a group in one, from `join_text(selector, separator)`. Its argument is a [`Function::Separated`].
    Join,
}

/// An expression of SQL type `T`, built by the [`expr!`](macro@crate::expr) and
/// [`query!`](macro@crate::query) macros from a closure body.
pub struct Expr<T> {
    node: Node,
    _type: PhantomData<fn() -> T>,
}

impl<T> Expr<T> {
    pub(crate) fn new(node: Node) -> Self {
        Self { node, _type: PhantomData }
    }

    /// The untyped tree of this expression.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::expr;
    /// use linqrs::query::{BinaryOp, Node};
    ///
    /// let adult = expr!(|u: User| u.age >= 18)(&User::columns());
    /// assert!(matches!(adult.node(), Node::Binary(BinaryOp::Ge, ..)));
    /// ```
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Drops the SQL type and returns the untyped tree.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::expr;
    /// use linqrs::query::Node;
    ///
    /// let node = expr!(|u: User| u.name)(&User::columns()).into_node();
    /// assert!(matches!(node, Node::Column { table: None, name: "name", .. }));
    /// ```
    pub fn into_node(self) -> Node {
        self.node
    }
}

impl<T> Clone for Expr<T> {
    fn clone(&self) -> Self {
        Self::new(self.node.clone())
    }
}

impl<T> fmt::Debug for Expr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.node.fmt(f)
    }
}

impl LikeKind {
    /// Builds the `LIKE` pattern for `text`, escaping `\`, `%` and `_` with `\`.
    /// [`LikeKind::Pattern`] returns `text` unchanged.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::query::LikeKind;
    ///
    /// assert_eq!(LikeKind::Contains.pattern("50%"), r"%50\%%");
    /// assert_eq!(LikeKind::StartsWith.pattern("a_b"), r"a\_b%");
    /// assert_eq!(LikeKind::Pattern.pattern("a_%"), "a_%");
    /// ```
    pub fn pattern(self, text: &str) -> String {
        if self == LikeKind::Pattern {
            return text.to_owned();
        }
        let mut escaped = String::with_capacity(text.len() + 2);
        if matches!(self, LikeKind::EndsWith | LikeKind::Contains) {
            escaped.push('%');
        }
        for ch in text.chars() {
            if matches!(ch, '\\' | '%' | '_') {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
        if matches!(self, LikeKind::StartsWith | LikeKind::Contains) {
            escaped.push('%');
        }
        escaped
    }
}

/// A column of SQL type `T`. `#[derive(Entity)]` generates one per field.
pub struct Column<T> {
    name: &'static str,
    table: Option<u8>,
    kind: ValueKind,
    store: StoreType,
    nullable: bool,
    _type: PhantomData<fn() -> T>,
}

impl<T> Column<T> {
    /// The column named `name` in SQL. `#[derive(Entity)]` calls this. The name is not
    /// checked against the table.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::query::Column;
    ///
    /// let age: Column<i32> = Column::new("age");
    /// assert_eq!((age.name(), age.table()), ("age", None));
    /// ```
    pub const fn new(name: &'static str) -> Self
    where
        T: FromRow,
    {
        Self {
            name,
            table: None,
            kind: T::KIND,
            store: T::STORE,
            nullable: T::NULLABLE,
            _type: PhantomData,
        }
    }

    /// The same column in the table at position `table` of a join, or unqualified for
    /// `None`. `#[derive(Entity)]` calls this.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::query::Column;
    ///
    /// let age = Column::<i32>::new("age").in_table(Some(1));
    /// assert_eq!(age.table(), Some(1));
    /// ```
    pub const fn in_table(self, table: Option<u8>) -> Self {
        Self { table, ..self }
    }

    /// The same column, which also has no value where `nullable`, whatever its type says: one of an owned
    /// field that may be missing.
    #[doc(hidden)]
    pub const fn or_missing(self, nullable: bool) -> Self {
        Self { nullable: self.nullable || nullable, ..self }
    }

    #[cfg(feature = "json")]
    pub(crate) fn is_nullable(&self) -> bool {
        self.nullable
    }

    /// The column's name in SQL, unquoted.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// assert_eq!(User::columns().email.name(), "email");
    /// ```
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Sets the column to `value` in `execute_update`, like `SetProperty` in Entity Framework.
    /// In a query closure, write `u.age.set(u.age + 1)`.
    ///
    /// ```no_run
    /// use linqrs::query::{Column, IntoExpr};
    ///
    /// let age = Column::<i32>::new("age");
    /// let assignment = age.set(age.into_expr());
    /// assert_eq!(assignment.column(), "age");
    /// ```
    pub fn set(self, value: Expr<T>) -> Assignment {
        Assignment {
            column: self.name,
            store: self.store,
            value: value.into_node(),
        }
    }

    /// The position of the column's table in a join, or `None` outside joins.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// assert_eq!(User::columns().email.table(), None);
    /// assert_eq!(User::columns_in(Some(2)).email.table(), Some(2));
    /// ```
    pub fn table(&self) -> Option<u8> {
        self.table
    }
}

impl<T> Clone for Column<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Column<T> {}

impl<T> fmt::Debug for Column<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Column").field("table", &self.table).field("name", &self.name).finish()
    }
}

/// Values that are already part of the expression tree: columns and expressions.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no value in a query",
    note = "a navigation of type `Vec<Post>` is a query of its rows, which has a value at its end, as in `b.posts.count()`; to read the entities, use `include(|b| b.posts)`"
)]
pub trait IntoExpr {
    /// The SQL type of the expression.
    type Type;

    /// Converts `self` into an expression of its SQL type.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// # #[derive(Entity)]
    /// # #[entity(table = "orders")]
    /// # struct Order { id: i64, user_id: i64, total: f64 }
    /// use linqrs::query::{Column, IntoExpr, Node};
    ///
    /// let node = Column::<i32>::new("age").into_expr().into_node();
    /// assert!(matches!(node, Node::Column { table: None, name: "age", .. }));
    /// ```
    fn into_expr(self) -> Expr<Self::Type>;
}

impl<T> IntoExpr for Column<T> {
    type Type = T;

    fn into_expr(self) -> Expr<T> {
        Expr::new(Node::Column {
            table: self.table,
            name: self.name,
            kind: self.kind,
            store: self.store,
            nullable: self.nullable,
        })
    }
}

impl<T> IntoExpr for Expr<T> {
    type Type = T;

    fn into_expr(self) -> Expr<T> {
        self
    }
}

/// One `SET column = value` of `execute_update`, made by [`Column::set`].
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    column: &'static str,
    store: StoreType,
    value: Node,
}

impl Assignment {
    #[cfg(feature = "json")]
    pub(crate) fn new(column: &'static str, store: StoreType, value: Node) -> Self {
        Assignment { column, store, value }
    }

    /// What the column holds.
    #[cfg(feature = "sql")]
    pub(crate) fn store(&self) -> StoreType {
        self.store
    }

    /// The column that is set.
    ///
    /// ```no_run
    /// use linqrs::query::{Column, IntoExpr};
    ///
    /// let name = Column::<String>::new("name");
    /// assert_eq!(name.set(name.into_expr()).column(), "name");
    /// ```
    pub fn column(&self) -> &'static str {
        self.column
    }

    /// The new value of the column.
    ///
    /// ```no_run
    /// use linqrs::query::{Column, IntoExpr, Node};
    ///
    /// let name = Column::<String>::new("name");
    /// assert!(matches!(name.set(name.into_expr()).value(), Node::Column { .. }));
    /// ```
    pub fn value(&self) -> &Node {
        &self.value
    }

    /// The same assignment with the value that `change` makes of it.
    #[cfg(feature = "sql")]
    pub(crate) fn map(self, change: impl FnOnce(Node) -> Node) -> Self {
        Self {
            value: change(self.value),
            ..self
        }
    }
}

/// What `set` changes: a column, or a value in the document of one.
#[doc(hidden)]
pub trait SetColumn<T> {
    fn assign(self, value: Expr<T>) -> Assignment;
}

impl<T> SetColumn<T> for Column<T> {
    fn assign(self, value: Expr<T>) -> Assignment {
        self.set(value)
    }
}

/// What the closure of `execute_update` returns: one [`Assignment`], a tuple of up to eight,
/// or any number of them in an array or a `Vec`, such as `vec![u.age.set(0), u.email.set(None)]`.
pub trait Assignments {
    /// The assignments, in order.
    ///
    /// ```no_run
    /// use linqrs::query::{Assignments, Column, IntoExpr};
    ///
    /// let (age, name) = (Column::<i32>::new("age"), Column::<String>::new("name"));
    /// assert_eq!((age.set(age.into_expr()), name.set(name.into_expr())).into_assignments().len(), 2);
    /// ```
    fn into_assignments(self) -> Vec<Assignment>;
}

impl Assignments for Assignment {
    fn into_assignments(self) -> Vec<Assignment> {
        vec![self]
    }
}

impl Assignments for Vec<Assignment> {
    fn into_assignments(self) -> Vec<Assignment> {
        self
    }
}

impl<const N: usize> Assignments for [Assignment; N] {
    fn into_assignments(self) -> Vec<Assignment> {
        self.into()
    }
}

/// `Assignment`, once for each name it is given.
macro_rules! assignment_type {
    ($name:ident) => {
        Assignment
    };
}

macro_rules! impl_assignments {
    ($($name:ident),+) => {
        impl Assignments for ($(assignment_type!($name),)+) {
            fn into_assignments(self) -> Vec<Assignment> {
                let ($($name,)+) = self;
                vec![$($name),+]
            }
        }
    };
}

impl_assignments!(a);
impl_assignments!(a, b);
impl_assignments!(a, b, c);
impl_assignments!(a, b, c, d);
impl_assignments!(a, b, c, d, e);
impl_assignments!(a, b, c, d, e, f);
impl_assignments!(a, b, c, d, e, f, g);
impl_assignments!(a, b, c, d, e, f, g, h);

/// The assignments of an `execute_update` written as statements, like the setter builder of
/// `ExecuteUpdate` in Entity Framework 10. In `query!`, a closure with two parameters,
/// `|u, s| { ... }`, receives one; only the values of `s.set(column, value)` are translated
/// to SQL, so the rest of the body is ordinary Rust, with `if`, `match` and loops:
///
/// ```ignore
/// query!(db.user.where_(|u| u.id == 1).execute_update(|u, s| {
///     s.set(u.age, u.age + 1);
///     if reset_email {
///         s.set(u.email, None);
///     }
/// }))?;
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Setters {
    assignments: Vec<Assignment>,
}

impl Setters {
    /// No assignments yet.
    ///
    /// ```no_run
    /// use linqrs::query::Setters;
    ///
    /// assert!(Setters::new().is_empty());
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets `column` to `value`, like `SetProperty`. It returns the builder, so that calls can
    /// be chained.
    ///
    /// ```no_run
    /// use linqrs::query::{Column, IntoExpr, Setters};
    ///
    /// let (age, name) = (Column::<i32>::new("age"), Column::<String>::new("name"));
    /// let mut setters = Setters::new();
    /// setters.set(age, age.into_expr()).set(name, name.into_expr());
    /// assert_eq!(setters.len(), 2);
    /// ```
    pub fn set<T>(&mut self, column: impl SetColumn<T>, value: Expr<T>) -> &mut Self {
        self.assignments.push(column.assign(value));
        self
    }

    /// The number of assignments.
    ///
    /// ```no_run
    /// use linqrs::query::Setters;
    ///
    /// assert_eq!(Setters::new().len(), 0);
    /// ```
    pub fn len(&self) -> usize {
        self.assignments.len()
    }

    /// Whether nothing is set yet. `execute_update` panics on an empty builder, since an
    /// `UPDATE` needs at least one column.
    ///
    /// ```no_run
    /// use linqrs::query::Setters;
    ///
    /// assert!(Setters::new().is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.assignments.is_empty()
    }
}

impl Assignments for Setters {
    fn into_assignments(self) -> Vec<Assignment> {
        self.assignments
    }
}
