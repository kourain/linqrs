use std::fmt;
use std::marker::PhantomData;

use super::Value;

/// The untyped expression tree that a [`Dialect`](super::Dialect) renders as SQL.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Node {
    /// A column of the queried table, by its SQL name. Rendered as a quoted identifier.
    Column(&'static str),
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
    /// A call to a scalar SQL function with one argument.
    Function(Function, Box<Node>),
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
}

/// The `LIKE` pattern built from `starts_with`, `ends_with` or `contains`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeKind {
    /// `text%`, from `starts_with`.
    StartsWith,
    /// `%text`, from `ends_with`.
    EndsWith,
    /// `%text%`, from `contains`.
    Contains,
}

/// The scalar SQL function of a [`Node::Function`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    /// `LOWER(text)`, from `to_lowercase()`.
    Lower,
    /// `UPPER(text)`, from `to_uppercase()`.
    Upper,
    /// The number of characters in a string, from `len()`: `LENGTH` on PostgreSQL and
    /// SQLite, `CHAR_LENGTH` on MySQL. Rust's `len()` counts bytes instead.
    Length,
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
    pub fn node(&self) -> &Node {
        &self.node
    }

    /// Drops the SQL type and returns the untyped tree.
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
    pub fn pattern(self, text: &str) -> String {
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
    _type: PhantomData<fn() -> T>,
}

impl<T> Column<T> {
    /// The column named `name` in SQL. `#[derive(Entity)]` calls this. The name is not
    /// checked against the table.
    pub const fn new(name: &'static str) -> Self {
        Self { name, _type: PhantomData }
    }

    /// The column's name in SQL, unquoted.
    pub fn name(&self) -> &'static str {
        self.name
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
        f.debug_tuple("Column").field(&self.name).finish()
    }
}

/// Values that are already part of the expression tree: columns and expressions.
pub trait IntoExpr {
    /// The SQL type of the expression.
    type Type;

    /// Converts `self` into an expression of its SQL type.
    fn into_expr(self) -> Expr<Self::Type>;
}

impl<T> IntoExpr for Column<T> {
    type Type = T;

    fn into_expr(self) -> Expr<T> {
        Expr::new(Node::Column(self.name))
    }
}

impl<T> IntoExpr for Expr<T> {
    type Type = T;

    fn into_expr(self) -> Expr<T> {
        self
    }
}
