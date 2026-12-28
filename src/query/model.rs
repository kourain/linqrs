use super::filters::QueryFilters;
use super::joins::Relations;
use super::{Node, RawSql, Value};

/// The translator-independent form of a query: the intermediate representation that
/// [`Translator`]s turn into SQL or into another library's query builder.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QueryModel {
    pub source: Source,
    /// The `WHERE` condition. Repeated `where_` calls and the query filters of the table are already
    /// combined with `AND`.
    pub filter: Option<Node>,
    /// The `GROUP BY` keys, empty when the query is not grouped.
    pub group_by: Vec<Node>,
    /// The `HAVING` condition of a grouped query.
    pub having: Option<Node>,
    /// The selected expressions, or `None` for every column of the source. Empty in a
    /// [`Node::Exists`] that asks only for a row, which translators write as `SELECT 1`.
    pub projection: Option<Vec<Node>>,
    /// The number of tables that a `projection` of `None` is about, by their position in the join. The
    /// others are joined only for the expressions of the query, which use a navigation such as
    /// `p.blog.name`. `None` for every table.
    pub returned_tables: Option<u8>,
    pub ordering: Vec<(Node, Direction)>,
    pub distinct: bool,
    pub skip: Option<u64>,
    pub take: Option<u64>,
    /// Whether a context leaves the entities the query returns untracked, set by
    /// `as_no_tracking`. Translators ignore it.
    pub no_tracking: bool,
    /// The comments of the query, from `tag_with`.
    pub tags: Vec<String>,
    /// The parts of `filter` that `ignore_query_filters` tells apart.
    pub(crate) query_filters: QueryFilters,
    /// What relates to the entities in `source`, by the position of their table.
    pub(crate) relations: Vec<Relations>,
}

