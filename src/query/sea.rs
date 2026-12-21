//! Translation into [`sea_query`], the query builder behind SeaORM.

use sea_query::{Alias, Asterisk, BinOper, Expr as SeaExpr, ExprTrait, Func, Keyword, LikeExpr, Order, Query, SelectStatement};

use super::expr::{BinaryOp, Function, LikeKind, Node};
use super::{Direction, QueryModel, Source, Statement, Translator, Value};

/// Translates queries into [`sea_query::SelectStatement`]. Build the statement with any
/// sea-query backend, such as `PostgresQueryBuilder`, or hand it to SeaORM or
/// `sea-query-binder`.
///
/// ```ignore
/// let statement = query.translate(&SeaQuery);
/// let (sql, values) = statement.build(sea_query::PostgresQueryBuilder);
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct SeaQuery;

impl Translator for SeaQuery {
    type Output = SelectStatement;

    fn translate(&self, statement: Statement<'_>) -> SelectStatement {
        let mut aliases = 0;
        match statement {
            Statement::Select(model) => select(model, &mut aliases),
            Statement::Count(model) if model.is_plain() => {
                let mut query = Query::select();
                query.expr(Func::count(SeaExpr::col(Asterisk)));
                from(&mut query, &model.source, &mut aliases);
                if let Some(filter) = &model.filter {
                    query.and_where(expr(filter));
                }
                query
            }
            Statement::Count(model) => {
                let inner = select(model, &mut aliases);
                let mut query = Query::select();
                query.expr(Func::count(SeaExpr::col(Asterisk))).from_subquery(inner, alias(&mut aliases));
                query
            }
            Statement::Exists(model) => {
                let mut query = Query::select();
                query.expr(SeaExpr::exists(select(model, &mut aliases)));
                query
            }
        }
    }
}

/// sea-query writes `OFFSET` without `LIMIT`, which MySQL and SQLite reject, so a skip
/// without a take uses the largest limit every backend accepts.
const NO_LIMIT: u64 = i64::MAX as u64;

fn alias(aliases: &mut usize) -> Alias {
    let alias = Alias::new(format!("t{aliases}"));
    *aliases += 1;
    alias
}

fn from(query: &mut SelectStatement, source: &Source, aliases: &mut usize) {
    match source {
        Source::Table { name, .. } => {
            query.from(Alias::new(*name));
        }
        Source::Subquery(inner) => {
            let inner = select(inner, aliases);
            query.from_subquery(inner, alias(aliases));
        }
    }
}

fn select(model: &QueryModel, aliases: &mut usize) -> SelectStatement {
    let mut query = Query::select();
    if model.distinct {
        query.distinct();
    }
    match (&model.projection, &model.source) {
        (Some(nodes), _) => {
            query.exprs(nodes.iter().map(expr));
        }
        (None, Source::Table { columns, .. }) => {
            query.columns(columns.iter().map(|column| Alias::new(*column)));
        }
        (None, Source::Subquery(_)) => {
            query.column(Asterisk);
        }
    }
    from(&mut query, &model.source, aliases);
    if let Some(filter) = &model.filter {
        query.and_where(expr(filter));
    }
    for (key, direction) in &model.ordering {
        let order = match direction {
            Direction::Ascending => Order::Asc,
            Direction::Descending => Order::Desc,
        };
        query.order_by_expr(expr(key), order);
    }
    match (model.take, model.skip) {
        (Some(take), _) => {
            query.limit(take);
        }
        (None, Some(_)) => {
            query.limit(NO_LIMIT);
        }
        (None, None) => {}
    }
    if let Some(skip) = model.skip {
        query.offset(skip);
    }
    query
}

fn value(value: &Value) -> SeaExpr {
    match value {
        Value::Null => SeaExpr::Keyword(Keyword::Null),
        Value::Bool(value) => SeaExpr::val(*value),
        Value::Int(value) => SeaExpr::val(*value),
        Value::Float(value) => SeaExpr::val(*value),
        Value::Text(value) => SeaExpr::val(value.clone()),
    }
}

fn binary_operator(op: BinaryOp) -> BinOper {
    match op {
        BinaryOp::Eq => BinOper::Equal,
        BinaryOp::Ne => BinOper::NotEqual,
        BinaryOp::Lt => BinOper::SmallerThan,
        BinaryOp::Le => BinOper::SmallerThanOrEqual,
        BinaryOp::Gt => BinOper::GreaterThan,
        BinaryOp::Ge => BinOper::GreaterThanOrEqual,
        BinaryOp::And => BinOper::And,
        BinaryOp::Or => BinOper::Or,
        BinaryOp::Add => BinOper::Add,
        BinaryOp::Sub => BinOper::Sub,
        BinaryOp::Mul => BinOper::Mul,
        BinaryOp::Div => BinOper::Div,
        BinaryOp::Rem => BinOper::Mod,
    }
}

fn expr(node: &Node) -> SeaExpr {
    match node {
        Node::Column(name) => SeaExpr::col(Alias::new(*name)),
        Node::Value(literal) => value(literal),
        Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), operand, null) | Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), null, operand) if **null == Node::Value(Value::Null) => {
            if *op == BinaryOp::Eq { expr(operand).is_null() } else { expr(operand).is_not_null() }
        }
        Node::Binary(op, left, right) => expr(left).binary(binary_operator(*op), expr(right)),
        Node::Not(operand) => expr(operand).not(),
        Node::Neg(operand) => SeaExpr::cust("0").sub(expr(operand)),
        Node::Like { target, pattern, kind } => match &**pattern {
            Node::Value(Value::Text(text)) => expr(target).like(LikeExpr::new(kind.pattern(text)).escape('\\')),
            pattern => {
                let pattern = expr(pattern);
                let concat = match kind {
                    LikeKind::StartsWith => Func::cust(Alias::new("CONCAT")).arg(pattern).arg(SeaExpr::val("%")),
                    LikeKind::EndsWith => Func::cust(Alias::new("CONCAT")).arg(SeaExpr::val("%")).arg(pattern),
                    LikeKind::Contains => Func::cust(Alias::new("CONCAT")).arg(SeaExpr::val("%")).arg(pattern).arg(SeaExpr::val("%")),
                };
                expr(target).binary(BinOper::Like, concat)
            }
        },
        Node::IsNull { target, negated: false } => expr(target).is_null(),
        Node::IsNull { target, negated: true } => expr(target).is_not_null(),
        Node::In { values, .. } if values.is_empty() => SeaExpr::cust("1 = 0"),
        Node::In { target, values } => expr(target).is_in(values.iter().map(value)),
        Node::Function(function, operand) => {
            let operand = expr(operand);
            match function {
                Function::Lower => Func::lower(operand).into(),
                Function::Upper => Func::upper(operand).into(),
                Function::Length => Func::char_length(operand).into(),
            }
        }
    }
}
