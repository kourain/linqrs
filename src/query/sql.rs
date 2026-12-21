use super::expr::{BinaryOp, Function, LikeKind, Node};
use super::{Dialect, Direction, QueryModel, Source, Statement, Translator, Value};

/// SQL text and the parameters to bind to its placeholders, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlQuery {
    pub sql: String,
    pub params: Vec<Value>,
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
        Node::Column(_) | Node::Value(_) | Node::Function(..) => ATOM,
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

    fn alias(&mut self) {
        let alias = self.dialect.quote_identifier(&format!("t{}", self.aliases));
        self.aliases += 1;
        self.sql.push_str(&alias);
    }

    fn param(&mut self, value: Value) {
        self.params.push(value);
        let placeholder = self.dialect.placeholder(self.params.len());
        self.sql.push_str(&placeholder);
    }

    fn statement(&mut self, statement: Statement<'_>) {
        match statement {
            Statement::Select(model) => self.select(model),
            Statement::Count(model) if model.is_plain() => {
                self.sql.push_str("SELECT COUNT(*) FROM ");
                self.source(&model.source);
                self.filter(model);
            }
            Statement::Count(model) => {
                self.sql.push_str("SELECT COUNT(*) FROM (");
                self.select(model);
                self.sql.push_str(") AS ");
                self.alias();
            }
            Statement::Exists(model) => {
                self.sql.push_str("SELECT EXISTS (");
                self.select(model);
                self.sql.push(')');
            }
        }
    }

    fn select(&mut self, state: &QueryModel) {
        self.sql.push_str("SELECT ");
        if state.distinct {
            self.sql.push_str("DISTINCT ");
        }
        match (&state.projection, &state.source) {
            (Some(nodes), _) => {
                for (index, node) in nodes.iter().enumerate() {
                    if index > 0 {
                        self.sql.push_str(", ");
                    }
                    self.node(node);
                }
            }
            (None, Source::Table { columns, .. }) => {
                let quoted: Vec<String> = columns.iter().map(|column| self.dialect.quote_identifier(column)).collect();
                self.sql.push_str(&quoted.join(", "));
            }
            (None, Source::Subquery(_)) => self.sql.push('*'),
        }
        self.sql.push_str(" FROM ");
        self.source(&state.source);
        self.filter(state);
        if !state.ordering.is_empty() {
            self.sql.push_str(" ORDER BY ");
            for (index, (node, direction)) in state.ordering.iter().enumerate() {
                if index > 0 {
                    self.sql.push_str(", ");
                }
                self.node(node);
                if *direction == Direction::Descending {
                    self.sql.push_str(" DESC");
                }
            }
        }
        let paging = self.dialect.limit_offset(state.take, state.skip);
        self.sql.push_str(&paging);
    }

    fn source(&mut self, source: &Source) {
        match source {
            Source::Table { name, .. } => {
                let table = self.dialect.quote_identifier(name);
                self.sql.push_str(&table);
            }
            Source::Subquery(inner) => {
                self.sql.push('(');
                self.select(inner);
                self.sql.push_str(") AS ");
                self.alias();
            }
        }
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

    fn node(&mut self, node: &Node) {
        match node {
            Node::Column(name) => {
                let name = self.dialect.quote_identifier(name);
                self.sql.push_str(&name);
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
                if let Node::Value(Value::Text(text)) = &**pattern {
                    self.param(Value::Text(kind.pattern(text)));
                    self.sql.push_str(self.dialect.like_escape());
                } else {
                    let mut inner = Writer::new(self.dialect);
                    inner.params = std::mem::take(&mut self.params);
                    inner.node(pattern);
                    self.params = inner.params;
                    let operand = format!("({})", inner.sql);
                    let pattern = match kind {
                        LikeKind::StartsWith => self.dialect.concat(&operand, "'%'"),
                        LikeKind::EndsWith => self.dialect.concat("'%'", &operand),
                        LikeKind::Contains => self.dialect.concat(&self.dialect.concat("'%'", &operand), "'%'"),
                    };
                    self.sql.push('(');
                    self.sql.push_str(&pattern);
                    self.sql.push(')');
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
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        self.sql.push_str(", ");
                    }
                    self.param(value.clone());
                }
                self.sql.push(')');
            }
            Node::Function(function, operand) => {
                self.sql.push_str(match function {
                    Function::Lower => "LOWER",
                    Function::Upper => "UPPER",
                    Function::Length => self.dialect.length_function(),
                });
                self.sql.push('(');
                self.node(operand);
                self.sql.push(')');
            }
        }
    }
}