impl QueryModel {
    pub(crate) fn new(source: Source) -> Self {
        Self {
            source,
            filter: None,
            group_by: Vec::new(),
            having: None,
            projection: None,
            returned_tables: None,
            ordering: Vec::new(),
            distinct: false,
            skip: None,
            take: None,
            no_tracking: false,
            tags: Vec::new(),
            query_filters: QueryFilters::default(),
            relations: Vec::new(),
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

    /// Whether the query returns the rows of its source as they are.
    pub(crate) fn is_bare(&self) -> bool {
        let selects_all = match (&self.projection, &self.source) {
            (None, _) => true,
            (Some(nodes), Source::Sql { columns, named: false, .. }) => {
                nodes.len() == columns.len() && nodes.iter().zip(*columns).all(|(node, column)| matches!(node, Node::Column { name, .. } if name == column))
            }
            _ => false,
        };
        selects_all && self.filter.is_none() && self.group_by.is_empty() && self.ordering.is_empty() && !self.distinct && !self.is_paged()
    }

    /// The SQL written by hand that returns the rows of the query as it is, since nothing was added
    /// to it and its columns are read by their position.
    pub(crate) fn as_written(&self) -> Option<&RawSql> {
        match &self.source {
            Source::Sql { sql, named: false, .. } if self.is_bare() => Some(sql),
            _ => None,
        }
    }

    /// The query of one row that `aggregate` makes of the rows of this one: over its source and filter
    /// when it is plain, otherwise over the whole query as a subquery.
    pub(crate) fn aggregated(self, aggregate: Node) -> Self {
        let mut model = if self.is_plain() {
            self
        } else {
            let relations = self.relations.clone();
            let mut model = QueryModel::new(Source::Subquery {
                query: Box::new(self),
                alias: None,
            });
            model.relations = relations;
            model
        };
        model.ordering.clear();
        model.projection = Some(vec![aggregate]);
        model
    }

    /// Calls `visit` with every expression of the query, and of the queries that it reads from.
    pub(crate) fn expressions(&self, visit: &mut dyn FnMut(&Node)) {
        self.source.expressions(visit);
        let conditions = self.filter.iter().chain(&self.having);
        let values = self.group_by.iter().chain(self.projection.iter().flatten());
        for node in conditions.chain(values).chain(self.ordering.iter().map(|(key, _)| key)) {
            visit(node);
        }
    }

    /// Calls `change` with the expressions of the query, without the conditions of its joins and the
    /// queries that it reads from.
    pub(crate) fn expressions_beside_source_mut(&mut self, change: &mut dyn FnMut(&mut Node)) {
        let conditions = self.filter.iter_mut().chain(&mut self.having);
        let values = self.group_by.iter_mut().chain(self.projection.iter_mut().flatten());
        conditions.chain(values).chain(self.ordering.iter_mut().map(|(key, _)| key)).for_each(change);
    }

    /// Calls `change` with the expressions of the query, without those of the queries that it reads
    /// from.
    pub(crate) fn own_expressions_mut(&mut self, change: &mut dyn FnMut(&mut Node)) {
        self.source.conditions_mut(&mut |on, _| change(on));
        if let Source::Elements { list, .. } = &mut self.source {
            change(list);
        }
        self.expressions_beside_source_mut(change);
    }

    /// Calls `change` with this query and those that it reads from, which are in the same queries.
    pub(crate) fn each_mut(&mut self, change: &mut dyn FnMut(&mut QueryModel)) {
        change(self);
        self.source.queries_mut(&mut |query| query.each_mut(change));
    }

    /// The tables and subqueries whose columns a `projection` of `None` stands for.
    #[cfg(any(feature = "sql", feature = "sea-query"))]
    pub(crate) fn returned(&self) -> Vec<&Source> {
        fn collect<'s>(source: &'s Source, tables: &mut Vec<&'s Source>) {
            match source {
                Source::Join { left, right, .. } => {
                    collect(left, tables);
                    collect(right, tables);
                }
                table => tables.push(table),
            }
        }

        let mut tables = Vec::new();
        collect(&self.source, &mut tables);
        if let Some(count) = self.returned_tables {
            tables.retain(|table| table.position() < count);
        }
        tables
    }
}

#[cfg(feature = "sql")]
impl QueryModel {
    /// The comments of the query and of those in it, each once.
    pub(crate) fn all_tags(&self) -> Vec<&str> {
        fn of_source<'m>(source: &'m Source, tags: &mut Vec<&'m str>) {
            match source {
                Source::Table { .. } | Source::Sql { .. } => {}
                Source::Elements { list, .. } => of_node(list, tags),
                Source::Subquery { query, .. } => of_query(query, tags),
                Source::Join { left, right, on, .. } => {
                    of_source(left, tags);
                    of_source(right, tags);
                    on.iter().for_each(|on| of_node(on, tags));
                }
                Source::Compound { left, right, .. } => {
                    of_query(left, tags);
                    of_query(right, tags);
                }
            }
        }

        fn of_node<'m>(node: &'m Node, tags: &mut Vec<&'m str>) {
            if let Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } = node {
                of_query(query, tags);
            }
            node.children().into_iter().for_each(|child| of_node(child, tags));
        }

        fn of_query<'m>(query: &'m QueryModel, tags: &mut Vec<&'m str>) {
            of_source(&query.source, tags);
            tags.extend(query.tags.iter().map(String::as_str));
            let conditions = query.filter.iter().chain(&query.having);
            let values = query.group_by.iter().chain(query.projection.iter().flatten());
            conditions.chain(values).chain(query.ordering.iter().map(|(key, _)| key)).for_each(|node| of_node(node, tags));
        }

        let mut tags = Vec::new();
        of_query(self, &mut tags);
        let mut seen = std::collections::HashSet::new();
        tags.retain(|tag| seen.insert(*tag));
        tags
    }

    /// Whether the query, or one in it, reads the elements of a list in a document.
    pub(crate) fn has_elements(&self) -> bool {
        fn is_in(node: &Node) -> bool {
            let is_query = matches!(node, Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } if query.has_elements());
            is_query || node.children().into_iter().any(is_in)
        }

        let mut found = self.source.has_elements();
        self.expressions(&mut |node| found = found || is_in(node));
        found
    }

    /// Whether the query, or one in it, may read `table`: what SQL written by hand reads is not known.
    pub(crate) fn reads(&self, table: &str) -> bool {
        let mut reads = self.source.reads(table);
        self.expressions(&mut |node| reads |= node.reads(table));
        reads
    }
}

