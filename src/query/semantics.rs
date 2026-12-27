//! What the expressions of a closure mean in SQL, applied when a query is built, so that every
//! translator writes the same.
//!
//! A comparison with `NULL` is neither true nor false in SQL, and a condition that is not true
//! drops the row: `email <> 'x'` and `NOT email = 'x'` both leave out the rows without an email,
//! while `None != Some("x")` holds in Rust, as `null != "x"` does in C#. Entity Framework adds
//! the checks for `NULL` that make up for this, and so does this module.

use super::expr::{AggregateFunction, BinaryOp, Function, Node};
use super::{JoinKind, QueryModel, Source, Value};

/// `node` as the condition of a `WHERE` or `HAVING` clause on the rows of `source`. The clause
/// takes `NULL` for false.
#[track_caller]
pub(crate) fn condition(source: &Source, node: Node) -> Node {
    check(source, &node);
    Nulls::of(source).condition(node).0
}

/// `node` as a value to read, to sort or group by, or to calculate with, on the rows of `source`.
#[track_caller]
pub(crate) fn value(source: &Source, node: Node) -> Node {
    check(source, &node);
    Nulls::of(source).value(node).0
}

/// The expressions of a `select` or of a group's key, each as a [`value`].
#[track_caller]
pub(crate) fn values(source: &Source, nodes: Vec<Node>) -> Vec<Node> {
    let mut values = Vec::with_capacity(nodes.len());
    for node in nodes {
        values.push(value(source, node));
    }
    values
}

/// Whether one of the values that `query` selects is `value`, true or false also for `NULL`.
#[cfg(any(feature = "sql", feature = "sea-query"))]
pub(crate) fn contains(query: QueryModel, value: Value) -> Node {
    Nulls::default().value(in_query(Node::Value(value), query)).0
}

/// Panics when `node` uses a column that the rows of `source` do not have. The database may not
/// report it: SQLite takes a quoted name that is no column for a string.
///
/// Panics also for an aggregate in a subquery whose values all come from the query around it, for
/// SQL takes that for an aggregate over the rows of the outer query.
#[track_caller]
pub(crate) fn check(source: &Source, node: &Node) {
    let (mut missing, mut is_outer) = (None, false);
    node.walk(&mut |node| match node {
        Node::Column { table, name, .. } if !source.has(*table, name) => missing = Some(*name),
        Node::Related { table, path, .. } => missing = missing.or(path[0].foreign().find(|name| !source.has(*table, name))),
        Node::Aggregate(_, Some(argument)) => is_outer |= is_from_outside(argument),
        _ => {}
    });
    if let Some(name) = missing {
        panic!("the query has no column `{name}` here: after `distinct`, a group, a set operation or a join, only the columns that `select` chose before it are left");
    }
    assert!(
        !is_outer,
        "an aggregate in a subquery needs a column of the subquery: SQL calculates one of the outer columns alone over the rows of the outer query"
    );
}

/// Whether `node` has columns, but only of the queries around its own.
fn is_from_outside(node: &Node) -> bool {
    let (mut own, mut outer) = (false, false);
    node.walk(&mut |node| {
        own |= matches!(node, Node::Column { .. } | Node::Related { .. });
        outer |= matches!(node, Node::Outer(_));
    });
    outer && !own
}

/// Whether the outer query can sort the rows of `source`, a subquery, by the `key` that the
/// subquery sorts them by.
pub(crate) fn sorts(source: &Source, key: &Node) -> bool {
    let mut sorts = true;
    key.walk(&mut |node| match node {
        Node::Column { table, name, .. } => sorts &= source.has(*table, name),
        Node::Related { table, path, .. } => sorts &= path[0].foreign().all(|name| source.has(*table, name)),
        Node::Aggregate(..) | Node::Function(Function::Random, _) => sorts = false,
        _ => {}
    });
    sorts
}

/// Whether the one column that `model` selects can be `NULL`.
fn selects_null(model: &QueryModel) -> bool {
    match (&model.projection, &model.source) {
        (Some(nodes), source) => nodes.iter().any(|node| Nulls::of(source).value(node.clone()).1),
        (None, Source::Subquery { query, .. }) => selects_null(query),
        (None, Source::Compound { left, right, .. }) => selects_null(left) || selects_null(right),
        (None, _) => false,
    }
}

/// Whether the value of a subquery can be `NULL`, which it is without a row, unless the one row is an
/// aggregate of all the others.
fn is_null_without_rows(query: &QueryModel) -> bool {
    match query.projection.as_deref() {
        Some([Node::Aggregate(AggregateFunction::Count, _)]) if query.group_by.is_empty() => false,
        Some([Node::Coalesce(value, fallback)]) if matches!(**value, Node::Aggregate(..)) && query.group_by.is_empty() => is_none(fallback),
        _ => true,
    }
}

