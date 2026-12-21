//! Functions the `expr!` and `query!` macros expand to. Not a stable API.

use super::expr::{BinaryOp, Function, LikeKind, Node};
use super::{Expr, SqlValue};

fn boxed<T>(expr: Expr<T>) -> Box<Node> {
    Box::new(expr.into_node())
}

fn binary<T, R>(op: BinaryOp, left: Expr<T>, right: Expr<T>) -> Expr<R> {
    Expr::new(Node::Binary(op, boxed(left), boxed(right)))
}

pub fn value<T, V: SqlValue<T> + ?Sized>(value: &V) -> Expr<T> {
    Expr::new(Node::Value(value.to_value()))
}

pub fn null<T>() -> Expr<Option<T>> {
    Expr::new(Node::Value(super::Value::Null))
}

pub fn eq<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Eq, left, right)
}

pub fn ne<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Ne, left, right)
}

pub fn lt<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Lt, left, right)
}

pub fn le<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Le, left, right)
}

pub fn gt<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Gt, left, right)
}

pub fn ge<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Ge, left, right)
}

pub fn and(left: Expr<bool>, right: Expr<bool>) -> Expr<bool> {
    binary(BinaryOp::And, left, right)
}

pub fn or(left: Expr<bool>, right: Expr<bool>) -> Expr<bool> {
    binary(BinaryOp::Or, left, right)
}

pub fn not(operand: Expr<bool>) -> Expr<bool> {
    Expr::new(Node::Not(boxed(operand)))
}

pub fn add<T>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Add, left, right)
}

pub fn sub<T>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Sub, left, right)
}

pub fn mul<T>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Mul, left, right)
}

pub fn div<T>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Div, left, right)
}

pub fn rem<T>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Rem, left, right)
}

pub fn neg<T>(operand: Expr<T>) -> Expr<T> {
    Expr::new(Node::Neg(boxed(operand)))
}

fn like(target: Expr<String>, pattern: Expr<String>, kind: LikeKind) -> Expr<bool> {
    Expr::new(Node::Like {
        target: boxed(target),
        pattern: boxed(pattern),
        kind,
    })
}

pub fn starts_with(target: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    like(target, pattern, LikeKind::StartsWith)
}

pub fn ends_with(target: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    like(target, pattern, LikeKind::EndsWith)
}

pub fn contains(target: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    like(target, pattern, LikeKind::Contains)
}

pub fn to_lowercase(operand: Expr<String>) -> Expr<String> {
    Expr::new(Node::Function(Function::Lower, boxed(operand)))
}

pub fn to_uppercase(operand: Expr<String>) -> Expr<String> {
    Expr::new(Node::Function(Function::Upper, boxed(operand)))
}

pub fn len(operand: Expr<String>) -> Expr<usize> {
    Expr::new(Node::Function(Function::Length, boxed(operand)))
}

pub fn is_none<T>(operand: Expr<Option<T>>) -> Expr<bool> {
    Expr::new(Node::IsNull {
        target: boxed(operand),
        negated: false,
    })
}

pub fn is_some<T>(operand: Expr<Option<T>>) -> Expr<bool> {
    Expr::new(Node::IsNull {
        target: boxed(operand),
        negated: true,
    })
}

pub fn is_in<'a, T, V, I>(target: Expr<T>, values: I) -> Expr<bool>
where
    V: SqlValue<T> + 'a,
    I: IntoIterator<Item = &'a V>,
{
    Expr::new(Node::In {
        target: boxed(target),
        values: values.into_iter().map(SqlValue::to_value).collect(),
    })
}
