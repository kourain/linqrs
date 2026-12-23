use std::fmt;
use std::marker::PhantomData;

use super::{FromRow, Value, ValueKind};

/// The untyped expression tree that a [`Dialect`](super::Dialect) renders as SQL.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Node {
    /// A column, by its SQL name. Rendered as a quoted identifier.
    Column {
        /// The position of the column's table in a join, rendered as the alias `j0`, `j1`
        /// and so on. `None` outside joins, where the column is not qualified.
        table: Option<u8>,
        /// The column's name in SQL.
        name: &'static str,
        /// How the values compare on a database that stores them as text.
        kind: ValueKind,
        /// Whether the column can be `NULL`, which it can when its Rust type is an `Option`.
        nullable: bool,
    },
    /// A value captured from Rust, bound as a query parameter. A literal `None` becomes
    /// [`Value::Null`], and `==` or `!=` against it renders as `IS NULL` or `IS NOT NULL`.
    Value(Value),
    /// `left op right`, from a Rust binary operator such as `==`, `&&` or `+`.
    Binary(BinaryOp, Box<Node>, Box<Node>),
    /// `NOT operand`, from `!`.
    Not(Box<Node>),
    /// `-operand`, from unary `-`.
    Neg(Box<Node>),
    /// `target LIKE pattern`, from `starts_with`, `ends_with` or `contains` on a string.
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
            nullable: false,
        }
    }

    /// Calls `visit` with this node and every node below it.
    pub(crate) fn walk(&self, visit: &mut dyn FnMut(&Node)) {
        visit(self);
        match self {
            Node::Column { .. } | Node::Value(_) | Node::Aggregate(_, None) => {}
            Node::Binary(_, left, right) | Node::Coalesce(left, right) | Node::Like { target: left, pattern: right, .. } => {
                left.walk(visit);
                right.walk(visit);
            }
            Node::Not(operand) | Node::Neg(operand) | Node::Cast { operand, .. } | Node::Aggregate(_, Some(operand)) => operand.walk(visit),
            Node::IsNull { target, .. } | Node::In { target, .. } => target.walk(visit),
            Node::Function(_, args) => args.iter().for_each(|arg| arg.walk(visit)),
            Node::Case { branches, otherwise } => {
                for (condition, value) in branches {
                    condition.walk(visit);
                    value.walk(visit);
                }
                otherwise.walk(visit);
            }
        }
    }

    /// Qualifies the columns of this node and of every node below it that are not qualified with the
    /// table at `position`.
    #[cfg(any(feature = "sql", feature = "sea-query"))]
    pub(crate) fn qualify(&mut self, position: u8) {
        match self {
            Node::Column { table, .. } => *table = table.or(Some(position)),
            Node::Value(_) | Node::Aggregate(_, None) => {}
            Node::Binary(_, left, right) | Node::Coalesce(left, right) | Node::Like { target: left, pattern: right, .. } => {
                left.qualify(position);
                right.qualify(position);
            }
            Node::Not(operand) | Node::Neg(operand) | Node::Cast { operand, .. } | Node::Aggregate(_, Some(operand)) => operand.qualify(position),
            Node::IsNull { target, .. } | Node::In { target, .. } => target.qualify(position),
            Node::Function(_, args) => args.iter_mut().for_each(|arg| arg.qualify(position)),
            Node::Case { branches, otherwise } => {
                for (condition, value) in branches {
                    condition.qualify(position);
                    value.qualify(position);
                }
                otherwise.qualify(position);
            }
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
    /// `+`, from `+`.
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

/// Rust types of numbers that a query closure can convert into each other, with `u.age as f64`
/// or `f64::from(u.age)`.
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

/// The `LIKE` pattern built from `starts_with`, `ends_with` or `contains`.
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
    /// A random number without arguments, from `shuffle`: `RANDOM()` on PostgreSQL and
    /// SQLite, `RAND()` on MySQL.
    Random,
}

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
    value: Node,
}

impl Assignment {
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
    pub fn set<T>(&mut self, column: Column<T>, value: Expr<T>) -> &mut Self {
        self.assignments.push(column.set(value));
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
