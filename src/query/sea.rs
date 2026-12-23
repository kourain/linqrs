//! Translation into [`sea_query`], the query builder behind SeaORM.

use sea_query::{
    Alias, Asterisk, BinOper, CaseStatement, Expr as SeaExpr, ExprTrait, Func, IntoIden, JoinType, Keyword, LikeExpr, Order, Query, SelectStatement, TableRef,
    UnionType,
};

use super::expr::{AggregateFunction, BinaryOp, Function, LikeKind, Node};
use super::{Direction, JoinKind, NumberType, QueryModel, RawSql, SetOperator, Source, SqlPart, Statement, Translator, Value, semantics};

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
            Statement::Count(model) => {
                let mut query = Query::select();
                query.expr(Func::count(SeaExpr::col(Asterisk)));
                over(&mut query, model, &mut aliases);
                query
            }
            Statement::Exists(model) => {
                let mut query = Query::select();
                query.expr(SeaExpr::exists(select(model, &mut aliases)));
                query
            }
            Statement::NotExists(model) => {
                let mut query = Query::select();
                query.expr(SeaExpr::exists(select(model, &mut aliases)).not());
                query
            }
            Statement::Aggregate { model, expression } => {
                let mut query = Query::select();
                query.expr(expr(expression));
                over(&mut query, model, &mut aliases);
                query
            }
            Statement::Contains { model, value: Value::Null } => {
                // `NULL IN (...)` is never true, while set operators take `NULL` for a value.
                let mut null = Query::select();
                null.expr(value(&Value::Null));
                let mut rows = operand(model, &mut aliases);
                rows.union(UnionType::Intersect, null);
                let mut query = Query::select();
                query.expr(SeaExpr::exists(rows));
                query
            }
            Statement::Contains { model, value: candidate } => {
                let found = value(candidate).in_subquery(select(model, &mut aliases));
                let mut query = Query::select();
                if semantics::selects_null(model) {
                    // `IN` is `NULL` when it finds no equal value among some that are `NULL`.
                    query.expr(Func::coalesce([found, value(&Value::Bool(false))]));
                } else {
                    query.expr(found);
                }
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

fn join_alias(position: u8) -> Alias {
    Alias::new(format!("j{position}"))
}

/// The `FROM` clause of a count or an aggregate: the query's own source and filter when it
/// is plain, otherwise the whole query as a subquery.
fn over(query: &mut SelectStatement, model: &QueryModel, aliases: &mut usize) {
    if model.is_plain() {
        from(query, &model.source, aliases);
        if let Some(filter) = &model.filter {
            query.and_where(expr(filter));
        }
    } else {
        let inner = select(model, aliases);
        query.from_subquery(inner, alias(aliases));
    }
}

fn from(query: &mut SelectStatement, source: &Source, aliases: &mut usize) {
    match source {
        Source::Table { name, alias: None, .. } => {
            query.from(Alias::new(*name));
        }
        Source::Table { name, alias: Some(position), .. } => {
            query.from_as(Alias::new(*name), join_alias(*position));
        }
        Source::Subquery { query: inner, alias: position } => {
            let inner = select(inner, aliases);
            let name = match position {
                Some(position) => join_alias(*position),
                None => alias(aliases),
            };
            query.from_subquery(inner, name);
        }
        Source::Join { kind, left, right, on } => {
            from(query, left, aliases);
            join(query, *kind, right, on.as_ref(), aliases);
        }
        Source::Compound { operator, left, right } => {
            let mut combined = operand(left, aliases);
            let union_type = match operator {
                SetOperator::Union => UnionType::Distinct,
                SetOperator::UnionAll => UnionType::All,
                SetOperator::Intersect => UnionType::Intersect,
                SetOperator::Except => UnionType::Except,
            };
            let right = operand(right, aliases);
            combined.union(union_type, right);
            query.from_subquery(combined, alias(aliases));
        }
        Source::Sql { sql, columns, named, alias } => {
            query.from(written(sql, columns, *named, *alias));
        }
    }
}

/// SQL written by hand as a table: a function without a name is only its argument in parentheses.
fn written(sql: &RawSql, columns: &[&str], named: bool, alias: Option<u8>) -> TableRef {
    let position = alias.unwrap_or(0);
    let sql = raw(&sql.subquery(position, (!named).then_some(columns)));
    TableRef::FunctionCall(Func::cust(Alias::new("")).arg(sql), join_alias(position).into_iden())
}

/// The text and values of `sql`. sea-query puts values into text where it finds the placeholder of
/// the backend, `?` or `$1`, but the backend is not known here. So both are there, and one of them is
/// in a comment: PostgreSQL ends the first one at the second `*/`, for its comments nest, while MySQL
/// and SQLite end it at the first and have another one after the text, from `--` to the line's end.
fn raw(sql: &RawSql) -> SeaExpr {
    let mut parts: Vec<SeaExpr> = Vec::new();
    for part in sql.parts() {
        parts.push(match part {
            SqlPart::Text(text) => SeaExpr::cust(text.clone()),
            SqlPart::Param(param) => value(param),
        });
    }
    let count = parts.len();
    if count == 1 {
        return parts.remove(0);
    }
    let numbers: String = (1..=count).map(|number| format!(" ${number}")).collect();
    parts.extend([SeaExpr::cust("--"), SeaExpr::cust("*/")]);
    SeaExpr::cust_with_exprs(format!("/* /* */ {}? ${}{numbers}\n", "? ".repeat(count), count + 2), parts)
}

fn join(query: &mut SelectStatement, kind: JoinKind, right: &Source, on: Option<&Node>, aliases: &mut usize) {
    let join_type = match kind {
        JoinKind::Inner => JoinType::InnerJoin,
        JoinKind::Left => JoinType::LeftJoin,
        JoinKind::Right => JoinType::RightJoin,
        JoinKind::Cross => JoinType::CrossJoin,
    };
    // A cross join has no condition; sea-query still asks for one and leaves it out.
    let condition = on.map(expr).unwrap_or_else(|| SeaExpr::cust("1 = 1"));
    match right {
        Source::Table { name, alias: Some(position), .. } => {
            query.join_as(join_type, Alias::new(*name), join_alias(*position), condition);
        }
        Source::Subquery { query: inner, alias: Some(position) } => {
            let inner = select(inner, aliases);
            // sea-query writes `ON` for every subquery join, which a cross join rejects, so
            // a cross join with a subquery is an inner join on a condition that always holds.
            let join_type = if kind == JoinKind::Cross { JoinType::InnerJoin } else { join_type };
            query.join_subquery(join_type, inner, join_alias(*position), condition);
        }
        Source::Sql { sql, columns, named, alias } => {
            query.join(join_type, written(sql, columns, *named, *alias), condition);
        }
        _ => unreachable!("the right side of a join has an alias"),
    }
}

/// One side of a set operator. SQLite allows no `ORDER BY` or `LIMIT` there, so a query with
/// them becomes a subquery.
fn operand(model: &QueryModel, aliases: &mut usize) -> SelectStatement {
    if model.ordering.is_empty() && !model.is_paged() {
        return select(model, aliases);
    }
    let inner = select(model, aliases);
    let mut query = Query::select();
    query.column(Asterisk).from_subquery(inner, alias(aliases));
    query
}

fn all_columns(query: &mut SelectStatement, source: &Source) {
    match source {
        Source::Table { columns, alias: None, .. } | Source::Sql { columns, alias: None, .. } => {
            query.columns(columns.iter().map(|column| Alias::new(*column)));
        }
        Source::Table { columns, alias: Some(position), .. } | Source::Sql { columns, alias: Some(position), .. } => {
            query.columns(columns.iter().map(|column| (join_alias(*position), Alias::new(*column))));
        }
        Source::Subquery { alias: Some(position), .. } => {
            query.column((join_alias(*position), Asterisk));
        }
        Source::Join { left, right, .. } => {
            all_columns(query, left);
            all_columns(query, right);
        }
        Source::Subquery { alias: None, .. } | Source::Compound { .. } => {
            query.column(Asterisk);
        }
    }
}

fn select(model: &QueryModel, aliases: &mut usize) -> SelectStatement {
    let model = &*model.qualified();
    let mut query = Query::select();
    if model.distinct {
        query.distinct();
    }
    match &model.projection {
        Some(nodes) => {
            query.exprs(nodes.iter().map(expr));
        }
        None => all_columns(&mut query, &model.source),
    }
    from(&mut query, &model.source, aliases);
    if let Some(filter) = &model.filter {
        query.and_where(expr(filter));
    }
    if !model.group_by.is_empty() {
        query.add_group_by(model.group_by.iter().map(expr));
    }
    if let Some(having) = &model.having {
        query.and_having(expr(having));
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
        Value::Blob(value) => SeaExpr::val(value.clone()),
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
        BinaryOp::BitAnd => BinOper::BitAnd,
        BinaryOp::BitOr => BinOper::BitOr,
    }
}

fn function(function: Function, args: &[Node]) -> SeaExpr {
    let mut args = args.iter().map(expr);
    let name = match function {
        Function::Lower => return Func::lower(args.next().expect("one argument")).into(),
        Function::Upper => return Func::upper(args.next().expect("one argument")).into(),
        Function::Length => return Func::char_length(args.next().expect("one argument")).into(),
        Function::Abs => return Func::abs(args.next().expect("one argument")).into(),
        Function::Random => return Func::random().into(),
        Function::Trim => "TRIM",
        Function::TrimStart => "LTRIM",
        Function::TrimEnd => "RTRIM",
        Function::Replace => "REPLACE",
        Function::Substring => "SUBSTR",
        Function::Round => "ROUND",
        Function::Floor => "FLOOR",
        Function::Ceiling => "CEILING",
        Function::Sqrt => "SQRT",
        Function::Power => "POWER",
    };
    Func::cust(Alias::new(name)).args(args).into()
}

fn aggregate(function: AggregateFunction, argument: Option<&Node>) -> SeaExpr {
    let argument = argument.map(expr).unwrap_or_else(|| SeaExpr::col(Asterisk));
    match function {
        AggregateFunction::Count => Func::count(argument),
        AggregateFunction::Sum => Func::sum(argument),
        AggregateFunction::Min => Func::min(argument),
        AggregateFunction::Max => Func::max(argument),
        AggregateFunction::Average => Func::avg(argument),
    }
    .into()
}

fn expr(node: &Node) -> SeaExpr {
    match node {
        Node::Column { table: None, name, .. } => SeaExpr::col(Alias::new(*name)),
        Node::Column { table: Some(table), name, .. } => SeaExpr::col((join_alias(*table), Alias::new(*name))),
        Node::Value(literal) => value(literal),
        Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), operand, null) | Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), null, operand) if **null == Node::Value(Value::Null) => {
            if *op == BinaryOp::Eq { expr(operand).is_null() } else { expr(operand).is_not_null() }
        }
        Node::Binary(op, left, right) => expr(left).binary(binary_operator(*op), expr(right)),
        Node::Not(operand) => expr(operand).not(),
        Node::Neg(operand) => SeaExpr::cust("0").sub(expr(operand)),
        Node::Like { target, pattern, kind } => match (&**pattern, kind) {
            (Node::Value(Value::Text(text)), LikeKind::Pattern) => expr(target).like(LikeExpr::new(text.clone())),
            (Node::Value(Value::Text(text)), _) => expr(target).like(LikeExpr::new(kind.pattern(text)).escape('\\')),
            (pattern, LikeKind::Pattern) => expr(target).binary(BinOper::Like, expr(pattern)),
            (pattern, _) => {
                let pattern = expr(pattern);
                let concat = match kind {
                    LikeKind::StartsWith => Func::cust(Alias::new("CONCAT")).arg(pattern).arg(SeaExpr::val("%")),
                    LikeKind::EndsWith => Func::cust(Alias::new("CONCAT")).arg(SeaExpr::val("%")).arg(pattern),
                    _ => Func::cust(Alias::new("CONCAT")).arg(SeaExpr::val("%")).arg(pattern).arg(SeaExpr::val("%")),
                };
                expr(target).binary(BinOper::Like, concat)
            }
        },
        Node::IsNull { target, negated: false } => expr(target).is_null(),
        Node::IsNull { target, negated: true } => expr(target).is_not_null(),
        Node::In { values, .. } if values.is_empty() => SeaExpr::cust("1 = 0"),
        Node::In { target, values } => expr(target).is_in(values.iter().map(value)),
        Node::Function(name, args) => function(*name, args),
        Node::Aggregate(function, argument) => aggregate(*function, argument.as_deref()),
        Node::Cast { operand, from, to } if from == to => expr(operand),
        Node::Cast { operand, to, .. } => {
            // The names of the SQL standard, since the backend is not known yet.
            let name = match to {
                NumberType::SmallInt => "SMALLINT",
                NumberType::Integer => "INTEGER",
                NumberType::BigInt => "BIGINT",
                NumberType::Real => "REAL",
                NumberType::Double => "DOUBLE PRECISION",
                NumberType::Decimal => "DECIMAL",
            };
            expr(operand).cast_as(Alias::new(name))
        }
        Node::Coalesce(node, fallback) => Func::coalesce([expr(node), expr(fallback)]).into(),
        Node::Case { branches, otherwise } => {
            let mut case = CaseStatement::new();
            for (condition, result) in branches {
                case = case.case(expr(condition), expr(result));
            }
            case.finally(expr(otherwise)).into()
        }
    }
}
