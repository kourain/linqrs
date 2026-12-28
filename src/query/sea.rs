//! Translation into [`sea_query`], the query builder behind SeaORM.

use sea_query::{
    Alias, Asterisk, BinOper, CaseStatement, Expr as SeaExpr, ExprTrait, Func, FunctionCall, IntoIden, IntoTableRef, JoinType, Keyword, LikeExpr, Order, Query, SelectStatement,
    TableRef, UnionType,
};

use super::expr::{AggregateFunction, BinaryOp, Function, LikeKind, NO_DATE_MATH, NO_JSON, Node};
use super::joins::UNJOINED;
use super::scope::Scopes;
use super::table_name::split;
use super::{DatePart, Direction, JoinKind, NumberType, QueryModel, RawSql, SetOperator, Source, SqlPart, Statement, Translator, Value, semantics};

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

/// The table `name`, in its schema if it has one: which database this is for is not known yet.
fn table(name: &str) -> TableRef {
    match split(name) {
        (Some(schema), table) => (Alias::new(schema), Alias::new(table)).into_table_ref(),
        (None, table) => Alias::new(table).into_table_ref(),
    }
}

impl Translator for SeaQuery {
    type Output = SelectStatement;

    fn translate(&self, statement: Statement<'_>) -> SelectStatement {
        let mut builder = Builder::default();
        statement.joined(|statement| match statement {
            Statement::Select(model) => builder.select(model, false),
            Statement::Count(model) => builder.select(&model.clone().aggregated(Node::Aggregate(AggregateFunction::Count, None)), false),
            Statement::Aggregate { model, expression } => builder.select(&model.clone().aggregated(expression.clone()), false),
            Statement::Exists(model) => builder.expression(&Node::Exists {
                query: Box::new(model.clone()),
                negated: false,
            }),
            Statement::NotExists(model) => builder.expression(&Node::Exists {
                query: Box::new(model.clone()),
                negated: true,
            }),
            Statement::Contains { model, value } => builder.expression(&semantics::contains(model.clone(), value.clone())),
        })
    }
}

/// sea-query writes `OFFSET` without `LIMIT`, which MySQL and SQLite reject, so a skip
/// without a take uses the largest limit every backend accepts.
const NO_LIMIT: u64 = i64::MAX as u64;

