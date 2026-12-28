use super::expr::{AggregateFunction, Assignment, BinaryOp, DateMath, DatePart, Function, JsonFunction, LikeKind, NO_DATE_MATH, NO_JSON, Node};
use super::filters::ContextFilters;
use super::joins::{UNJOINED, column};
use super::navigation::Link;
use super::queryable::{and, join_operand};
use super::required::columns_of;
use super::mark::{Mark, Use};
use super::scope::Scopes;
use super::stored_times::parse_interval;
use super::table_name::bare;
use super::{Dialect, Direction, JoinKind, NumberType, QueryModel, RawSql, SetOperator, Source, SqlPart, Statement, StoreType, Translator, Value, ValueKind, semantics};

/// SQL text and the parameters to bind to its placeholders, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlQuery {
    pub sql: String,
    pub params: Vec<Value>,
}

impl SqlQuery {
    /// The same with a comment for each of `tags` before it, as Entity Framework writes them.
    pub(crate) fn tagged(self, tags: &[&str]) -> Self {
        if tags.is_empty() {
            return self;
        }
        // Whatever ends a line in one of the databases begins another comment, and MySQL needs the space.
        let is_end = |letter: char| matches!(letter, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        let lines = tags.iter().flat_map(|tag| tag.split(is_end)).map(|line| format!("-- {}\n", line.replace('\0', "")));
        SqlQuery { sql: lines.chain(["\n".to_owned(), self.sql]).collect(), ..self }
    }
}

/// SQL written by hand, with the placeholders of `dialect`.
pub(crate) fn raw<D: Dialect + ?Sized>(dialect: &D, sql: &RawSql) -> SqlQuery {
    let mut writer = Writer::new(dialect);
    writer.raw(sql);
    writer.finish()
}

/// `DELETE` of the rows of `table` that `model` selects, for `execute_delete`.
pub(crate) fn delete<D: Dialect + ?Sized>(dialect: &D, table: &'static str, key: &[&'static str], model: &QueryModel) -> SqlQuery {
    let mut writer = Writer::about(dialect, table);
    writer.sql.push_str("DELETE FROM ");
    writer.table(table);
    writer.rows_of(table, key, model);
    writer.finish()
}

/// `UPDATE` of the rows of `table` that `model` selects, for `execute_update`.
pub(crate) fn update<D: Dialect + ?Sized>(dialect: &D, table: &'static str, key: &[&'static str], model: &QueryModel, assignments: Vec<Assignment>) -> SqlQuery {
    assert!(!assignments.is_empty(), "execute_update needs at least one `set`");
    // Not every database can join a table to the one that it updates.
    let filters = context_of(model);
    let assignments = in_one_document(assignments).into_iter().map(|assignment| assignment.map(|value| value.with_subqueries(&filters))).collect::<Vec<_>>();
    let mut writer = Writer::about(dialect, table);
    writer.sql.push_str("UPDATE ");
    writer.table(table);
    writer.sql.push_str(" SET ");
    // SQLite sees the rows that have changed, and MySQL the columns.
    let reads_set = |(position, assignment): (usize, &Assignment)| assignments[..position].iter().any(|earlier| has_column(assignment.value(), earlier.column()));
    let is_too_late = !dialect.reads_changed_table() && assignments.iter().enumerate().any(reads_set);
    if !dialect.reads_before_update() && (is_too_late || assignments.iter().any(|assignment| assignment.value().reads(table))) {
        writer.sql.truncate("UPDATE ".len());
        writer.values_first(table, key, model, &assignments);
        return writer.finish();
    }
    writer.list(&assignments, |writer, assignment| {
        writer.identifier(assignment.column());
        writer.sql.push_str(" = ");
        writer.assigned(assignment);
    });
    writer.rows_of(table, key, model);
    writer.finish()
}

/// Puts what is set in the same document into one assignment, since a statement sets a column once.
fn in_one_document(assignments: Vec<Assignment>) -> Vec<Assignment> {
    fn is_set(node: &Node) -> bool {
        matches!(node, Node::Function(Function::Json(JsonFunction::Set, _), _))
    }

    /// Puts `document` in the place of the column around which the changes of `node` are.
    fn onto(node: Node, document: Node) -> Node {
        match node {
            Node::Function(function, mut args) if matches!(function, Function::Json(JsonFunction::Set, _)) => {
                let inner = std::mem::replace(&mut args[0], Node::Value(Value::Null));
                args[0] = onto(inner, document);
                Node::Function(function, args)
            }
            _ => document,
        }
    }

    let mut all: Vec<Assignment> = Vec::with_capacity(assignments.len());
    for assignment in assignments {
        match all.iter_mut().find(|earlier| earlier.column() == assignment.column()) {
            Some(earlier) if is_set(assignment.value()) => *earlier = earlier.clone().map(|document| onto(assignment.value().clone(), document)),
            _ => all.push(assignment),
        }
    }
    all
}

/// Whether the columns `key` have the values of one of the `keys`.
pub(crate) fn has_key(key: &[Node], keys: &[Vec<Value>]) -> Node {
    if let [_, _, ..] = key {
        // Not every database compares several columns with `IN`.
        let is_equal = |(column, value): (&Node, &Value)| Node::Binary(BinaryOp::Eq, Box::new(column.clone()), Box::new(Node::Value(value.clone())));
        let is_key = |values: &Vec<Value>| key.iter().zip(values).map(is_equal).map(Some).reduce(and).flatten();
        if let Some(any) = keys.iter().filter_map(is_key).reduce(|left, right| Node::Binary(BinaryOp::Or, Box::new(left), Box::new(right))) {
            return any;
        }
    }
    Node::In {
        target: Box::new(key[0].clone()),
        values: keys.iter().flatten().cloned().collect(),
    }
}

/// The filters that the tables have in the context of the one that `model` is about.
pub(crate) fn context_of(model: &QueryModel) -> ContextFilters {
    model.relations.first().map(|relations| relations.filters.clone()).unwrap_or_default()
}

/// The rows of `model`, a query of the table with `columns`, whose values in the columns of `link` are
/// one of `keys`, for an include. Over a table between, each row has the key of the other entity after its
/// columns. The paging of `model` counts the rows of each key on their own, as
/// `Skip` and `Take` in a filtered include do: the rows are numbered by key, as Entity Framework
/// numbers them.
pub(crate) fn rows_of_keys<D: Dialect + ?Sized>(dialect: &D, model: &QueryModel, columns: &'static [&'static str], link: &Link, keys: &[Vec<Value>]) -> SqlQuery {
    let mut projection = columns_of(columns, model.relations.first().map_or(&[], |relations| relations.required));
    let mut model = model.with_required().into_owned();
    let is_paged = model.is_paged();
    let (skip, take) = (model.skip.take(), model.take.take());
    let mut key: Vec<Node> = link.related.iter().map(|&position| projection[position].clone()).collect();
    if let Some(between) = link.between {
        let position = model.source.tables() as u8;
        let source = std::mem::replace(&mut model.source, between.source(None));
        let left = if matches!(source, Source::Join { .. }) { source } else { join_operand(QueryModel::new(source), 0) };
        let own = column(between.own_column(), Some(position));
        model.source = Source::Join {
            kind: JoinKind::Inner,
            left: Box::new(left),
            right: Box::new(between.source(Some(position))),
            on: Some(Node::Binary(BinaryOp::Eq, Box::new(column(columns[link.related[0]], Some(0))), Box::new(column(between.related_column(), Some(position))))),
        };
        projection.push(own.clone());
        model.projection = Some(projection.clone());
        key = vec![own];
    }
    model.filter = and(model.filter.take(), Some(has_key(&key, keys)));
    let mut writer = Writer::new(dialect);
    if is_paged {
        writer.numbered(&model, &projection, &key, skip.unwrap_or(0), take);
    } else {
        writer.select(&model);
    }
    writer.finish()
}

/// Whether `model` filters its table and nothing more, so that an `UPDATE` or `DELETE` can
/// use its `WHERE` clause directly. An ordering without paging does not change the rows.
fn filters_only(model: &QueryModel) -> bool {
    matches!(model.source, Source::Table { alias: None, .. })
        && model.projection.is_none()
        && !model.distinct
        && model.group_by.is_empty()
        && model.having.is_none()
        && !model.is_paged()
}