#[cfg(feature = "sql")]
impl Source {
    /// Whether some of the rows are the elements of a list in a document.
    fn has_elements(&self) -> bool {
        match self {
            Source::Elements { .. } => true,
            Source::Table { .. } | Source::Sql { .. } => false,
            Source::Subquery { query, .. } => query.source.has_elements(),
            Source::Join { left, right, .. } => left.has_elements() || right.has_elements(),
            Source::Compound { left, right, .. } => left.source.has_elements() || right.source.has_elements(),
        }
    }

    /// Whether the rows may come from `table`, without the subqueries in expressions.
    fn reads(&self, table: &str) -> bool {
        match self {
            Source::Table { name, .. } => name.eq_ignore_ascii_case(table),
            Source::Sql { .. } => true,
            Source::Elements { .. } => false,
            Source::Subquery { query, .. } => query.source.reads(table),
            Source::Join { left, right, .. } => left.reads(table) || right.reads(table),
            Source::Compound { left, right, .. } => left.source.reads(table) || right.source.reads(table),
        }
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
    /// Two sources joined on a condition. `right` is never a join or a compound.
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
    /// SQL written by hand, from `from_sql` and `sql_query`, read as a subquery.
    Sql {
        sql: RawSql,
        /// The names of its columns in the query.
        columns: &'static [&'static str],
        /// Whether the SQL returns its columns by these names, in any order. If not, it returns
        /// them in this order, and the translator gives them the names.
        named: bool,
        /// The position in a join. `None` outside joins, where the columns are not qualified,
        /// although the SQL may lack one of them: the translators of this crate qualify them.
        alias: Option<u8>,
    },
    /// The elements of a list in a JSON document of a query around this one, from `p.items.any()`. Each is a
    /// document in the column `value`.
    Elements {
        list: Box<Node>,
        /// The position in a join.
        alias: Option<u8>,
    },
}

impl Source {
    fn expressions(&self, visit: &mut dyn FnMut(&Node)) {
        match self {
            Source::Table { .. } | Source::Sql { .. } => {}
            Source::Elements { list, .. } => visit(list),
            Source::Subquery { query, .. } => query.expressions(visit),
            Source::Join { left, right, on, .. } => {
                left.expressions(visit);
                right.expressions(visit);
                on.iter().for_each(visit);
            }
            Source::Compound { left, right, .. } => {
                left.expressions(visit);
                right.expressions(visit);
            }
        }
    }

    /// The number of tables and subqueries that a join puts beside each other.
    pub(crate) fn tables(&self) -> usize {
        match self {
            Source::Join { left, right, .. } => left.tables() + right.tables(),
            _ => 1,
        }
    }

    /// The position of the table or subquery in a join.
    pub(crate) fn position(&self) -> u8 {
        match self {
            Source::Table { alias, .. } | Source::Subquery { alias, .. } | Source::Sql { alias, .. } | Source::Elements { alias, .. } => alias.unwrap_or(0),
            Source::Join { .. } | Source::Compound { .. } => 0,
        }
    }

    /// Calls `change` with the queries that this reads from, without those that they read from.
    pub(crate) fn queries_mut(&mut self, change: &mut dyn FnMut(&mut QueryModel)) {
        match self {
            Source::Table { .. } | Source::Sql { .. } | Source::Elements { .. } => {}
            Source::Subquery { query, .. } => change(query),
            Source::Join { left, right, .. } => {
                left.queries_mut(change);
                right.queries_mut(change);
            }
            Source::Compound { left, right, .. } => {
                change(left);
                change(right);
            }
        }
    }

    /// Calls `change` with the condition of each join and the position of the table that it joins.
    pub(crate) fn conditions_mut(&mut self, change: &mut dyn FnMut(&mut Node, u8)) {
        if let Source::Join { left, right, on, .. } = self {
            left.conditions_mut(change);
            if let Some(on) = on {
                change(on, right.position());
            }
        }
    }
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
