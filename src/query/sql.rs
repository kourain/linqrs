use super::expr::{AggregateFunction, Assignment, BinaryOp, Function, LikeKind, Node};
use super::{Dialect, Direction, JoinKind, QueryModel, SetOperator, Source, Statement, Translator, Value};

/// SQL text and the parameters to bind to its placeholders, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlQuery {
    pub sql: String,
    pub params: Vec<Value>,
}

/// `DELETE` of the rows of `table` that `model` selects, for `execute_delete`.
pub(crate) fn delete<D: Dialect + ?Sized>(dialect: &D, table: &'static str, key: &[&'static str], model: &QueryModel) -> SqlQuery {
    let mut writer = Writer::new(dialect);
    writer.sql.push_str("DELETE FROM ");
    writer.identifier(table);
    writer.rows_of(key, model);
    writer.finish()
}

/// `UPDATE` of the rows of `table` that `model` selects, for `execute_update`.
pub(crate) fn update<D: Dialect + ?Sized>(dialect: &D, table: &'static str, key: &[&'static str], model: &QueryModel, assignments: &[Assignment]) -> SqlQuery {
    assert!(!assignments.is_empty(), "execute_update needs at least one `set`");
    let mut writer = Writer::new(dialect);
    writer.sql.push_str("UPDATE ");
    writer.identifier(table);
    writer.sql.push_str(" SET ");
    writer.list(assignments, |writer, assignment| {
        writer.identifier(assignment.column());
        writer.sql.push_str(" = ");
        writer.node(assignment.value());
    });
    writer.rows_of(key, model);
    writer.finish()
}

/// The rows of `model` whose `key` is one of `keys`, read as `projection`, for an include. The
/// paging of `model` counts the rows of each key on their own, as `Skip` and `Take` in a filtered
/// include do: the rows are numbered by key, as Entity Framework numbers them.
pub(crate) fn rows_of_keys<D: Dialect + ?Sized>(dialect: &D, model: &QueryModel, projection: &[Node], key: &Node, keys: &[Value]) -> SqlQuery {
    let mut model = model.clone();
    let is_paged = model.is_paged();
    let (skip, take) = (model.skip.take(), model.take.take());
    if is_paged && model.distinct {
        // `DISTINCT` applies after the rows are numbered, so it goes into a subquery.
        let ordering = std::mem::take(&mut model.ordering);
        model = QueryModel::new(Source::Subquery {
            query: Box::new(model),
            alias: None,
        });
        model.ordering = ordering;
    }
    let has_key = Node::In {
        target: Box::new(key.clone()),
        values: keys.to_vec(),
    };
    model.filter = Some(match model.filter.take() {
        Some(filter) => Node::Binary(BinaryOp::And, Box::new(filter), Box::new(has_key)),
        None => has_key,
    });
    let mut writer = Writer::new(dialect);
    if is_paged {
        writer.numbered(&model, projection, key, skip.unwrap_or(0), take);
    } else {
        model.projection = Some(projection.to_vec());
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
        writer.statement(statement);
        writer.finish()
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
    }
}

fn precedence(node: &Node) -> u8 {
    match node {
        Node::Binary(op, ..) => binary_precedence(*op),
        Node::Not(_) => NOT,
        Node::Like { .. } | Node::IsNull { .. } | Node::In { .. } => COMPARISON,
        Node::Neg(_) => UNARY,
        Node::Column { .. } | Node::Value(_) | Node::Function(..) | Node::Aggregate(..) | Node::Coalesce(..) | Node::Case { .. } => ATOM,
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
    }
}

fn aggregate_name(function: AggregateFunction) -> &'static str {
    match function {
        AggregateFunction::Count => "COUNT",
        AggregateFunction::Sum => "SUM",
        AggregateFunction::Min => "MIN",
        AggregateFunction::Max => "MAX",
        AggregateFunction::Average => "AVG",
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
    aliases: usize,
}