impl<D: Dialect + ?Sized> Translator for D {
    type Output = SqlQuery;

    fn translate(&self, statement: Statement<'_>) -> SqlQuery {
        let mut writer = Writer::new(self);
        statement.joined(|statement| writer.statement(statement));
        writer.finish().tagged(&statement.model().all_tags())
    }
}

const OR: u8 = 1;
const AND: u8 = 2;
const NOT: u8 = 3;
const COMPARISON: u8 = 4;
const ADDITIVE: u8 = 5;
const MULTIPLICATIVE: u8 = 6;
const UNARY: u8 = 7;
const ATOM: u8 = 8;

fn binary_precedence(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Or => OR,
        BinaryOp::And => AND,
        BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => COMPARISON,
        BinaryOp::Add | BinaryOp::Sub => ADDITIVE,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => MULTIPLICATIVE,
        // Databases differ in which of the two binds tighter. At the level of a comparison, they
        // are in parentheses beside each other, and beside a comparison, as C needs them.
        BinaryOp::BitAnd | BinaryOp::BitOr => COMPARISON,
    }
}

fn precedence(node: &Node) -> u8 {
    match node {
        Node::Binary(op, ..) => binary_precedence(*op),
        Node::Not(_) | Node::Exists { negated: true, .. } => NOT,
        Node::Like { .. } | Node::IsNull { .. } | Node::In { .. } => COMPARISON,
        Node::InQuery { target, .. } => if is_null(target) { ATOM } else { COMPARISON },
        Node::Neg(_) => UNARY,
        // `||` binds tighter than a comparison.
        Node::Function(Function::Concat, _) => ADDITIVE,
        Node::Outer(node) => precedence(node),
        Node::Column { .. } | Node::Related { .. } | Node::Value(_) | Node::Function(..) | Node::Aggregate(..) => ATOM,
        Node::Cast { .. } | Node::Coalesce(..) | Node::Case { .. } => ATOM,
        Node::Subquery(_) | Node::Exists { negated: false, .. } => ATOM,
    }
}

/// Whether `node` is true or false.
fn is_condition(node: &Node) -> bool {
    match node {
        Node::Binary(op, ..) => binary_precedence(*op) <= COMPARISON && !matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr),
        Node::Not(_) | Node::Like { .. } | Node::IsNull { .. } | Node::In { .. } | Node::InQuery { .. } | Node::Exists { .. } => true,
        Node::Outer(node) => is_condition(node),
        _ => false,
    }
}

fn is_null(node: &Node) -> bool {
    *node == Node::Value(Value::Null)
}

/// How the values of the only column of `model` compare.
fn kind_of_rows(model: &QueryModel) -> ValueKind {
    match (model.projection.as_deref(), &model.source) {
        (Some([item]), _) => kind_of(item),
        (None, Source::Subquery { query: rows, .. } | Source::Compound { left: rows, .. }) => kind_of_rows(rows),
        _ => ValueKind::Plain,
    }
}

/// How the values of `node` compare: those of a column of another kind, and what is calculated
/// from them.
fn kind_of(node: &Node) -> ValueKind {
    let first = |nodes: &mut dyn Iterator<Item = &Node>| nodes.map(kind_of).find(|kind| *kind != ValueKind::Plain).unwrap_or_default();
    match node {
        Node::Column { kind, .. } => *kind,
        Node::Binary(op, left, right) if binary_precedence(*op) >= ADDITIVE => first(&mut [&**left, &**right].into_iter()),
        Node::Neg(operand) | Node::Outer(operand) => kind_of(operand),
        Node::Subquery(query) => kind_of_rows(query),
        Node::Cast { to: NumberType::Decimal, .. } => ValueKind::Decimal,
        Node::Function(function, args) if decimal_function(*function).is_some() || matches!(function, Function::Least | Function::Greatest) => first(&mut args.iter()),
        Node::Function(Function::DateMath(math, _), args) => match math {
            DateMath::After | DateMath::Before | DateMath::AddMonths => kind_of(&args[0]),
            DateMath::Between | DateMath::AddDurations | DateMath::SubtractDurations | DateMath::Of(_) => ValueKind::Duration,
            DateMath::Whole(_) | DateMath::Seconds => ValueKind::Plain,
        },
        Node::Function(Function::Json(JsonFunction::Value | JsonFunction::Element, store), _) => match store {
            StoreType::Decimal => ValueKind::Decimal,
            StoreType::Duration => ValueKind::Duration,
            _ => ValueKind::Plain,
        },
        Node::Aggregate(AggregateFunction::Sum | AggregateFunction::Min | AggregateFunction::Max, Some(argument)) => kind_of(argument),
        Node::Coalesce(value, fallback) => first(&mut [&**value, &**fallback].into_iter()),
        Node::Case { branches, otherwise } => first(&mut branches.iter().map(|(_, value)| value).chain([&**otherwise])),
        _ => ValueKind::Plain,
    }
}

/// What the values of `node` are, as far as its columns tell.
fn type_of(node: &Node) -> StoreType {
    let first = |nodes: &mut dyn Iterator<Item = &Node>| nodes.map(type_of).find(|store| *store != StoreType::Unknown).unwrap_or_default();
    match node {
        Node::Column { store, .. } => *store,
        Node::Value(Value::Int(_)) => StoreType::Int64,
        Node::Value(Value::Float(_)) => StoreType::Float64,
        Node::Value(Value::Bool(_)) => StoreType::Bool,
        Node::Value(Value::Blob(_)) => StoreType::Blob,
        Node::Value(value) => Mark::of(value).map_or(StoreType::Unknown, |mark| mark.store),
        Node::Binary(op, left, right) if binary_precedence(*op) >= ADDITIVE => match (type_of(left), type_of(right)) {
            (StoreType::Unknown, store) | (store, StoreType::Unknown) => store,
            (left, right) => {
                const RANKS: [StoreType; 6] = [StoreType::Int16, StoreType::Int32, StoreType::Int64, StoreType::Decimal, StoreType::Float32, StoreType::Float64];
                let rank = |store| RANKS.iter().position(|ranked| *ranked == store);
                if rank(left) < rank(right) { right } else { left }
            }
        },
        Node::Binary(op, ..) if binary_precedence(*op) <= COMPARISON => StoreType::Bool,
        Node::Not(_) | Node::Like { .. } | Node::IsNull { .. } | Node::In { .. } | Node::InQuery { .. } | Node::Exists { .. } => StoreType::Bool,
        Node::Neg(operand) | Node::Outer(operand) => type_of(operand),
        Node::Subquery(query) => query.projection.as_ref().and_then(|nodes| nodes.first()).map_or(StoreType::Unknown, type_of),
        Node::Cast { to, .. } => match to {
            NumberType::SmallInt => StoreType::Int16,
            NumberType::Integer => StoreType::Int32,
            NumberType::BigInt => StoreType::Int64,
            NumberType::Real => StoreType::Float32,
            NumberType::Double => StoreType::Float64,
            NumberType::Decimal => StoreType::Decimal,
        },
        Node::Function(function, args) => match function {
            Function::Lower | Function::Upper | Function::Trim | Function::TrimStart | Function::TrimEnd | Function::Replace | Function::Concat | Function::Substring => StoreType::Text,
            Function::Length | Function::Find => StoreType::Int32,
            Function::DatePart(DatePart::Date) => StoreType::Date,
            Function::DatePart(DatePart::Time) => StoreType::Time,
            Function::DatePart(_) => StoreType::Int32,
            Function::Json(JsonFunction::Set, _) => StoreType::Json,
            Function::Json(_, store) => *store,
            Function::DateMath(DateMath::After | DateMath::Before | DateMath::AddMonths, of) => *of,
            Function::DateMath(DateMath::Whole(_), _) => StoreType::Int64,
            Function::DateMath(DateMath::Seconds, _) => StoreType::Float64,
            Function::DateMath(..) => StoreType::Duration,
            _ => first(&mut args.iter()),
        },
        Node::Aggregate(AggregateFunction::Count, _) => StoreType::Int64,
        Node::Aggregate(AggregateFunction::Average, _) => StoreType::Float64,
        Node::Aggregate(AggregateFunction::Join, _) => StoreType::Text,
        Node::Aggregate(function, Some(argument)) => match (function, type_of(argument)) {
            (AggregateFunction::Sum, StoreType::Int16 | StoreType::Int32) => StoreType::Int64,
            (_, store) => store,
        },
        Node::Coalesce(value, fallback) => first(&mut [&**value, &**fallback].into_iter()),
        Node::Case { branches, otherwise } => first(&mut branches.iter().map(|(_, value)| value).chain([&**otherwise])),
        _ => StoreType::Unknown,
    }
}