impl Source {
    /// Whether a row of this source has the column `name` of the table at position `table`.
    fn has(&self, table: Option<u8>, name: &str) -> bool {
        match self {
            // An entity written by hand may use columns that it does not read.
            Source::Table { alias, .. } | Source::Sql { alias, .. } | Source::Elements { alias, .. } => *alias == table,
            Source::Subquery { query, alias } => *alias == table && query.returns(name),
            Source::Join { left, right, .. } => left.has(table, name) || right.has(table, name),
            Source::Compound { left, .. } => table.is_none() && left.returns(name),
        }
    }
}

impl QueryModel {
    /// Whether the query selects a column by the name `name`.
    fn returns(&self, name: &str) -> bool {
        match (&self.projection, &self.source) {
            (Some(nodes), _) => nodes.iter().any(|node| matches!(node, Node::Column { name: found, .. } if *found == name)),
            (None, Source::Table { columns, .. } | Source::Sql { columns, .. }) => columns.contains(&name),
            (None, source) => source.has(None, name),
        }
    }
}

/// Which expressions can be `NULL`. The functions return a node with whether it can be.
#[derive(Default)]
struct Nulls {
    /// Whether the columns belong to a query around this one, whose joins are not known here: those of
    /// every table in a join can be `NULL`.
    is_outer: bool,
    /// The tables of an outer join whose columns are all `NULL` in a row without a match.
    optional: Vec<u8>,
    /// The columns that another part of the condition tests for `NULL`.
    tested: Vec<Node>,
}

impl Nulls {
    fn of(source: &Source) -> Self {
        fn collect(source: &Source, is_optional: bool, tables: &mut Vec<u8>) {
            match source {
                Source::Join { kind, left, right, .. } => {
                    collect(left, is_optional || *kind == JoinKind::Right, tables);
                    collect(right, is_optional || *kind == JoinKind::Left, tables);
                }
                Source::Table { alias: Some(table), .. } | Source::Subquery { alias: Some(table), .. } | Source::Sql { alias: Some(table), .. } | Source::Elements { alias: Some(table), .. } if is_optional => {
                    tables.push(*table);
                }
                _ => {}
            }
        }
        let mut optional = Vec::new();
        collect(source, false, &mut optional);
        Self { optional, ..Self::default() }
    }

    /// The same for the other side of an `AND` or `OR` that has `side` on one: in
    /// `x IS NOT NULL AND ...` and `x IS NULL OR ...`, the rest decides only when `x` is not `NULL`.
    fn beside(&self, op: BinaryOp, side: &Node) -> Self {
        fn collect(op: BinaryOp, node: &Node, tested: &mut Vec<Node>) {
            match node {
                Node::Binary(found, left, right) if *found == op => {
                    collect(op, left, tested);
                    collect(op, right, tested);
                }
                Node::IsNull { target, negated } if *negated == (op == BinaryOp::And) => tested.push((**target).clone()),
                Node::Binary(BinaryOp::Ne, target, none) if op == BinaryOp::And && is_none(none) => tested.push((**target).clone()),
                Node::Binary(BinaryOp::Eq, target, none) if op == BinaryOp::Or && is_none(none) => tested.push((**target).clone()),
                _ => {}
            }
        }
        let mut tested = self.tested.clone();
        collect(op, side, &mut tested);
        Self {
            is_outer: self.is_outer,
            optional: self.optional.clone(),
            tested,
        }
    }