/// SQL written by hand as a table: a function without a name is only its argument in parentheses.
fn written(sql: &RawSql, columns: &[&str], named: bool, position: Option<u8>, name: Alias) -> TableRef {
    let sql = raw(&sql.subquery(position.unwrap_or(0), (!named).then_some(columns)));
    TableRef::FunctionCall(Func::cust(Alias::new("")).arg(sql), name.into_iden())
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

/// Builds the parts of one statement.
#[derive(Default)]
struct Builder {
    scopes: Scopes,
}

impl Builder {
    /// The statement that returns the value of `node`.
    fn expression(&mut self, node: &Node) -> SelectStatement {
        let mut query = Query::select();
        query.expr(self.expr(node));
        query
    }

    /// The name of the table at `position` of the query, which needs one.
    fn table_name(&mut self, position: Option<u8>) -> Alias {
        Alias::new(self.scopes.table(position).unwrap_or_else(|| self.scopes.alias()))
    }

    fn from(&mut self, query: &mut SelectStatement, source: &Source) {
        match source {
            Source::Table { name, alias, .. } => {
                match self.scopes.table(*alias) {
                    Some(alias) => query.from(table(name).alias(Alias::new(alias))),
                    None => query.from(table(name)),
                };
            }
            Source::Subquery { query: inner, alias } => {
                let inner = self.select(inner, false);
                query.from_subquery(inner, self.table_name(*alias));
            }
            Source::Join { kind, left, right, on } => {
                self.from(query, left);
                self.join(query, *kind, right, on.as_ref());
            }
            Source::Compound { operator, left, right } => {
                let mut combined = self.operand(left, false);
                let union_type = match operator {
                    SetOperator::Union => UnionType::Distinct,
                    SetOperator::UnionAll => UnionType::All,
                    SetOperator::Intersect => UnionType::Intersect,
                    SetOperator::Except => UnionType::Except,
                };
                let right = self.operand(right, false);
                combined.union(union_type, right);
                query.from_subquery(combined, self.table_name(None));
            }
            Source::Sql { sql, columns, named, alias } => {
                query.from(written(sql, columns, *named, *alias, self.table_name(*alias)));
            }
            Source::Elements { .. } => panic!("{NO_JSON}"),
        }
    }

    fn join(&mut self, query: &mut SelectStatement, kind: JoinKind, right: &Source, on: Option<&Node>) {
        let join_type = match kind {
            JoinKind::Inner => JoinType::InnerJoin,
            JoinKind::Left => JoinType::LeftJoin,
            JoinKind::Right => JoinType::RightJoin,
            JoinKind::Cross => JoinType::CrossJoin,
        };
        // A cross join has no condition; sea-query still asks for one and leaves it out.
        let condition = |builder: &mut Self| on.map(|on| builder.expr(on)).unwrap_or_else(|| SeaExpr::cust("1 = 1"));
        match right {
            Source::Table { name, alias, .. } => {
                let alias = self.table_name(*alias);
                query.join(join_type, table(name).alias(alias), condition(self));
            }
            Source::Subquery { query: inner, alias } => {
                let inner = self.select(inner, false);
                let alias = self.table_name(*alias);
                // sea-query writes `ON` for every subquery join, which a cross join rejects, so
                // a cross join with a subquery is an inner join on a condition that always holds.
                let join_type = if kind == JoinKind::Cross { JoinType::InnerJoin } else { join_type };
                query.join_subquery(join_type, inner, alias, condition(self));
            }
            Source::Sql { sql, columns, named, alias } => {
                let table = written(sql, columns, *named, *alias, self.table_name(*alias));
                query.join(join_type, table, condition(self));
            }
            Source::Elements { .. } => panic!("{NO_JSON}"),
            Source::Join { .. } | Source::Compound { .. } => unreachable!("the right side of a join has an alias"),
        }
    }

    /// One side of a set operator. SQLite allows no `ORDER BY` or `LIMIT` there, so a query with
    /// them becomes a subquery.
    fn operand(&mut self, model: &QueryModel, is_subquery: bool) -> SelectStatement {
        let inner = self.select(model, is_subquery);
        if model.ordering.is_empty() && !model.is_paged() {
            return inner;
        }
        let mut query = Query::select();
        query.column(Asterisk).from_subquery(inner, Alias::new(self.scopes.alias()));
        query
    }

    /// Every column of a table or subquery.
    fn all_columns(&mut self, query: &mut SelectStatement, table: &Source) {
        match table {
            Source::Table { columns, alias, .. } | Source::Sql { columns, alias, .. } => {
                for column in *columns {
                    query.expr(self.column(*alias, column));
                }
            }
            Source::Subquery { alias, .. } => self.all_of(query, *alias),
            Source::Compound { .. } | Source::Join { .. } | Source::Elements { .. } => self.all_of(query, None),
        }
    }

    /// `*`, of the subquery at `position` in a join.
    fn all_of(&mut self, query: &mut SelectStatement, position: Option<u8>) {
        match self.scopes.qualifier(position) {
            Some(name) => query.column((Alias::new(name), Asterisk)),
            None => query.column(Asterisk),
        };
    }

    fn column(&mut self, position: Option<u8>, name: &str) -> SeaExpr {
        match self.scopes.qualifier(position) {
            Some(table) => SeaExpr::col((Alias::new(table), Alias::new(name))),
            None => SeaExpr::col(Alias::new(name)),
        }
    }

    /// The rows of a query, which `is_subquery` tells to be in an expression.
    fn select(&mut self, model: &QueryModel, is_subquery: bool) -> SelectStatement {
        let around = self.scopes.enter(&model.source, is_subquery);
        let mut query = Query::select();
        if model.distinct {
            query.distinct();
        }
        match &model.projection {
            Some(nodes) if nodes.is_empty() => {
                query.expr(SeaExpr::cust("1"));
            }
            Some(nodes) => {
                query.exprs(self.exprs(nodes));
            }
            None => model.returned().into_iter().for_each(|table| self.all_columns(&mut query, table)),
        }
        self.from(&mut query, &model.source);
        if let Some(filter) = &model.filter {
            query.and_where(self.expr(filter));
        }
        if !model.group_by.is_empty() {
            query.add_group_by(self.exprs(&model.group_by));
        }
        if let Some(having) = &model.having {
            query.and_having(self.expr(having));
        }
        for (key, direction) in &model.ordering {
            let order = match direction {
                Direction::Ascending => Order::Asc,
                Direction::Descending => Order::Desc,
            };
            query.order_by_expr(self.expr(key), order);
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
        self.scopes.leave(around);
        query
    }

    fn exprs(&mut self, nodes: &[Node]) -> Vec<SeaExpr> {
        nodes.iter().map(|node| self.expr(node)).collect()
    }

    fn function(&mut self, function: Function, args: &[Node]) -> SeaExpr {
        let mut args = self.exprs(args).into_iter();
        let name = match function {
            Function::Lower => return Func::lower(args.next().expect("one argument")).into(),
            Function::Upper => return Func::upper(args.next().expect("one argument")).into(),
            Function::Length => return Func::char_length(args.next().expect("one argument")).into(),
            Function::Abs => return Func::abs(args.next().expect("one argument")).into(),
            Function::Random => return Func::random().into(),
            Function::DateMath(..) => panic!("{NO_DATE_MATH}"),
            Function::Json(..) => panic!("{NO_JSON}"),
            Function::Find => {
                let (text, part) = (args.next().expect("a text"), args.next().expect("another one"));
                let found = Func::cust(Alias::new("INSTR")).args([text, part]);
                return SeaExpr::from(Func::cust(Alias::new("NULLIF")).args([SeaExpr::from(found), SeaExpr::val(0)])).sub(1);
            }
            Function::Truncate => "TRUNC",
            Function::Sign => "SIGN",
            Function::Exp => "EXP",
            Function::Ln => "LN",
            Function::Log10 => "LOG10",
            Function::Sin => "SIN",
            Function::Cos => "COS",
            Function::Tan => "TAN",
            Function::Asin => "ASIN",
            Function::Acos => "ACOS",
            Function::Atan => "ATAN",
            Function::Atan2 => "ATAN2",
            Function::Least => "LEAST",
            Function::Greatest => "GREATEST",
            Function::Separated => unreachable!("only `join_text` has it"),
            Function::DatePart(part) => return date_part(part, args.next().expect("one argument")),
            Function::Trim => "TRIM",
            Function::TrimStart => "LTRIM",
            Function::TrimEnd => "RTRIM",
            Function::Replace => "REPLACE",
            // `||` is `OR` on MySQL.
            Function::Concat => "CONCAT",
            Function::Substring => "SUBSTR",
            Function::Round => "ROUND",
            Function::Floor => "FLOOR",
            Function::Ceiling => "CEILING",
            Function::Sqrt => "SQRT",
            Function::Power => "POWER",
        };
        Func::cust(Alias::new(name)).args(args).into()
    }

    fn aggregate(&mut self, function: AggregateFunction, argument: Option<&Node>) -> SeaExpr {
        let argument = argument.map(|argument| self.expr(argument)).unwrap_or_else(|| SeaExpr::col(Asterisk));
        match function {
            AggregateFunction::Count => Func::count(argument),
            AggregateFunction::Sum => Func::sum(argument),
            AggregateFunction::Min => Func::min(argument),
            AggregateFunction::Max => Func::max(argument),
            AggregateFunction::Average => Func::avg(argument),
            AggregateFunction::Join => panic!("join_text is not translated for sea-query, which has no function for all databases"),
        }
        .into()
    }

    fn expr(&mut self, node: &Node) -> SeaExpr {
        match node {
            Node::Column { table, name, .. } => self.column(*table, name),
            Node::Related { .. } => unreachable!("{UNJOINED}"),
            Node::Value(literal) => value(literal),
            Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), operand, null) | Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), null, operand) if **null == Node::Value(Value::Null) => {
                let operand = self.expr(operand);
                if *op == BinaryOp::Eq { operand.is_null() } else { operand.is_not_null() }
            }
            Node::Binary(op, left, right) => self.expr(left).binary(binary_operator(*op), self.expr(right)),
            Node::Not(operand) => self.expr(operand).not(),
            Node::Neg(operand) => SeaExpr::cust("0").sub(self.expr(operand)),
            Node::Like { target, pattern, kind } => {
                let target = self.expr(target);
                match (&**pattern, kind) {
                    (Node::Value(Value::Text(text)), LikeKind::Pattern) => target.like(LikeExpr::new(text.clone())),
                    (Node::Value(Value::Text(text)), _) => target.like(LikeExpr::new(kind.pattern(text)).escape('\\')),
                    (pattern, LikeKind::Pattern) => target.binary(BinOper::Like, self.expr(pattern)),
                    // In a pattern, `%` and `_` of a column would be wildcards.
                    (pattern, LikeKind::StartsWith) => {
                        let pattern = self.expr(pattern);
                        substring(target, SeaExpr::cust("1")).arg(Func::char_length(pattern.clone())).eq(pattern)
                    }
                    (pattern, LikeKind::EndsWith) => {
                        let pattern = self.expr(pattern);
                        let start = SeaExpr::from(Func::char_length(target.clone())).sub(Func::char_length(pattern.clone())).add(SeaExpr::cust("1"));
                        substring(target, start).eq(pattern)
                    }
                    // The function that looks for a text has another name in each database, so these are escaped.
                    (pattern, LikeKind::Contains) => {
                        let escape = |text: SeaExpr, wildcard: &str| Func::cust(Alias::new("REPLACE")).args([text, SeaExpr::val(wildcard), SeaExpr::val(format!("\\{wildcard}"))]).into();
                        let pattern = ["\\", "%", "_"].into_iter().fold(self.expr(pattern), escape);
                        let pattern = Func::cust(Alias::new("CONCAT")).args([SeaExpr::val("%"), pattern, SeaExpr::val("%")]);
                        target.binary(BinOper::Like, SeaExpr::from(pattern).binary(BinOper::Escape, SeaExpr::Constant('\\'.into())))
                    }
                }
            }
            Node::IsNull { target, negated: false } => self.expr(target).is_null(),
            Node::IsNull { target, negated: true } => self.expr(target).is_not_null(),
            Node::In { values, .. } if values.is_empty() => SeaExpr::cust("1 = 0"),
            Node::In { target, values } => self.expr(target).is_in(values.iter().map(value)),
            Node::Outer(node) => {
                let subquery = self.scopes.outer();
                let node = self.expr(node);
                self.scopes.leave(subquery);
                node
            }
            Node::Subquery(query) => SeaExpr::SubQuery(None, Box::new(self.select(query, true).into())),
            Node::Exists { query, negated } => {
                let exists = SeaExpr::exists(self.select(query, true));
                if *negated { exists.not() } else { exists }
            }
            Node::InQuery { target, query } if **target == Node::Value(Value::Null) => {
                // `NULL IN (...)` is never true, while set operators take `NULL` for a value.
                let mut null = Query::select();
                null.expr(value(&Value::Null));
                let mut rows = self.operand(query, true);
                rows.union(UnionType::Intersect, null);
                SeaExpr::exists(rows)
            }
            Node::InQuery { target, query } => self.expr(target).in_subquery(self.select(query, true)),
            Node::Function(name, args) => self.function(*name, args),
            Node::Aggregate(function, argument) => self.aggregate(*function, argument.as_deref()),
            Node::Cast { operand, from, to } if from == to => self.expr(operand),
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
                self.expr(operand).cast_as(Alias::new(name))
            }
            Node::Coalesce(node, fallback) => Func::coalesce([self.expr(node), self.expr(fallback)]).into(),
            Node::Case { branches, otherwise } => {
                let mut case = CaseStatement::new();
                for (condition, result) in branches {
                    case = case.case(self.expr(condition), self.expr(result));
                }
                case.finally(self.expr(otherwise)).into()
            }
        }
    }
}