/// Whether `node` has the column `name` of the row itself.
fn has_column(node: &Node, name: &str) -> bool {
    matches!(node, Node::Column { name: other, .. } if *other == name) || node.children().into_iter().any(|child| has_column(child, name))
}

/// Whether a duration is as in a column, and not calculated.
fn is_stored(node: &Node) -> bool {
    match node {
        Node::Column { .. } | Node::Value(_) => true,
        Node::Outer(node) | Node::Aggregate(AggregateFunction::Min | AggregateFunction::Max, Some(node)) => is_stored(node),
        Node::Subquery(query) => query.projection.as_ref().and_then(|nodes| nodes.first()).is_none_or(is_stored),
        Node::Coalesce(left, right) => is_stored(left) && is_stored(right),
        Node::Case { branches, otherwise } => is_stored(otherwise) && branches.iter().all(|(_, value)| is_stored(value)),
        _ => false,
    }
}

fn is_integer(store: StoreType) -> bool {
    matches!(store, StoreType::Int16 | StoreType::Int32 | StoreType::Int64)
}

fn separator_hex(separator: &Value) -> String {
    // An empty text has no hexadecimal form.
    let Value::Text(text) = separator else {
        return "00".to_owned();
    };
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether `pattern` is a text that is there already, for a `LIKE`.
fn is_known(pattern: &Node) -> bool {
    matches!(pattern, Node::Value(value) if Mark::of(value).is_none())
}

/// Whether a parameter is in `node`.
fn has_value(node: &Node) -> bool {
    matches!(node, Node::Value(_) | Node::In { .. }) || node.children().into_iter().any(has_value)
}

/// The function that calculates `op` for decimals stored as text.
fn decimal_operator(op: BinaryOp) -> Option<&'static str> {
    match op {
        BinaryOp::Add => Some("linqrs_add"),
        BinaryOp::Sub => Some("linqrs_sub"),
        BinaryOp::Mul => Some("linqrs_mul"),
        BinaryOp::Div => Some("linqrs_div"),
        BinaryOp::Rem => Some("linqrs_rem"),
        _ => None,
    }
}

/// The function that calculates `function` for a decimal stored as text.
fn decimal_function(function: Function) -> Option<&'static str> {
    match function {
        Function::Abs => Some("linqrs_abs"),
        Function::Round => Some("linqrs_round"),
        Function::Floor => Some("linqrs_floor"),
        Function::Ceiling => Some("linqrs_ceiling"),
        Function::Sqrt => Some("linqrs_sqrt"),
        Function::Truncate => Some("linqrs_trunc"),
        Function::Sign => Some("linqrs_sign"),
        Function::Power => Some("linqrs_power"),
        _ => None,
    }
}

fn operator(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Eq => "=",
        BinaryOp::Ne => "<>",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "AND",
        BinaryOp::Or => "OR",
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
    }
}

fn aggregate_name(function: AggregateFunction) -> &'static str {
    match function {
        AggregateFunction::Count => "COUNT",
        AggregateFunction::Sum => "SUM",
        AggregateFunction::Min => "MIN",
        AggregateFunction::Max => "MAX",
        AggregateFunction::Average => "AVG",
        AggregateFunction::Join => unreachable!("the dialect writes it"),
    }
}

fn join_keyword(kind: JoinKind) -> &'static str {
    match kind {
        JoinKind::Inner => " INNER JOIN ",
        JoinKind::Left => " LEFT JOIN ",
        JoinKind::Right => " RIGHT JOIN ",
        JoinKind::Cross => " CROSS JOIN ",
    }
}

fn set_keyword(operator: SetOperator) -> &'static str {
    match operator {
        SetOperator::Union => " UNION ",
        SetOperator::UnionAll => " UNION ALL ",
        SetOperator::Intersect => " INTERSECT ",
        SetOperator::Except => " EXCEPT ",
    }
}

struct Writer<'d, D: ?Sized> {
    dialect: &'d D,
    sql: String,
    params: Vec<Value>,
    scopes: Scopes,
    /// The keys of `GROUP BY` or `DISTINCT` in the query that is written, and their SQL once it is there. An expression
    /// with a parameter is only the same as another one, for the database, when both have the same parameter.
    repeated: Vec<(Node, Option<String>)>,
    /// Whether the values of such a key are written as literals, since a parameter has no number.
    writes_literals: bool,
    /// What the expression beside the next value holds, or the one around it.
    beside: StoreType,
    /// Whether that is all that tells what the next value is.
    is_alone: bool,
    /// Whether the next query is in another one.
    is_inside: bool,
}

impl<'d, D: Dialect + ?Sized> Writer<'d, D> {
    fn new(dialect: &'d D) -> Self {
        Self {
            dialect,
            sql: String::new(),
            params: Vec::new(),
            scopes: Scopes::default(),
            repeated: Vec::new(),
            writes_literals: false,
            beside: StoreType::Unknown,
            is_alone: false,
            is_inside: false,
        }
    }

    /// For a statement that changes the rows of `table`.
    fn about(dialect: &'d D, table: &'static str) -> Self {
        let mut writer = Self::new(dialect);
        let source = Source::Table {
            name: table,
            columns: &[],
            alias: None,
        };
        writer.scopes.enter(&source, false);
        writer
    }

    fn finish(self) -> SqlQuery {
        SqlQuery { sql: self.sql, params: self.params }
    }

    fn identifier(&mut self, name: &str) {
        let quoted = self.dialect.quote_identifier(name);
        self.sql.push_str(&quoted);
    }

    fn table(&mut self, name: &str) {
        let quoted = self.dialect.quote_table(name);
        self.sql.push_str(&quoted);
    }

    /// `AS` and a new name.
    fn new_name(&mut self) {
        let alias = self.scopes.alias();
        self.sql.push_str(" AS ");
        self.identifier(&alias);
    }

    /// `AS` and the name of the table at `position` of the query, unless it keeps its own.
    fn table_name(&mut self, position: Option<u8>) {
        if let Some(alias) = self.scopes.table(position) {
            self.sql.push_str(" AS ");
            self.identifier(&alias);
        }
    }

    /// What qualifies the columns of the table at `position` of the query, if they need it.
    fn qualifier(&mut self, position: Option<u8>) {
        if let Some(name) = self.scopes.qualifier(position) {
            self.identifier(&name);
            self.sql.push('.');
        }
    }

    fn param(&mut self, value: Value) {
        if let Some(literal) = self.writes_literals.then(|| self.dialect.literal(&value)).flatten() {
            assert!(Mark::of(&value).is_none(), "on MySQL, a parameter of a compiled query cannot be in a key of group_by, or in what distinct and order_by share");
            self.sql.push_str(&literal);
            return;
        }
        if value == Value::Null && !self.dialect.binds_null() {
            self.sql.push_str("NULL");
            return;
        }
        self.params.push(value);
        let placeholder = self.dialect.placeholder(self.params.len());
        self.sql.push_str(&placeholder);
    }

    /// A value beside an expression that holds `of`, or in one if it `is_alone` there.
    fn value(&mut self, value: &Value, of: StoreType, is_alone: bool) {
        let value = match Mark::of(value) {
            Some(mark) => Mark { used: Use::Beside(of), ..mark }.to_value(),
            None => self.dialect.parameter(value.clone(), of),
        };
        // A text beside a decimal would be compared as a floating-point number, and beside a document as another text.
        let is_typed = value != Value::Null && (is_alone || matches!(of, StoreType::Decimal | StoreType::Json));
        let before = std::mem::take(&mut self.sql);
        self.param(value.clone());
        let written = std::mem::replace(&mut self.sql, before);
        self.sql.push_str(&match Mark::of(&value) {
            _ if !is_typed => written,
            Some(_) => self.dialect.typed_placeholder(&written, of),
            None => self.dialect.typed_value(&written, &value, of),
        });
    }