    /// `node` where `NULL` counts as false. It is `NULL` only where Rust and C# say false.
    fn condition(&self, node: Node) -> (Node, bool) {
        match node {
            Node::Binary(op @ (BinaryOp::And | BinaryOp::Or), left, right) => {
                let (on_left, on_right) = (self.beside(op, &right), self.beside(op, &left));
                let ((left, left_null), (right, right_null)) = (on_left.condition(*left), on_right.condition(*right));
                (binary(op, left, right), left_null || right_null)
            }
            Node::Binary(op, left, right) if is_comparison(op) => {
                let ((left, left_null), (right, right_null)) = (self.value(*left), self.value(*right));
                match op {
                    // Written as `IS NULL` and `IS NOT NULL`.
                    BinaryOp::Eq | BinaryOp::Ne if is_none(&left) || is_none(&right) => (binary(op, left, right), false),
                    BinaryOp::Eq if left_null && right_null => {
                        let both = binary(BinaryOp::And, null(&left), null(&right));
                        (binary(BinaryOp::Or, binary(op, left, right), both), true)
                    }
                    BinaryOp::Ne if left_null || right_null => (different(left, left_null, right, right_null), false),
                    _ => (binary(op, left, right), left_null || right_null),
                }
            }
            Node::Not(operand) => (self.negated(*operand), false),
            Node::Like { target, pattern, kind } => {
                let ((target, target_null), (pattern, pattern_null)) = (self.value(*target), self.value(*pattern));
                let (target, pattern) = (Box::new(target), Box::new(pattern));
                (Node::Like { target, pattern, kind }, target_null || pattern_null)
            }
            Node::IsNull { target, negated } => {
                let target = Box::new(self.value(*target).0);
                (Node::IsNull { target, negated }, false)
            }
            Node::In { target, values } => {
                let (target, nullable) = self.value(*target);
                match candidates(values) {
                    (values, true) if nullable && values.is_empty() => (null(&target), false),
                    (values, true) if nullable => {
                        let none = null(&target);
                        (binary(BinaryOp::Or, one_of(target, values), none), false)
                    }
                    (values, _) => {
                        let nullable = nullable && !values.is_empty();
                        (one_of(target, values), nullable)
                    }
                }
            }
            Node::Exists { .. } => (node, false),
            Node::InQuery { target, query } => {
                let ((target, target_null), query_null) = (self.value(*target), selects_null(&query));
                if is_none(&target) {
                    (in_query(target, *query), false)
                } else if target_null && query_null {
                    let both = binary(BinaryOp::And, null(&target), in_query(Node::Value(Value::Null), (*query).clone()));
                    (binary(BinaryOp::Or, in_query(target, *query), both), true)
                } else {
                    (in_query(target, *query), target_null || query_null)
                }
            }
            Node::Case { branches, otherwise } => self.case(branches, *otherwise, Self::condition),
            node => self.value(node),
        }
    }

    /// `node` as a value. A comparison is never `NULL` as one.
    fn value(&self, node: Node) -> (Node, bool) {
        match node {
            Node::Column { table, nullable, .. } => {
                let is_optional = table.is_some_and(|table| self.is_outer || self.optional.contains(&table));
                let nullable = (nullable || is_optional) && !self.tested.contains(&node);
                (node, nullable)
            }
            Node::Related { table, ref path, nullable, .. } => {
                let is_optional = path.iter().any(|hop| hop.is_optional) || table.is_some_and(|table| self.is_outer || self.optional.contains(&table));
                let nullable = (nullable || is_optional) && !self.tested.contains(&node);
                (node, nullable)
            }
            Node::Outer(node) => {
                let outer = Self {
                    is_outer: true,
                    ..Self::default()
                };
                let (node, nullable) = outer.value(*node);
                let node = Node::Outer(Box::new(node));
                let nullable = nullable && !self.tested.contains(&node);
                (node, nullable)
            }
            Node::Subquery(query) => {
                let nullable = is_null_without_rows(&query);
                (Node::Subquery(query), nullable)
            }
            Node::Value(value) => {
                let nullable = value == Value::Null;
                (Node::Value(value), nullable)
            }
            Node::Binary(op @ (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem | BinaryOp::BitAnd | BinaryOp::BitOr), left, right) => {
                let ((left, left_null), (right, right_null)) = (self.value(*left), self.value(*right));
                (binary(op, left, right), left_null || right_null)
            }
            Node::Neg(operand) => {
                let (operand, nullable) = self.value(*operand);
                (Node::Neg(Box::new(operand)), nullable)
            }
            Node::Cast { operand, from, to } => {
                let (operand, nullable) = self.value(*operand);
                (Node::Cast { operand: Box::new(operand), from, to }, nullable)
            }
            // `null` is an empty text for `+` in C#, and so it is in Entity Framework.
            Node::Function(Function::Concat, texts) => {
                let empty = || Node::Value(Value::Text(String::new()));
                let texts = texts.into_iter().map(|text| match self.value(text) {
                    (text, false) => text,
                    (text, true) if is_none(&text) => empty(),
                    (text, true) => Node::Coalesce(Box::new(text), Box::new(empty())),
                });
                (Node::Function(Function::Concat, texts.collect()), false)
            }
            Node::Function(function, args) => {
                let (args, nulls): (Vec<_>, Vec<_>) = args.into_iter().map(|arg| self.value(arg)).unzip();
                // A document may have nothing at a path.
                let is_optional = matches!(function, Function::Json(super::JsonFunction::Value | super::JsonFunction::Element, _) | Function::Find);
                (Node::Function(function, args), is_optional || nulls.contains(&true))
            }
            Node::Aggregate(function, Some(argument)) => {
                let (argument, nullable) = self.value(*argument);
                (Node::Aggregate(function, Some(Box::new(argument))), nullable && function != AggregateFunction::Count)
            }
            Node::Aggregate(function, None) => (Node::Aggregate(function, None), false),
            Node::Coalesce(value, fallback) => {
                let ((value, value_null), (fallback, fallback_null)) = (self.value(*value), self.value(*fallback));
                (Node::Coalesce(Box::new(value), Box::new(fallback)), value_null && fallback_null)
            }
            Node::Case { branches, otherwise } => self.case(branches, *otherwise, Self::value),
            condition => (self.definite(condition), false),
        }
    }