impl<'d, D: Dialect + ?Sized> Writer<'d, D> {
    fn new(dialect: &'d D) -> Self {
        Self {
            dialect,
            sql: String::new(),
            params: Vec::new(),
            aliases: 0,
        }
    }

    fn finish(self) -> SqlQuery {
        SqlQuery { sql: self.sql, params: self.params }
    }

    fn identifier(&mut self, name: &str) {
        let quoted = self.dialect.quote_identifier(name);
        self.sql.push_str(&quoted);
    }

    /// A generated name for a subquery outside joins: `t0`, `t1` and so on.
    fn alias(&mut self) {
        let alias = format!("t{}", self.aliases);
        self.aliases += 1;
        self.identifier(&alias);
    }

    /// The alias of the table at `position` in a join: `j0`, `j1` and so on.
    fn join_alias(&mut self, position: u8) {
        self.identifier(&format!("j{position}"));
    }

    fn param(&mut self, value: Value) {
        self.params.push(value);
        let placeholder = self.dialect.placeholder(self.params.len());
        self.sql.push_str(&placeholder);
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
            Statement::Select(model) => self.select(model),
            Statement::Count(model) => {
                self.sql.push_str("SELECT COUNT(*)");
                self.over(model);
            }
            Statement::Exists(model) => {
                self.sql.push_str("SELECT EXISTS (");
                self.select(model);
                self.sql.push(')');
            }
            Statement::NotExists(model) => {
                self.sql.push_str("SELECT NOT EXISTS (");
                self.select(model);
                self.sql.push(')');
            }
            Statement::Aggregate { model, expression } => {
                self.sql.push_str("SELECT ");
                self.node(expression);
                self.over(model);
            }
            Statement::Contains { model, value } => {
                self.sql.push_str("SELECT ");
                self.param(value.clone());
                self.sql.push_str(" IN (");
                self.select(model);
                self.sql.push(')');
            }
        }
    }

    /// The `FROM` clause of a count or an aggregate: the query's own source and filter when
    /// it is plain, otherwise the whole query as a subquery.
    fn over(&mut self, model: &QueryModel) {
        self.sql.push_str(" FROM ");
        if model.is_plain() {
            self.source(&model.source);
            self.filter(model);
        } else {
            self.sql.push('(');
            self.select(model);
            self.sql.push_str(") AS ");
            self.alias();
        }
    }

    fn select(&mut self, state: &QueryModel) {
        self.sql.push_str("SELECT ");
        if state.distinct {
            self.sql.push_str("DISTINCT ");
        }
        match &state.projection {
            Some(nodes) => self.list(nodes, |writer, node| writer.node(node)),
            None => self.all_columns(&state.source),
        }
        self.sql.push_str(" FROM ");
        self.source(&state.source);
        self.filter(state);
        if !state.group_by.is_empty() {
            self.sql.push_str(" GROUP BY ");
            self.list(&state.group_by, |writer, node| writer.node(node));
        }
        if let Some(having) = &state.having {
            self.sql.push_str(" HAVING ");
            self.node(having);
        }
        self.ordering(&state.ordering);
        let paging = self.dialect.limit_offset(state.take, state.skip);
        self.sql.push_str(&paging);
    }

    fn ordering(&mut self, ordering: &[(Node, Direction)]) {
        if ordering.is_empty() {
            return;
        }
        self.sql.push_str(" ORDER BY ");
        self.list(ordering, |writer, (node, direction)| {
            writer.node(node);
            if *direction == Direction::Descending {
                writer.sql.push_str(" DESC");
            }
        });
    }

    /// The rows of `model` read as `projection`, from the one at `skip` and at most `take` for
    /// each value of `key`, in the order of `model`.
    fn numbered(&mut self, model: &QueryModel, projection: &[Node], key: &Node, skip: u64, take: Option<u64>) {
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
        self.node(key);
        self.ordering(&model.ordering);
        self.sql.push_str(") AS ");
        self.identifier("row");
        self.sql.push_str(" FROM ");
        self.source(&model.source);
        self.filter(model);
        self.sql.push_str(") AS ");
        self.alias();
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

    fn all_columns(&mut self, source: &Source) {
        match source {
            Source::Table { columns, alias, .. } => self.list(columns, |writer, column| {
                if let Some(alias) = alias {
                    writer.join_alias(*alias);
                    writer.sql.push('.');
                }
                writer.identifier(column);
            }),
            Source::Subquery { alias: Some(alias), .. } => {
                self.join_alias(*alias);
                self.sql.push_str(".*");
            }
            Source::Join { left, right, .. } => {
                self.all_columns(left);
                self.sql.push_str(", ");
                self.all_columns(right);
            }
            _ => self.sql.push('*'),
        }
    }

    fn source(&mut self, source: &Source) {
        match source {
            Source::Table { name, alias, .. } => {
                self.identifier(name);
                if let Some(alias) = alias {
                    self.sql.push_str(" AS ");
                    self.join_alias(*alias);
                }
            }
            Source::Subquery { query, alias } => {
                self.sql.push('(');
                self.select(query);
                self.sql.push_str(") AS ");
                match alias {
                    Some(alias) => self.join_alias(*alias),
                    None => self.alias(),
                }
            }
            Source::Join { kind, left, right, on } => {
                self.source(left);
                self.sql.push_str(join_keyword(*kind));
                self.source(right);
                if let Some(on) = on {
                    self.sql.push_str(" ON ");
                    self.node(on);
                }
            }
            Source::Compound { operator, left, right } => {
                self.sql.push('(');
                self.operand(left);
                self.sql.push_str(set_keyword(*operator));
                self.operand(right);
                self.sql.push_str(") AS ");
                self.alias();
            }
        }
    }

    /// One side of a set operator. SQLite allows no `ORDER BY` or `LIMIT` there, so a query
    /// with them becomes a subquery.
    fn operand(&mut self, model: &QueryModel) {
        if model.ordering.is_empty() && !model.is_paged() {
            self.select(model);
        } else {
            self.sql.push_str("SELECT * FROM (");
            self.select(model);
            self.sql.push_str(") AS ");
            self.alias();
        }
    }

    /// The `WHERE` clause of an `UPDATE` or `DELETE` that changes the rows `model` selects:
    /// its own filter, or else `key IN (SELECT key ...)`, as Entity Framework does for a query
    /// with `Skip` or `Take`.
    fn rows_of(&mut self, key: &[&'static str], model: &QueryModel) {
        if filters_only(model) {
            self.filter(model);
            return;
        }
        assert!(!key.is_empty(), "execute_update and execute_delete need a key on a query with skip, take or distinct");
        let columns: Vec<Node> = key.iter().map(|name| Node::Column { table: None, name }).collect();
        self.sql.push_str(" WHERE ");
        if key.len() > 1 {
            self.sql.push('(');
        }
        self.list(key, |writer, name| writer.identifier(name));
        if key.len() > 1 {
            self.sql.push(')');
        }
        self.sql.push_str(" IN (");
        let mut rows = model.clone();
        rows.projection = Some(columns);
        self.select(&rows);
        self.sql.push(')');
    }

    fn filter(&mut self, state: &QueryModel) {
        if let Some(filter) = &state.filter {
            self.sql.push_str(" WHERE ");
            self.node(filter);
        }
    }

    fn child(&mut self, node: &Node, parent: u8, parenthesize_equal: bool) {
        let own = precedence(node);
        let wrap = own < parent || (own == parent && parenthesize_equal);
        if wrap {
            self.sql.push('(');
        }
        self.node(node);
        if wrap {
            self.sql.push(')');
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
            Function::Substring => "SUBSTR",
            Function::Abs => "ABS",
            Function::Round => "ROUND",
            Function::Floor => "FLOOR",
            Function::Ceiling => "CEILING",
            Function::Sqrt => "SQRT",
            Function::Power => "POWER",
            Function::Random => self.dialect.random_function(),
        }
    }

    fn node(&mut self, node: &Node) {
        match node {
            Node::Column { table, name } => {
                if let Some(table) = table {
                    self.join_alias(*table);
                    self.sql.push('.');
                }
                self.identifier(name);
            }
            Node::Value(value) => self.param(value.clone()),
            Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), operand, null) | Node::Binary(op @ (BinaryOp::Eq | BinaryOp::Ne), null, operand) if **null == Node::Value(Value::Null) => {
                self.child(operand, COMPARISON, true);
                self.sql.push_str(if *op == BinaryOp::Eq { " IS NULL" } else { " IS NOT NULL" });
            }
            Node::Binary(op, left, right) => {
                let own = binary_precedence(*op);
                let chains = matches!(op, BinaryOp::And | BinaryOp::Or);
                self.child(left, own, own == COMPARISON);
                self.sql.push(' ');
                self.sql.push_str(operator(*op));
                self.sql.push(' ');
                let same_chain = chains && matches!(&**right, Node::Binary(right_op, ..) if right_op == op);
                self.child(right, own, !same_chain);
            }
            Node::Not(operand) => {
                self.sql.push_str("NOT ");
                self.child(operand, NOT, false);
            }
            Node::Neg(operand) => {
                self.sql.push('-');
                self.child(operand, UNARY, true);
            }
            Node::Like { target, pattern, kind } => {
                self.child(target, COMPARISON, true);
                self.sql.push_str(" LIKE ");
                match (&**pattern, kind) {
                    (Node::Value(Value::Text(text)), LikeKind::Pattern) => self.param(Value::Text(text.clone())),
                    (Node::Value(Value::Text(text)), _) => {
                        self.param(Value::Text(kind.pattern(text)));
                        self.sql.push_str(self.dialect.like_escape());
                    }
                    (pattern, LikeKind::Pattern) => self.child(pattern, COMPARISON, true),
                    (pattern, _) => {
                        let mut inner = Writer::new(self.dialect);
                        inner.params = std::mem::take(&mut self.params);
                        inner.node(pattern);
                        self.params = inner.params;
                        let operand = format!("({})", inner.sql);
                        let pattern = match kind {
                            LikeKind::StartsWith => self.dialect.concat(&operand, "'%'"),
                            LikeKind::EndsWith => self.dialect.concat("'%'", &operand),
                            _ => self.dialect.concat(&self.dialect.concat("'%'", &operand), "'%'"),
                        };
                        self.sql.push('(');
                        self.sql.push_str(&pattern);
                        self.sql.push(')');
                    }
                }
            }
            Node::IsNull { target, negated } => {
                self.child(target, COMPARISON, true);
                self.sql.push_str(if *negated { " IS NOT NULL" } else { " IS NULL" });
            }
            Node::In { values, .. } if values.is_empty() => self.sql.push_str("1 = 0"),
            Node::In { target, values } => {
                self.child(target, COMPARISON, true);
                self.sql.push_str(" IN (");
                self.list(values, |writer, value| writer.param(value.clone()));
                self.sql.push(')');
            }
            Node::Function(function, args) => {
                self.sql.push_str(self.function_name(*function));
                self.sql.push('(');
                self.list(args, |writer, arg| writer.node(arg));
                self.sql.push(')');
            }
            Node::Aggregate(function, argument) => {
                self.sql.push_str(aggregate_name(*function));
                self.sql.push('(');
                match argument {
                    Some(argument) => self.node(argument),
                    None => self.sql.push('*'),
                }
                self.sql.push(')');
            }
            Node::Coalesce(value, fallback) => {
                self.sql.push_str("COALESCE(");
                self.node(value);
                self.sql.push_str(", ");
                self.node(fallback);
                self.sql.push(')');
            }
            Node::Case { branches, otherwise } => {
                self.sql.push_str("CASE");
                for (condition, value) in branches {
                    self.sql.push_str(" WHEN ");
                    self.node(condition);
                    self.sql.push_str(" THEN ");
                    self.node(value);
                }
                self.sql.push_str(" ELSE ");
                self.node(otherwise);
                self.sql.push_str(" END");
            }
        }
    }
}