    /// `node` beside an expression that holds `of`, or in one if it `is_alone` there.
    fn beside(&mut self, of: StoreType, is_alone: bool, write: impl FnOnce(&mut Self)) {
        let before = (std::mem::replace(&mut self.beside, of), std::mem::replace(&mut self.is_alone, is_alone));
        write(self);
        (self.beside, self.is_alone) = before;
    }

    /// The value of a column that is set.
    fn assigned(&mut self, assignment: &Assignment) {
        let value = assignment.value();
        let of = type_of(value);
        if of == StoreType::Duration && !is_stored(value) && self.dialect.microseconds("").is_some() {
            let number = self.text(value);
            self.sql.push_str(&self.dialect.duration(&number));
        } else {
            self.beside(assignment.store(), false, |writer| writer.node(value));
        }
    }

    /// Whether these durations are compared or chosen from as numbers of microseconds.
    fn counts(&self, durations: &[&Node]) -> bool {
        let is_one = |node: &&Node| type_of(node) == StoreType::Duration;
        self.dialect.microseconds("").is_some() && durations.iter().any(is_one) && !durations.iter().all(|node| is_stored(node))
    }

    /// A duration as a number of microseconds.
    fn count(&mut self, node: &Node) {
        match node {
            Node::Value(value) if Mark::of(value).is_some() => {
                self.param(Mark::of(value).map_or(Value::Null, |mark| Mark { used: Use::Microseconds, ..mark }.to_value()));
            }
            Node::Value(Value::Text(text)) => match parse_interval(text) {
                Some(length) => self.param(Value::Int(length)),
                None => self.node(node),
            },
            Node::Coalesce(value, fallback) => {
                self.sql.push_str("COALESCE(");
                self.count(value);
                self.sql.push_str(", ");
                self.count(fallback);
                self.sql.push(')');
            }
            Node::Case { branches, otherwise } => {
                self.sql.push_str("CASE");
                for (condition, value) in branches {
                    self.sql.push_str(" WHEN ");
                    self.condition(condition);
                    self.sql.push_str(" THEN ");
                    self.count(value);
                }
                self.sql.push_str(" ELSE ");
                self.count(otherwise);
                self.sql.push_str(" END");
            }
            node if is_stored(node) && !matches!(node, Node::Value(_)) => {
                let text = self.text(node);
                let number = self.dialect.microseconds(&text).unwrap_or(text);
                self.sql.push_str(&number);
            }
            node => self.child(node, ATOM, false),
        }
    }