    fn case(&self, branches: Vec<(Node, Node)>, otherwise: Node, read: fn(&Self, Node) -> (Node, bool)) -> (Node, bool) {
        let (otherwise, mut nullable) = read(self, otherwise);
        let branches = branches.into_iter().map(|(condition, value)| {
            let (value, value_null) = read(self, value);
            nullable |= value_null;
            (self.condition(condition).0, value)
        });
        let branches = branches.collect();
        (Node::Case { branches, otherwise: Box::new(otherwise) }, nullable)
    }

    /// The condition `node`, false instead of `NULL`.
    fn definite(&self, node: Node) -> Node {
        match self.condition(node) {
            (node, false) => node,
            (node, true) => Node::Coalesce(Box::new(node), Box::new(Node::Value(Value::Bool(false)))),
        }
    }

    /// `!node`, which is never `NULL`.
    fn negated(&self, node: Node) -> Node {
        match node {
            Node::Binary(BinaryOp::Eq, left, right) => {
                let ((left, left_null), (right, right_null)) = (self.value(*left), self.value(*right));
                if (left_null || right_null) && !is_none(&left) && !is_none(&right) {
                    different(left, left_null, right, right_null)
                } else {
                    not(binary(BinaryOp::Eq, left, right))
                }
            }
            Node::In { target, values } => {
                let (target, nullable) = self.value(*target);
                let (values, has_null) = candidates(values);
                if !nullable || (values.is_empty() && !has_null) {
                    return not(one_of(target, values));
                }
                let (is_null, is_empty) = (Node::IsNull { target: Box::new(target.clone()), negated: has_null }, values.is_empty());
                match (has_null, is_empty) {
                    (true, true) => is_null,
                    (true, false) => binary(BinaryOp::And, not(one_of(target, values)), is_null),
                    (false, _) => binary(BinaryOp::Or, not(one_of(target, values)), is_null),
                }
            }
            Node::Exists { query, negated } => Node::Exists { query, negated: !negated },
            node => not(self.definite(node)),
        }
    }
}

/// `left != right`, of which at least one can be `NULL`.
fn different(left: Node, left_null: bool, right: Node, right_null: bool) -> Node {
    let (no_left, no_right) = (null(&left), null(&right));
    let some = |node: &Node| Node::IsNull {
        target: Box::new(node.clone()),
        negated: true,
    };
    let any = binary(BinaryOp::Or, some(&left), some(&right));
    let unequal = binary(BinaryOp::Ne, left, right);
    match (left_null, right_null) {
        (true, false) => binary(BinaryOp::Or, unequal, no_left),
        (false, true) => binary(BinaryOp::Or, unequal, no_right),
        _ => binary(BinaryOp::And, binary(BinaryOp::Or, binary(BinaryOp::Or, unequal, no_left), no_right), any),
    }
}

/// The candidates of an `IN` that are not `NULL`, and whether there was one that is.
fn candidates(mut values: Vec<Value>) -> (Vec<Value>, bool) {
    let all = values.len();
    values.retain(|value| *value != Value::Null);
    let has_null = values.len() < all;
    (values, has_null)
}

fn one_of(target: Node, values: Vec<Value>) -> Node {
    Node::In { target: Box::new(target), values }
}

fn in_query(target: Node, query: QueryModel) -> Node {
    Node::InQuery {
        target: Box::new(target),
        query: Box::new(query),
    }
}

fn null(node: &Node) -> Node {
    Node::IsNull {
        target: Box::new(node.clone()),
        negated: false,
    }
}

fn is_none(node: &Node) -> bool {
    *node == Node::Value(Value::Null)
}

fn is_comparison(op: BinaryOp) -> bool {
    matches!(op, BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge)
}

fn binary(op: BinaryOp, left: Node, right: Node) -> Node {
    Node::Binary(op, Box::new(left), Box::new(right))
}

fn not(operand: Node) -> Node {
    Node::Not(Box::new(operand))
}