/// A part of a date or time in the SQL of PostgreSQL, since the backend is not known yet.
fn date_part(part: DatePart, operand: SeaExpr) -> SeaExpr {
    let (field, factor) = match part {
        DatePart::Date => return operand.cast_as(Alias::new("DATE")),
        DatePart::Time => return operand.cast_as(Alias::new("TIME")),
        DatePart::Year => ("YEAR", None),
        DatePart::Month => ("MONTH", None),
        DatePart::Day => ("DAY", None),
        DatePart::Ordinal => ("DOY", None),
        DatePart::Weekday => ("DOW", None),
        DatePart::Hour => ("HOUR", None),
        DatePart::Minute => ("MINUTE", None),
        DatePart::Second => ("SECOND", None),
        DatePart::Millisecond => ("MICROSECONDS", Some(Some((BinOper::Div, 1000)))),
        DatePart::Microsecond => ("MICROSECONDS", Some(None)),
        DatePart::Nanosecond => ("MICROSECONDS", Some(Some((BinOper::Mul, 1000)))),
    };
    let of = SeaExpr::Keyword(Keyword::Custom(Alias::new(field).into_iden())).binary(BinOper::Custom("FROM"), operand);
    let mut value = SeaExpr::from(Func::cust(Alias::new("EXTRACT")).arg(of));
    if part == DatePart::Second {
        // A cast rounds a fraction.
        value = Func::cust(Alias::new("TRUNC")).arg(value).into();
    }
    let value = value.cast_as(Alias::new("INTEGER"));
    let Some(factor) = factor else {
        return value;
    };
    // The seconds count too in these.
    let fraction = value.binary(BinOper::Mod, SeaExpr::Constant(1_000_000.into()));
    match factor {
        Some((operator, factor)) => fraction.binary(operator, SeaExpr::Constant(factor.into())),
        None => fraction,
    }
}

/// `text` from the character at `start`, counted from 1.
fn substring(text: SeaExpr, start: SeaExpr) -> FunctionCall {
    Func::cust(Alias::new("SUBSTR")).arg(text).arg(start)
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
