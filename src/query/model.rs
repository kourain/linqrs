use super::{Node, Value};

/// The translator-independent form of a query: the intermediate representation that
/// [`Translator`]s turn into SQL or into another library's query builder.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QueryModel {
    pub source: Source,
    /// The `WHERE` condition. Repeated `where_` calls are already combined with `AND`.
    pub filter: Option<Node>,
    /// The `GROUP BY` keys, empty when the query is not grouped.
    pub group_by: Vec<Node>,
    /// The `HAVING` condition of a grouped query.
    pub having: Option<Node>,
    /// The selected expressions, or `None` for every column of the source.
    pub projection: Option<Vec<Node>>,
    pub ordering: Vec<(Node, Direction)>,
    pub distinct: bool,
    pub skip: Option<u64>,
    pub take: Option<u64>,
    /// Whether a context leaves the entities the query returns untracked, set by
    /// `as_no_tracking`. Translators ignore it.
    pub no_tracking: bool,
}

impl QueryModel {
    pub(crate) fn new(source: Source) -> Self {
        Self {
            source,
            filter: None,
            group_by: Vec::new(),
            having: None,
            projection: None,
            ordering: Vec::new(),
            distinct: false,
            skip: None,
            take: None,
            no_tracking: false,
        }
    }

    /// Whether the model reads a table or a join directly, without `DISTINCT`, grouping,
    /// paging or a subquery, so that a count or an aggregate can skip the subquery.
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
    /// assert!(query!(User::query().where_(|u| u.age > 1)).model().is_plain());
    /// assert!(!User::query().take(1).model().is_plain());
    /// assert!(!User::query().distinct().model().is_plain());
    /// ```
    pub fn is_plain(&self) -> bool {
        matches!(self.source, Source::Table { .. } | Source::Join { .. })
            && !self.distinct
            && self.group_by.is_empty()
            && self.skip.is_none()
            && self.take.is_none()
    }

    /// Whether the model has `LIMIT` or `OFFSET`.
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
    /// assert!(User::query().skip(1).model().is_paged());
    /// assert!(!User::query().model().is_paged());
    /// ```
    pub fn is_paged(&self) -> bool {
        self.skip.is_some() || self.take.is_some()
    }
}

/// Where a query reads its rows from.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Source {
    /// An entity's table and its columns in declaration order.
    Table {
        name: &'static str,
        columns: &'static [&'static str],
        /// The table's position in a join, rendered as the alias `j0`, `j1` and so on.
        alias: Option<u8>,
    },
    /// An inner query, used when filtering, ordering or `distinct` follows `skip` or
    /// `take`, and for a joined query that is not a plain table.
    Subquery {
        query: Box<QueryModel>,
        /// The query's position in a join. `None` outside joins, where the translator
        /// names the subquery `t0`, `t1` and so on.
        alias: Option<u8>,
    },
    /// Two sources joined on a condition. `right` is always a table or a subquery.
    Join {
        kind: JoinKind,
        left: Box<Source>,
        right: Box<Source>,
        /// The `ON` condition, `None` for a cross join.
        on: Option<Node>,
    },
    /// Two queries combined by a set operator, read as a subquery.
    Compound {
        operator: SetOperator,
        left: Box<QueryModel>,
        right: Box<QueryModel>,
    },
}

/// The kind of a [`Source::Join`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    /// `INNER JOIN`, from `join`.
    Inner,
    /// `LEFT JOIN`, from `left_join`.
    Left,
    /// `RIGHT JOIN`, from `right_join`.
    Right,
    /// `CROSS JOIN`, from `select_many`.
    Cross,
}

/// The operator of a [`Source::Compound`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOperator {
    /// `UNION`, from `union`.
    Union,
    /// `UNION ALL`, from `concat`.
    UnionAll,
    /// `INTERSECT`, from `intersect`.
    Intersect,
    /// `EXCEPT`, from `except`.
    Except,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Ascending,
    Descending,
}

impl Direction {
    /// The opposite direction, used by `last` to read an ordering backwards.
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
    /// use linqrs::query::Direction;
    ///
    /// assert_eq!(Direction::Ascending.reversed(), Direction::Descending);
    /// ```
    pub fn reversed(self) -> Self {
        match self {
            Direction::Ascending => Direction::Descending,
            Direction::Descending => Direction::Ascending,
        }
    }
}

/// The statement a [`Translator`] is asked to produce.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Statement<'a> {
    /// The rows of the query.
    Select(&'a QueryModel),
    /// `SELECT COUNT(*)` over the query.
    Count(&'a QueryModel),
    /// `SELECT EXISTS (...)` over the query.
    Exists(&'a QueryModel),
    /// `SELECT NOT EXISTS (...)` over the query, from `all`.
    NotExists(&'a QueryModel),
    /// `SELECT expression` over the query's rows, where `expression` aggregates them, from
    /// `sum`, `min`, `max` and `average`.
    Aggregate { model: &'a QueryModel, expression: &'a Node },
    /// `SELECT value IN (...)` over the query's only column, from `contains`.
    Contains { model: &'a QueryModel, value: &'a Value },
}

/// Turns a query into a backend's form: SQL text with the built-in `sql` feature, or a
/// query builder of another library such as `sea_query::SelectStatement`.
pub trait Translator {
    /// What the translator produces, such as [`SqlQuery`](super::SqlQuery).
    type Output;

    /// Translates one statement.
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
    /// use linqrs::query::{Statement, Translator};
    ///
    /// struct Kind;
    ///
    /// impl Translator for Kind {
    ///     type Output = &'static str;
    ///
    ///     fn translate(&self, statement: Statement<'_>) -> &'static str {
    ///         match statement {
    ///             Statement::Select(_) => "rows",
    ///             Statement::Count(_) => "count",
    ///             _ => "other",
    ///         }
    ///     }
    /// }
    ///
    /// assert_eq!(User::query().translate(&Kind), "rows");
    /// assert_eq!(User::query().count().translate(&Kind), "count");
    /// ```
    fn translate(&self, statement: Statement<'_>) -> Self::Output;
}