    fn list<T>(&mut self, items: &[T], mut write: impl FnMut(&mut Self, &T)) {
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.sql.push_str(", ");
            }
            write(self, item);
        }
    }

    fn statement(&mut self, statement: Statement<'_>) {
        match statement {
            Statement::Select(model) => match model.as_written() {
                Some(sql) => self.raw(sql),
                None => self.select(model),
            },
            Statement::Count(model) => self.select(&model.clone().aggregated(Node::Aggregate(AggregateFunction::Count, None))),
            Statement::Aggregate { model, expression } => self.select(&model.clone().aggregated(expression.clone())),
            Statement::Exists(model) => self.expression(&Node::Exists {
                query: Box::new(model.clone()),
                negated: false,
            }),
            Statement::NotExists(model) => self.expression(&Node::Exists {
                query: Box::new(model.clone()),
                negated: true,
            }),
            Statement::Contains { model, value } => self.expression(&semantics::contains(model.clone(), value.clone())),
        }
    }

    /// The statement that returns the value of `node`.
    fn expression(&mut self, node: &Node) {
        self.is_inside = true;
        self.sql.push_str("SELECT ");
        self.node(node);
    }

    fn raw(&mut self, sql: &RawSql) {
        for part in sql.parts() {
            match part {
                SqlPart::Text(text) => self.sql.push_str(text),
                SqlPart::Param(value) => self.param(value.clone()),
            }
        }
    }

    /// A statement, or a query in the `FROM` of one.
    fn select(&mut self, state: &QueryModel) {
        self.rows(state, false);
    }

    /// The rows of a query, which `is_subquery` tells to be in an expression.
    fn rows(&mut self, state: &QueryModel, is_subquery: bool) {
        let around = self.scopes.enter(&state.source, is_subquery);
        // Where a parameter has a number, it can be used again.
        let is_numbered = self.dialect.placeholder(1) != self.dialect.placeholder(2) || self.dialect.literal(&Value::Null).is_some();
        let keys = match &state.projection {
            Some(nodes) if state.distinct && !state.ordering.is_empty() => &nodes[..],
            _ => &[],
        };
        let keys = keys.iter().chain(&state.group_by).filter(|key| is_numbered && has_value(key)).map(|key| (key.clone(), None)).collect();
        let repeated = std::mem::replace(&mut self.repeated, keys);
        // The statement itself is not in another one.
        let is_inside_before = std::mem::replace(&mut self.is_inside, true);
        let is_inside = is_inside_before && self.dialect.has_strict_subqueries();
        self.sql.push_str("SELECT ");
        self.hint(state, is_subquery);
        if state.distinct {
            self.sql.push_str("DISTINCT ");
        }
        let top = match (state.take, state.skip) {
            // No database that has it takes 0 rows after some others.
            (Some(take), skip) if take == 0 || skip.is_none() => self.dialect.top(take),
            _ => None,
        };
        self.sql.push_str(top.as_deref().unwrap_or_default());
        let named = |writer: &mut Self, index: usize, is_column: bool| {
            if is_inside && !is_column {
                writer.sql.push_str(" AS ");
                writer.identifier(&format!("c{index}"));
            }
        };
        match &state.projection {
            Some(nodes) if nodes.is_empty() => {
                self.sql.push('1');
                named(self, 0, false);
            }
            Some(nodes) => self.list(&nodes.iter().enumerate().collect::<Vec<_>>(), |writer, (index, node)| {
                if state.distinct { writer.collated(node) } else { writer.node(node) }
                named(writer, *index, matches!(node, Node::Column { .. }));
            }),
            None => self.list(&state.returned(), |writer, table| writer.all_columns(table)),
        }
        self.sql.push_str(" FROM ");
        self.source(&state.source);
        self.filter(state);
        if !state.group_by.is_empty() {
            self.sql.push_str(" GROUP BY ");
            self.list(&state.group_by, |writer, node| writer.collated(node));
        }
        if let Some(having) = &state.having {
            self.sql.push_str(" HAVING ");
            self.condition(having);
        }
        let is_paged = state.is_paged();
        if !is_inside || is_paged {
            self.ordering(&state.ordering);
        }
        if top.is_none() && is_paged {
            if state.ordering.is_empty() && self.dialect.top(1).is_some() {
                // The first column is one that `DISTINCT` has too.
                self.sql.push_str(if state.distinct { " ORDER BY 1" } else { " ORDER BY (SELECT 1)" });
            }
            let paging = self.dialect.limit_offset(state.take, state.skip);
            self.sql.push_str(&paging);
        }
        self.repeated = repeated;
        self.is_inside = is_inside_before;
        self.scopes.leave(around);
    }

    fn ordering(&mut self, ordering: &[(Node, Direction)]) {
        if ordering.is_empty() {
            return;
        }
        self.sql.push_str(" ORDER BY ");
        let is_new = |position: usize| self.dialect.has_booleans() || !ordering[..position].iter().any(|(node, _)| *node == ordering[position].0);
        let ordering: Vec<&(Node, Direction)> = ordering.iter().enumerate().filter(|(position, _)| is_new(*position)).map(|(_, key)| key).collect();
        self.list(&ordering, |writer, (node, direction)| {
            // Where the number of a column may stand, a value would be one.
            let is_value = !writer.dialect.has_booleans() && matches!(node, Node::Value(_));
            writer.sql.push_str(if is_value { "(SELECT " } else { "" });
            writer.collated(node);
            writer.sql.push_str(if is_value { ")" } else { "" });
            if *direction == Direction::Descending {
                writer.sql.push_str(" DESC");
            }
        });
    }

    /// The rows of `model` read as `projection`, from the one at `skip` and at most `take` for
    /// each value of `key`, in the order of `model`.
    fn numbered(&mut self, model: &QueryModel, projection: &[Node], key: &[Node], skip: u64, take: Option<u64>) {
        let around = self.scopes.enter(&model.source, false);
        // The subquery names its columns by position, so that none has the name of the number.
        let column = |index: usize| format!("c{index}");
        self.sql.push_str("SELECT ");
        for index in 0..projection.len() {
            if index > 0 {
                self.sql.push_str(", ");
            }
            self.identifier(&column(index));
        }
        self.sql.push_str(" FROM (SELECT ");
        for (index, node) in projection.iter().enumerate() {
            self.node(node);
            self.sql.push_str(" AS ");
            self.identifier(&column(index));
            self.sql.push_str(", ");
        }
        self.sql.push_str("ROW_NUMBER() OVER (PARTITION BY ");
        self.list(key, |writer, column| writer.collated(column));
        self.ordering(&model.ordering);
        if model.ordering.is_empty() && !self.dialect.has_booleans() {
            self.sql.push_str(" ORDER BY (SELECT 1)");
        }
        self.sql.push_str(") AS ");
        self.identifier("row");
        self.sql.push_str(" FROM ");
        self.source(&model.source);
        self.filter(model);
        self.scopes.leave(around);
        self.sql.push(')');
        self.new_name();
        self.sql.push_str(" WHERE ");
        self.identifier("row");
        self.sql.push_str(&format!(" > {skip}"));
        if let Some(take) = take {
            self.sql.push_str(" AND ");
            self.identifier("row");
            self.sql.push_str(&format!(" <= {}", skip.saturating_add(take)));
        }
        self.sql.push_str(" ORDER BY ");
        self.identifier("row");
    }

    /// Every column of a table or subquery.
    fn all_columns(&mut self, table: &Source) {
        match table {
            Source::Table { columns, alias, .. } | Source::Sql { columns, alias, .. } => self.list(columns, |writer, column| {
                writer.qualifier(*alias);
                writer.identifier(column);
            }),
            Source::Subquery { alias, .. } | Source::Elements { alias, .. } => {
                self.qualifier(*alias);
                self.sql.push('*');
            }
            Source::Compound { .. } | Source::Join { .. } => {
                self.qualifier(None);
                self.sql.push('*');
            }
        }
    }

    fn source(&mut self, source: &Source) {
        match source {
            Source::Table { name, alias, .. } => {
                self.table(name);
                self.table_name(*alias);
            }
            Source::Subquery { query, alias } => {
                self.sql.push('(');
                self.select(query);
                self.sql.push(')');
                self.table_name(*alias);
            }
            Source::Join { kind, left, right, on } => {
                self.source(left);
                self.sql.push_str(join_keyword(*kind));
                self.source(right);
                if let Some(on) = on {
                    self.sql.push_str(" ON ");
                    self.condition(on);
                }
            }
            Source::Compound { operator, left, right } => {
                self.sql.push('(');
                self.operand(left, false);
                self.sql.push_str(set_keyword(*operator));
                self.operand(right, false);
                self.sql.push(')');
                self.table_name(None);
            }
            Source::Sql { sql, columns, named, alias } => {
                self.sql.push('(');
                self.raw(&sql.subquery(alias.unwrap_or(0), (!named).then_some(columns)));
                self.sql.push(')');
                self.table_name(*alias);
            }
            Source::Elements { list, alias } => {
                let list = self.text(list);
                let before = std::mem::take(&mut self.sql);
                self.identifier("value");
                let column = std::mem::replace(&mut self.sql, before);
                self.sql.push_str(&self.dialect.json_elements(&list, &column).expect(NO_JSON));
                // The names of the columns of a function come after its own on PostgreSQL.
                self.table_name(*alias);
            }
        }
    }

    /// One side of a set operator. SQLite allows no `ORDER BY` or `LIMIT` there, so a query
    /// with them becomes a subquery.
    fn operand(&mut self, model: &QueryModel, is_subquery: bool) {
        if model.ordering.is_empty() && !model.is_paged() {
            self.rows(model, is_subquery);
        } else {
            self.derived(model, is_subquery);
        }
    }

    /// What the database is told about a subquery in an expression that reads the elements of a list, also in one of its own.
    fn hint(&mut self, model: &QueryModel, is_subquery: bool) {
        let hint = self.dialect.hint_for_elements();
        if is_subquery && !hint.is_empty() && model.has_elements() {
            self.sql.push_str(hint);
        }
    }

    /// All rows of `model` as a subquery of their own.
    fn derived(&mut self, model: &QueryModel, is_subquery: bool) {
        self.sql.push_str("SELECT ");
        self.hint(model, is_subquery);
        self.sql.push_str("* FROM (");
        self.rows(model, is_subquery);
        self.sql.push(')');
        self.new_name();
    }

    /// The `WHERE` clause of an `UPDATE` or `DELETE` that changes the rows `model` selects:
    /// its own filter, or else `key IN (SELECT key ...)`, as Entity Framework does for a query
    /// with `Skip`, `Take` or `FromSql`.
    fn rows_of(&mut self, table: &str, key: &[&'static str], model: &QueryModel) {
        let joined = model.with_joins();
        let can_read = self.dialect.reads_changed_table() || !joined.filter.as_ref().is_some_and(|filter| filter.reads(table));
        if filters_only(&joined) && can_read {
            self.filter(&joined);
            return;
        }
        if filters_only(model) && key.is_empty() {
            let mut model = model.clone();
            model.filter = model.filter.map(|filter| filter.with_subqueries(&context_of(&joined)));
            self.filter(&model);
            return;
        }
        assert!(!key.is_empty(), "execute_update and execute_delete need a key on a query with skip, take, distinct or from_sql, and on MySQL on one that reads the table in a subquery");
        let columns: Vec<Node> = key.iter().map(|name| Node::column(name)).collect();
        self.sql.push_str(" WHERE ");
        if key.len() > 1 && !self.dialect.compares_tuples() {
            let mut rows = joined.into_owned();
            rows.projection = Some(columns);
            self.sql.push_str("EXISTS (SELECT 1 FROM (");
            self.is_inside = true;
            self.select(&rows);
            self.sql.push_str(") AS ");
            let name = self.scopes.alias();
            self.identifier(&name);
            for (index, column) in key.iter().enumerate() {
                self.sql.push_str(if index > 0 { " AND " } else { " WHERE " });
                for (table, end) in [(&name, " = "), (&bare(table), "")] {
                    self.identifier(table);
                    self.sql.push('.');
                    self.identifier(column);
                    self.sql.push_str(end);
                }
            }
            self.sql.push(')');
            return;
        }
        self.is_inside = true;
        if key.len() > 1 {
            self.sql.push('(');
        }
        self.list(key, |writer, name| writer.identifier(name));
        if key.len() > 1 {
            self.sql.push(')');
        }
        self.sql.push_str(" IN (");
        let mut rows = joined.into_owned();
        rows.projection = Some(columns);
        if self.dialect.reads_changed_table() {
            self.select(&rows);
        } else {
            // MySQL reads the rows before it changes one, unless it merges the subquery into the statement. A limit prevents that.
            rows.take = rows.take.or(Some(MOST_ROWS));
            self.derived(&rows, false);
        }
        self.sql.push(')');
    }

    /// The rest of an `UPDATE` after `SET`, whose values a query in `FROM` reads together with the key
    /// of their row. SQLite runs that query to its end before it changes the first row.
    fn values_first(&mut self, table: &'static str, key: &[&'static str], model: &QueryModel, assignments: &[Assignment]) {
        // On SQLite, every table without a key has this one.
        let row_key = if key.is_empty() { &["rowid"] } else { key };
        let is_beside = !self.dialect.reads_changed_table();
        assert!(!key.is_empty() || !is_beside, "execute_update needs a key on MySQL for a value that depends on another one that is set, or that reads the table in a subquery");
        let values = self.scopes.alias();
        let own_name = bare(table);
        let column = |writer: &mut Self, index: usize| {
            writer.identifier(&values);
            writer.sql.push('.');
            writer.identifier(&format!("c{index}"));
        };
        let set = |writer: &mut Self| {
            writer.sql.push_str(" SET ");
            writer.list(&assignments.iter().enumerate().collect::<Vec<_>>(), |writer, (index, assignment)| {
                if is_beside {
                    writer.identifier(&own_name);
                    writer.sql.push('.');
                }
                writer.identifier(assignment.column());
                writer.sql.push_str(" = ");
                column(writer, row_key.len() + index);
            });
        };
        self.table(table);
        if is_beside {
            self.sql.push_str(", (SELECT ");
        } else {
            set(self);
            self.sql.push_str(" FROM (SELECT ");
        }
        let columns: Vec<Node> = row_key.iter().map(|name| Node::column(name)).collect();
        for (index, node) in columns.iter().enumerate() {
            self.node(node);
            self.sql.push_str(" AS ");
            self.identifier(&format!("c{index}"));
            self.sql.push_str(", ");
        }
        self.list(&assignments.iter().enumerate().collect::<Vec<_>>(), |writer, (index, assignment)| {
            writer.assigned(assignment);
            writer.sql.push_str(" AS ");
            writer.identifier(&format!("c{}", row_key.len() + index));
        });
        self.sql.push_str(" FROM ");
        self.table(table);
        self.rows_of(table, key, model);
        if is_beside {
            // Merged into the statement, the subquery could not read the table.
            self.sql.push_str(&self.dialect.limit_offset(Some(MOST_ROWS), None));
        }
        self.sql.push_str(") AS ");
        self.identifier(&values);
        if is_beside {
            set(self);
        }
        for (index, name) in row_key.iter().enumerate() {
            self.sql.push_str(if index > 0 { " AND " } else { " WHERE " });
            self.identifier(&own_name);
            self.sql.push('.');
            self.identifier(name);
            self.sql.push_str(" = ");
            column(self, index);
        }
    }

    fn filter(&mut self, state: &QueryModel) {
        if let Some(filter) = &state.filter {
            self.sql.push_str(" WHERE ");
            self.condition(filter);
        }
    }

    /// `node` where the database needs a condition.
    fn condition(&mut self, node: &Node) {
        match node {
            node if self.dialect.has_booleans() => self.node(node),
            Node::Outer(inner) => {
                let subquery = self.scopes.outer();
                self.condition(inner);
                self.scopes.leave(subquery);
            }
            node if is_condition(node) => self.write(node),
            Node::Value(Value::Bool(flag)) => self.sql.push_str(if *flag { "1 = 1" } else { "1 = 0" }),
            node => {
                self.child(node, COMPARISON, true);
                self.sql.push_str(" = 1");
            }
        }
    }

    /// The same as [`child`](Self::child) for a condition.
    fn child_condition(&mut self, node: &Node, parent: u8, parenthesize_equal: bool) {
        if self.dialect.has_booleans() {
            return self.child(node, parent, parenthesize_equal);
        }
        let own = if is_condition(node) { precedence(node) } else { COMPARISON };
        let wrap = own < parent || (own == parent && parenthesize_equal);
        self.sql.push_str(if wrap { "(" } else { "" });
        self.condition(node);
        self.sql.push_str(if wrap { ")" } else { "" });
    }

    fn child(&mut self, node: &Node, parent: u8, parenthesize_equal: bool) {
        // A condition becomes a `CAST`.
        let own = if self.dialect.has_booleans() || !is_condition(node) { precedence(node) } else { ATOM };
        let wrap = own < parent || (own == parent && parenthesize_equal);
        if wrap {
            self.sql.push('(');
        }
        self.node(node);
        if wrap {
            self.sql.push(')');
        }
    }

    /// How the values of `node` compare, where the database stores them as text.
    fn kind(&self, node: &Node) -> ValueKind {
        if self.dialect.has_decimals() { ValueKind::Plain } else { kind_of(node) }
    }

    /// Writes the collation that sorts text of `kind` as the values it stands for.
    fn collation(&mut self, kind: ValueKind) {
        self.sql.push_str(match kind {
            ValueKind::Plain => "",
            ValueKind::Decimal => " COLLATE linqrs_decimal",
            ValueKind::Instant => " COLLATE linqrs_instant",
            ValueKind::Duration => " COLLATE linqrs_duration",
        });
    }

    /// `node` as a sort key, a group key or another operand that is compared with its like.
    fn collated(&mut self, node: &Node) {
        match self.kind(node) {
            ValueKind::Plain => self.node(node),
            kind => {
                self.child(node, ATOM, false);
                self.collation(kind);
            }
        }
    }

    fn call(&mut self, function: &str, args: &[&Node]) {
        self.sql.push_str(function);
        self.sql.push('(');
        self.list(args, |writer, arg| writer.node(arg));
        self.sql.push(')');
    }

    /// An operator between values that the database stores as text.
    fn typed_operator(&mut self, kind: ValueKind, op: BinaryOp, left: &Node, right: &Node) {
        if let Some(function) = decimal_operator(op) {
            self.call(function, &[left, right]);
        } else if kind == ValueKind::Decimal {
            // The column may also hold numbers, which a collation does not compare with text.
            self.call("linqrs_compare", &[left, right]);
            self.sql.push_str(&format!(" {} 0", operator(op)));
        } else {
            self.child(left, COMPARISON, true);
            self.sql.push_str(&format!(" {} ", operator(op)));
            self.child(right, ATOM, false);
            self.collation(kind);
        }
    }

    fn function_name(&self, function: Function) -> &'static str {
        match function {
            Function::Lower => "LOWER",
            Function::Upper => "UPPER",
            Function::Length => self.dialect.length_function(),
            Function::Trim => "TRIM",
            Function::TrimStart => "LTRIM",
            Function::TrimEnd => "RTRIM",
            Function::Replace => "REPLACE",
            Function::Concat => "CONCAT",
            Function::Substring => "SUBSTR",
            Function::Abs => "ABS",
            Function::Round => "ROUND",
            Function::Floor => "FLOOR",
            Function::Ceiling => "CEILING",
            Function::Sqrt => "SQRT",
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
            Function::Find | Function::Separated => unreachable!("written on their own"),
            Function::Power => "POWER",
            Function::DatePart(_) | Function::DateMath(..) | Function::Json(..) => unreachable!("the dialect writes these"),
            Function::Random => self.dialect.random_function(),
        }
    }

    /// The text of `node`, for the dialect to put into its own. The parameters go to the statement.
    fn text(&mut self, node: &Node) -> String {
        let before = std::mem::take(&mut self.sql);
        self.node(node);
        std::mem::replace(&mut self.sql, before)
    }

    fn node(&mut self, node: &Node) {
        let Some(key) = self.repeated.iter().position(|(key, _)| key == node) else {
            return self.write_value(node);
        };
        let sql = match self.repeated[key].1.clone() {
            Some(sql) => sql,
            None => {
                let before = std::mem::take(&mut self.sql);
                let literals = std::mem::replace(&mut self.writes_literals, true);
                self.write_value(node);
                self.writes_literals = literals;
                std::mem::replace(&mut self.sql, before)
            }
        };
        self.sql.push_str(&sql);
        self.repeated[key].1 = Some(sql);
    }

    /// `node` where the database needs a value.
    fn write_value(&mut self, node: &Node) {
        if self.dialect.has_booleans() || !is_condition(node) || matches!(node, Node::Outer(_)) {
            return self.write(node);
        }
        self.sql.push_str("CAST(CASE WHEN ");
        self.write(node);
        self.sql.push_str(" THEN 1 ELSE 0 END AS BIT)");
    }

    fn write(&mut self, node: &Node) {
        // Only the value itself is beside it, and not one in a node around it.
        let (beside, is_alone) = (std::mem::take(&mut self.beside), std::mem::take(&mut self.is_alone));
        match node {
            Node::Column { table, name, .. } => {
                self.qualifier(*table);
                self.identifier(name);
            }
            Node::Related { .. } => unreachable!("{UNJOINED}"),
            Node::Outer(node) => {
                let subquery = self.scopes.outer();
                self.node(node);
                self.scopes.leave(subquery);
            }
            Node::Value(value) => self.value(value, beside, is_alone),
            Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), operand, null) | Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), null, operand) if is_null(null) => {
                self.child(operand, COMPARISON, true);
                self.sql.push_str(if *op == BinaryOp::Eq { " IS NULL" } else { " IS NOT NULL" });
            }
            Node::Binary(op, left, right) if binary_precedence(*op) >= COMPARISON && (self.kind(left), self.kind(right)) != (ValueKind::Plain, ValueKind::Plain) => {
                let kind = if self.kind(left) == ValueKind::Plain { self.kind(right) } else { self.kind(left) };
                self.typed_operator(kind, *op, left, right);
            }
            Node::Binary(op, left, right) if binary_precedence(*op) == COMPARISON && self.counts(&[left, right]) => {
                self.count(left);
                self.sql.push_str(&format!(" {} ", operator(*op)));
                self.count(right);
            }
            Node::Binary(op @ (BinaryOp::And | BinaryOp::Or), left, right) if !self.dialect.has_booleans() => {
                let own = binary_precedence(*op);
                self.child_condition(left, own, false);
                self.sql.push_str(&format!(" {} ", operator(*op)));
                self.child_condition(right, own, !matches!(&**right, Node::Binary(right_op, ..) if right_op == op));
            }
            Node::Binary(BinaryOp::Rem, left, right) if self.dialect.remainder("", "", type_of(node)).is_some() => {
                let [left, right] = [left, right].map(|operand| self.text(operand));
                self.sql.push_str(&self.dialect.remainder(&left, &right, type_of(node)).unwrap_or_default());
            }
            Node::Binary(op, left, right) => {
                let own = binary_precedence(*op);
                let chains = matches!(op, BinaryOp::And | BinaryOp::Or);
                let (left_type, right_type) = if chains { Default::default() } else { (type_of(left), type_of(right)) };
                let divides = *op == BinaryOp::Div && is_integer(left_type) && is_integer(right_type);
                self.beside(right_type, false, |writer| writer.child(left, own, own == COMPARISON));
                self.sql.push(' ');
                self.sql.push_str(if divides { self.dialect.integer_division() } else { operator(*op) });
                self.sql.push(' ');
                let same_chain = chains && matches!(&**right, Node::Binary(right_op, ..) if right_op == op);
                self.beside(left_type, false, |writer| writer.child(right, own, !same_chain));
            }
            Node::Not(operand) => {
                self.sql.push_str("NOT ");
                self.child_condition(operand, NOT, false);
            }
            Node::Neg(operand) if self.kind(operand) == ValueKind::Decimal => self.call("linqrs_neg", &[operand]),
            Node::Neg(operand) => {
                self.sql.push('-');
                self.child(operand, UNARY, true);
            }
            Node::Like { target, pattern, kind: LikeKind::Contains } if self.dialect.like_ignores_case() || !is_known(pattern) => {
                let [target, pattern] = [target, pattern].map(|text| self.text(text));
                self.sql.push_str(&self.dialect.contains(&target, &pattern));
            }
            // In a pattern, `%` and `_` of a column would be wildcards.
            Node::Like { target, pattern, kind: kind @ (LikeKind::StartsWith | LikeKind::EndsWith) } if !is_known(pattern) => {
                let has_numbers = self.dialect.top(1).is_some();
                if has_numbers {
                    let [text, part] = [target, pattern].map(|text| self.text(text));
                    let length = self.dialect.length(&part);
                    // Counted from the start, which a longer part would come before.
                    let start = if *kind == LikeKind::StartsWith { "1".to_owned() } else { format!("{} - {length} + 1", self.dialect.length(&text)) };
                    let found = self.dialect.substring(&text, &start, &length);
                    let fits = format!("{length} <= {}", self.dialect.length(&text));
                    self.sql.push_str(&format!("CASE WHEN {fits} THEN {found} END = {part}"));
                    return;
                }
                let length = self.dialect.length_function();
                self.sql.push_str("SUBSTR(");
                self.node(target);
                self.sql.push_str(", ");
                if *kind == LikeKind::StartsWith {
                    self.sql.push_str("1, ");
                    self.call(length, &[pattern]);
                } else {
                    // Counted from the start, since a length of 0 from the end is the whole text on SQLite.
                    self.call(length, &[target]);
                    self.sql.push_str(" - ");
                    self.call(length, &[pattern]);
                    self.sql.push_str(" + 1");
                }
                self.sql.push_str(") = ");
                self.child(pattern, COMPARISON, true);
            }
            Node::Like { target, pattern, kind } => {
                self.child(target, COMPARISON, true);
                self.sql.push_str(" LIKE ");
                match (&**pattern, kind) {
                    (Node::Value(Value::Text(text)), kind) if *kind != LikeKind::Pattern => {
                        self.param(Value::Text(self.dialect.like_pattern(*kind, text)));
                        self.sql.push_str(self.dialect.like_escape());
                    }
                    (pattern, _) => self.child(pattern, COMPARISON, true),
                }
            }
            Node::IsNull { target, negated } => {
                self.child(target, COMPARISON, true);
                self.sql.push_str(if *negated { " IS NOT NULL" } else { " IS NULL" });
            }
            Node::In { values, .. } if values.is_empty() => self.sql.push_str("1 = 0"),
            Node::In { target, values } => {
                match self.kind(target) {
                    ValueKind::Plain => self.child(target, COMPARISON, true),
                    _ => self.collated(target),
                }
                self.sql.push_str(" IN (");
                let of = type_of(target);
                if of == StoreType::Duration && self.counts(&[target]) {
                    self.list(values, |writer, value| writer.count(&Node::Value(value.clone())));
                } else {
                    self.list(values, |writer, value| writer.value(value, of, false));
                }
                self.sql.push(')');
            }
            Node::Subquery(query) => {
                self.sql.push('(');
                self.rows(query, true);
                self.sql.push(')');
            }
            Node::Exists { query, negated } => {
                self.sql.push_str(if *negated { "NOT EXISTS (" } else { "EXISTS (" });
                self.rows(query, true);
                self.sql.push(')');
            }
            Node::InQuery { target, query } if is_null(target) => {
                // `NULL IN (...)` is never true, while set operators take `NULL` for a value.
                self.sql.push_str("EXISTS (");
                self.operand(query, true);
                self.sql.push_str(set_keyword(SetOperator::Intersect));
                self.sql.push_str("SELECT NULL)");
            }
            Node::InQuery { target, query } => {
                let rows = if self.dialect.has_decimals() { ValueKind::Plain } else { kind_of_rows(query) };
                match (self.kind(target), rows) {
                    (ValueKind::Plain, ValueKind::Plain) => self.child(target, COMPARISON, true),
                    (ValueKind::Plain, kind) | (kind, _) => {
                        self.child(target, ATOM, false);
                        self.collation(kind);
                    }
                }
                self.sql.push_str(" IN (");
                if self.dialect.reads_changed_table() { self.rows(query, true) } else { self.operand(query, true) }
                self.sql.push(')');
            }
            Node::Function(Function::Concat, texts) => {
                let dialect = self.dialect;
                let texts = texts.iter().map(|text| {
                    let before = std::mem::take(&mut self.sql);
                    self.child(text, ATOM, false);
                    std::mem::replace(&mut self.sql, before)
                });
                let joined = texts.reduce(|left, right| dialect.concat(&left, &right));
                self.sql.push_str(&joined.expect("`+` joins two texts"));
            }
            Node::Function(Function::DatePart(part), args) => {
                let kind = match self.kind(&args[0]) {
                    ValueKind::Plain if self.dialect.has_decimals() && type_of(&args[0]) == StoreType::Instant => ValueKind::Instant,
                    kind => kind,
                };
                let operand = self.text(&args[0]);
                self.sql.push_str(&self.dialect.date_part(*part, &operand, kind));
            }
            Node::Function(Function::DateMath(math, of), args) => {
                let counts = self.dialect.microseconds("").is_some();
                let is_duration = |position: usize| match math {
                    DateMath::After | DateMath::Before => position == 1,
                    DateMath::AddDurations | DateMath::SubtractDurations | DateMath::Whole(_) | DateMath::Seconds => true,
                    DateMath::Between | DateMath::AddMonths | DateMath::Of(_) => false,
                };
                let operand = |(position, arg): (usize, &Node)| {
                    let before = std::mem::take(&mut self.sql);
                    if counts && is_duration(position) {
                        self.count(arg);
                    } else {
                        let of = if is_duration(position) { StoreType::Duration } else if matches!(math, DateMath::Between) || position == 0 { *of } else { StoreType::Unknown };
                        self.beside(of, true, |writer| writer.node(arg));
                    }
                    std::mem::replace(&mut self.sql, before)
                };
                let operands: Vec<String> = args.iter().enumerate().map(operand).collect();
                let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
                self.sql.push_str(&self.dialect.date_math(*math, &operands, *of).expect(NO_DATE_MATH));
            }
            Node::Function(Function::Json(function, store), args) => {
                let document = self.text(&args[0]);
                let answer = match (function, args.get(1)) {
                    (JsonFunction::Set, Some(Node::Value(Value::Text(path)))) => {
                        let before = std::mem::take(&mut self.sql);
                        // A decimal is a text in a document, and need not become a number before.
                        let of = if *store == StoreType::Decimal && matches!(args[2], Node::Value(_)) { StoreType::Text } else { *store };
                        self.beside(of, true, |writer| writer.node(&args[2]));
                        let value = std::mem::replace(&mut self.sql, before);
                        self.dialect.json(*function, &[&document, &format!("'{path}'"), &value], *store)
                    }
                    // The path is part of the statement, since not every database takes a parameter there.
                    (JsonFunction::Value, Some(Node::Value(Value::Text(path)))) => self.dialect.json(*function, &[&document, &format!("'{path}'")], *store),
                    (_, Some(part)) => {
                        let part = self.text(part);
                        self.dialect.json(*function, &[&document, &part], *store)
                    }
                    (_, None) => self.dialect.json(*function, &[&document], *store),
                };
                self.sql.push_str(&answer.expect(NO_JSON));
            }
            Node::Function(Function::Substring, args) if args.len() == 3 => {
                let [text, start, length] = [0, 1, 2].map(|index| self.text(&args[index]));
                self.sql.push_str(&self.dialect.substring(&text, &start, &length));
            }
            Node::Function(Function::Find, args) => {
                let [text, part] = [0, 1].map(|index| self.text(&args[index]));
                self.sql.push_str(&format!("(NULLIF({}, 0) - 1)", self.dialect.position(&text, &part)));
            }
            Node::Function(Function::Length, args) => {
                let text = self.text(&args[0]);
                self.sql.push_str(&self.dialect.length(&text));
            }
            Node::Function(function @ (Function::Least | Function::Greatest), args) => {
                let of = type_of(node);
                let counts = self.counts(&args.iter().collect::<Vec<_>>());
                let kind = self.kind(node);
                let operands: Vec<String> = args
                    .iter()
                    .map(|arg| {
                        let before = std::mem::take(&mut self.sql);
                        if counts { self.count(arg) } else { self.beside(of, true, |writer| writer.node(arg)) }
                        self.collation(kind);
                        std::mem::replace(&mut self.sql, before)
                    })
                    .collect();
                let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
                let name = self.function_name(*function);
                self.sql.push_str(&self.dialect.function(*function, &operands, of).unwrap_or_else(|| format!("{name}({})", operands.join(", "))));
            }
            Node::Function(function @ (Function::Truncate | Function::Sign | Function::Log10), args) if self.kind(node) != ValueKind::Decimal => {
                let operand = self.text(&args[0]);
                let name = self.function_name(*function);
                self.sql.push_str(&self.dialect.function(*function, &[&operand], type_of(node)).unwrap_or_else(|| format!("{name}({operand})")));
            }
            Node::Function(function, args) if !self.dialect.has_booleans() => {
                let operands: Vec<String> = args.iter().map(|arg| self.text(arg)).collect();
                let operands: Vec<&str> = operands.iter().map(String::as_str).collect();
                let name = self.function_name(*function);
                self.sql.push_str(&self.dialect.function(*function, &operands, type_of(node)).unwrap_or_else(|| format!("{name}({})", operands.join(", "))));
            }
            Node::Function(function, args) => {
                let decimal = if self.kind(node) == ValueKind::Decimal { decimal_function(*function) } else { None };
                self.sql.push_str(decimal.unwrap_or_else(|| self.function_name(*function)));
                self.sql.push('(');
                self.list(args, |writer, arg| writer.node(arg));
                self.sql.push(')');
            }
            Node::Aggregate(AggregateFunction::Sum, Some(argument)) if self.kind(argument) == ValueKind::Decimal => self.call("linqrs_sum", &[argument]),
            Node::Aggregate(AggregateFunction::Sum, Some(argument)) => {
                let before = std::mem::take(&mut self.sql);
                if type_of(argument) == StoreType::Duration && self.dialect.microseconds("").is_some() { self.count(argument) } else { self.node(argument) }
                let text = std::mem::replace(&mut self.sql, before);
                self.sql.push_str(&self.dialect.sum(&text, type_of(argument)));
            }
            Node::Aggregate(AggregateFunction::Join, Some(argument)) => {
                let Node::Function(Function::Separated, parts) = &**argument else {
                    unreachable!("`join_text` has a text and a separator");
                };
                let text = self.text(&parts[0]);
                let before = std::mem::take(&mut self.sql);
                match &parts[1] {
                    // Not every database takes a parameter there.
                    Node::Value(separator) if self.dialect.literal(separator).is_some() => self.sql = format!("0x{}", separator_hex(separator)),
                    separator => self.node(separator),
                }
                let separator = std::mem::replace(&mut self.sql, before);
                self.sql.push_str(&self.dialect.join_text(&text, &separator));
            }
            Node::Aggregate(AggregateFunction::Average, Some(argument)) => {
                let text = self.text(argument);
                self.sql.push_str(&self.dialect.average(&text));
            }
            Node::Aggregate(function, argument) => {
                self.sql.push_str(aggregate_name(*function));
                self.sql.push('(');
                match (function, argument) {
                    (AggregateFunction::Min | AggregateFunction::Max, Some(argument)) => self.collated(argument),
                    (_, Some(argument)) => self.node(argument),
                    (_, None) => self.sql.push('*'),
                }
                self.sql.push(')');
            }
            Node::Cast { operand, .. } if self.kind(node) == ValueKind::Decimal => self.call("linqrs_decimal", &[operand]),
            Node::Cast { operand, from, to } => {
                let text = self.text(operand);
                match self.dialect.cast(&text, *from, *to) {
                    Some(cast) => self.sql.push_str(&cast),
                    None if precedence(operand) == ATOM => self.sql.push_str(&text),
                    None => self.sql.push_str(&format!("({text})")),
                }
            }
            Node::Coalesce(value, fallback) if self.counts(&[value, fallback]) => self.count(node),
            Node::Coalesce(value, fallback) => {
                let of = if type_of(node) == StoreType::Unknown { beside } else { type_of(node) };
                self.sql.push_str("COALESCE(");
                self.beside(of, true, |writer| writer.node(value));
                self.sql.push_str(", ");
                self.beside(of, true, |writer| writer.node(fallback));
                self.sql.push(')');
            }
            Node::Case { .. } if self.counts(&[node]) => self.count(node),
            Node::Case { branches, otherwise } => {
                let of = if type_of(node) == StoreType::Unknown { beside } else { type_of(node) };
                self.sql.push_str("CASE");
                for (condition, value) in branches {
                    self.sql.push_str(" WHEN ");
                    self.condition(condition);
                    self.sql.push_str(" THEN ");
                    self.beside(of, true, |writer| writer.node(value));
                }
                self.sql.push_str(" ELSE ");
                self.beside(of, true, |writer| writer.node(otherwise));
                self.sql.push_str(" END");
            }
        }
    }
}

/// More rows than a table has.
const MOST_ROWS: u64 = i64::MAX as u64;
