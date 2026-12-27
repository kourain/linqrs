//! Filters that a table gives to each of its queries, like the global query filters of Entity
//! Framework.

use std::sync::Arc;

use super::queryable::{and, join_operand};
use super::{Entity, Expr, Node, QueryModel, Queryable, Source, Unordered, semantics};

/// The query filters that a query applies. They are a part of its `WHERE` condition, so that nothing
/// that reads the model can miss them.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct QueryFilters {
    /// The name and the condition of each filter.
    named: Vec<(&'static str, Node)>,
    /// The other parts of the `WHERE` condition, which stay when the filters go.
    own: Vec<Node>,
}

/// The filters that a query leaves out.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Ignored {
    All,
    Named(Vec<String>),
}

impl Ignored {
    pub(crate) fn named<N: AsRef<str>>(names: impl IntoIterator<Item = N>) -> Self {
        Ignored::Named(names.into_iter().map(|name| name.as_ref().to_owned()).collect())
    }

    /// Whether the filter `name` is one of them.
    fn has(&self, name: &str) -> bool {
        match self {
            Ignored::All => true,
            Ignored::Named(names) => names.iter().any(|ignored| ignored == name),
        }
    }
}

/// The query filters of the tables of a context, which every table of it has: a query starts from one
/// of them, and its navigations read others.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContextFilters(Option<Arc<Vec<TableFilters>>>);

/// The query filters of one table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableFilters {
    table: &'static str,
    named: Vec<(&'static str, Node)>,
}

#[cfg(feature = "dbctx")]
impl ContextFilters {
    /// The filters of all `tables`. When a context has two tables of one entity, the rows of an
    /// include and of a navigation have the filters of both.
    ///
    /// # Panics
    ///
    /// Panics when a filter uses a navigation to a table whose own filter leads back to the first one:
    /// each would have the other in it, without end.
    pub fn of(tables: impl IntoIterator<Item = TableFilters>) -> Self {
        let mut filters: Vec<TableFilters> = Vec::new();
        for TableFilters { table, named } in tables.into_iter().filter(|table| !table.named.is_empty()) {
            match filters.iter_mut().find(|other| other.table == table) {
                Some(other) => named.into_iter().for_each(|(name, condition)| {
                    if other.named.iter().all(|(known, _)| *known != name) {
                        other.named.push((name, condition));
                    }
                }),
                None => filters.push(TableFilters { table, named }),
            }
        }
        for TableFilters { table, .. } in &filters {
            assert!(
                !leads_to(&filters, table, table, &mut Vec::new()),
                "the query filter of `{table}` leads back to `{table}` through navigations, so that a query would apply it without end: \
                 use a query of the other table in one of the filters, as in `self.blog.where_(|b| b.id == p.blog_id).any()`, which has only the filters declared before"
            );
        }
        ContextFilters((!filters.is_empty()).then(|| Arc::new(filters)))
    }

    /// Gives them to a table of the context.
    pub fn share<E, R, O, S>(&self, table: &mut Queryable<E, R, O, S>) {
        self.share_with(table.model_mut());
    }
}

/// Whether the navigations in the filters of the table `from` lead to `table`, or to one whose filters
/// do. `seen` has the tables that were looked at.
#[cfg(feature = "dbctx")]
fn leads_to(filters: &[TableFilters], from: &'static str, table: &str, seen: &mut Vec<&'static str>) -> bool {
    let conditions = filters.iter().filter(|filters| filters.table == from).flat_map(|filters| &filters.named);
    let next: Vec<&'static str> = conditions.flat_map(|(_, condition)| condition.filtered_tables()).collect();
    next.into_iter().any(|next| {
        next == table || (!seen.contains(&next) && {
            seen.push(next);
            leads_to(filters, next, table, seen)
        })
    })
}

#[cfg(feature = "dbctx")]
impl TableFilters {
    /// The filters that `table` has.
    pub fn of<E: Entity, R, O, S>(table: &Queryable<E, R, O, S>) -> Self {
        TableFilters {
            table: E::TABLE,
            named: table.model_ref().query_filters.named.clone(),
        }
    }
}

impl ContextFilters {
    /// Gives them to the query of a table of the context.
    pub(crate) fn share_with(&self, table: &mut QueryModel) {
        table.relations.iter_mut().for_each(|relations| relations.filters = self.clone());
    }

    pub(crate) fn ignore(&mut self, ignored: &Ignored) {
        let Some(tables) = &mut self.0 else {
            return;
        };
        let tables = Arc::make_mut(tables);
        for table in &mut *tables {
            table.named.retain(|(name, _)| !ignored.has(name));
            for (_, condition) in &mut table.named {
                condition.subqueries_mut(&mut |query| query.ignore_query_filters(ignored));
            }
        }
        tables.retain(|table| !table.named.is_empty());
        if tables.is_empty() {
            self.0 = None;
        }
    }
}

impl QueryModel {
    /// Gives the query of one table, which a navigation reads, the filters that its table has in the
    /// context.
    pub(crate) fn filter_as(&mut self, context: &ContextFilters) {
        match &mut self.source {
            Source::Table { name, .. } => {
                let tables = context.0.iter().flat_map(|tables| tables.iter());
                let Some(filters) = tables.into_iter().find(|filters| filters.table == *name) else {
                    return;
                };
                if self.query_filters.named.is_empty() {
                    self.query_filters.own = self.filter.take().into_iter().collect();
                }
                self.query_filters.named = filters.named.clone();
                self.combine_query_filters();
            }
            Source::Subquery { query, .. } => query.filter_as(context),
            _ => {}
        }
    }

    /// Adds `condition` to the `WHERE` condition.
    pub(crate) fn restrict(&mut self, condition: Node) {
        if !self.query_filters.named.is_empty() {
            self.query_filters.own.push(condition.clone());
        }
        self.filter = and(self.filter.take(), Some(condition));
    }

    /// Gives a table the filter `name`, in the place of the one it has by that name.
    fn set_query_filter(&mut self, name: &'static str, condition: Node) {
        let named = &mut self.query_filters.named;
        match named.iter_mut().find(|(other, _)| *other == name) {
            Some((_, other)) => *other = condition,
            None => named.push((name, condition)),
        }
        self.combine_query_filters();
    }

    /// Writes the `WHERE` condition again, after a change of the filters.
    fn combine_query_filters(&mut self) {
        let QueryFilters { named, own } = &self.query_filters;
        let conditions = named.iter().map(|(_, condition)| condition).chain(own);
        self.filter = conditions.cloned().map(Some).reduce(and).flatten();
    }

    /// Takes the `ignored` filters from every table of the query, also from those in its subqueries. What
    /// is left is the query as it would be if the tables did not have them.
    pub(crate) fn ignore_query_filters(&mut self, ignored: &Ignored) {
        let mut ignore = |node: &mut Node| node.subqueries_mut(&mut |query| query.ignore_query_filters(ignored));
        if self.query_filters.named.is_empty() {
            self.filter.iter_mut().for_each(&mut ignore);
        } else {
            let QueryFilters { named, own } = &mut self.query_filters;
            named.retain(|(name, _)| !ignored.has(name));
            named.iter_mut().map(|(_, condition)| condition).chain(own).for_each(&mut ignore);
            self.combine_query_filters();
            if self.query_filters.named.is_empty() {
                self.query_filters.own.clear();
            }
        }
        let values = self.group_by.iter_mut().chain(&mut self.having).chain(self.projection.iter_mut().flatten());
        values.chain(self.ordering.iter_mut().map(|(key, _)| key)).for_each(&mut ignore);
        self.source.ignore_query_filters(ignored);
        for relations in &mut self.relations {
            relations.filters.ignore(ignored);
            relations.origin.iter_mut().for_each(|origin| origin.ignored.push(ignored.clone()));
        }
    }

    /// Whether the query is a table with nothing but its query filters.
    pub(crate) fn is_table(&self) -> bool {
        let mut model = self.clone();
        model.ignore_query_filters(&Ignored::All);
        matches!(model.source, Source::Table { .. }) && model.is_bare()
    }
}

impl Source {
    fn ignore_query_filters(&mut self, ignored: &Ignored) {
        match self {
            Source::Table { .. } | Source::Sql { .. } | Source::Elements { .. } => {}
            Source::Subquery { query, alias } => {
                query.ignore_query_filters(ignored);
                if let Some(position) = *alias {
                    // Without its filters, the side of a join may be the table itself again.
                    *self = join_operand((**query).clone(), position);
                }
            }
            Source::Join { left, right, on, .. } => {
                left.ignore_query_filters(ignored);
                right.ignore_query_filters(ignored);
                if let Some(on) = on {
                    on.subqueries_mut(&mut |query| query.ignore_query_filters(ignored));
                }
            }
            Source::Compound { left, right, .. } => {
                left.ignore_query_filters(ignored);
                right.ignore_query_filters(ignored);
            }
        }
    }
}

impl<E: Entity, S> Queryable<E, E, Unordered, S> {
    /// Gives the table a filter that all its queries apply, like `HasQueryFilter` of Entity
    /// Framework: to show no rows that are marked as deleted, or only those of one tenant. A context
    /// declares its filters in `OnModelCreating`.
    ///
    /// Every query that starts from the table has the filter: those that count, find by key, join,
    /// include or combine rows, `from_sql`, `execute_update` and `execute_delete`. `reload`,
    /// `save_changes` and SQL that names the table itself do not. A query leaves the filters out with
    /// [`ignore_query_filters`](Queryable::ignore_query_filters).
    ///
    /// A table can have several filters. The `name` tells them apart: a second filter of the same
    /// name takes the place of the first. The values that the closure uses are those of now, so give
    /// the filter again when they change. To take one away, assign the table without it:
    /// `self.post = self.post.ignore_query_filters_named(["Tenant"])`.
    ///
    /// A filter reaches another table with a navigation, as in `|p| p.blog.is_some()`, or with a
    /// subquery, which has the filters of the other table that are declared before.
    ///
    /// The rows of an `include` and of a navigation have the filters that `on_model_creating` gave the
    /// tables of a context with `#[derive(DbContext)]`. One that a table gets elsewhere is only for
    /// queries that start from that table.
    ///
    /// # Panics
    ///
    /// Panics when it is called on a query, after an operator such as `where_` or `take`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Value};
    /// #[derive(Entity)]
    /// #[entity(table = "posts")]
    /// struct Post { id: i64, tenant_id: i64, is_deleted: bool }
    ///
    /// let tenant = 7;
    /// let mut posts = Post::query();
    /// query!(posts.has_query_filter("SoftDeletion", |p| !p.is_deleted).has_query_filter("Tenant", |p| p.tenant_id == tenant));
    ///
    /// let sql = query!(posts.where_(|p| p.id > 100).select(|p| p.id)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id" FROM "posts" WHERE NOT "is_deleted" AND "tenant_id" = $1 AND "id" > $2"#);
    /// assert_eq!(sql.params, [Value::Int(7), Value::Int(100)]);
    ///
    /// #[derive(Entity)]
    /// #[entity(table = "tags")]
    /// struct Tag { id: i64, post_id: i64 }
    ///
    /// let mut tags = Tag::query();
    /// query!(tags.has_query_filter("Post", |t| posts.where_(|p| p.id == t.post_id).any()));
    /// assert!(tags.to_sql(&Postgres).sql.ends_with(r#"AND "t0"."tenant_id" = $1 AND "t0"."id" = "tags"."post_id")"#));
    /// ```
    #[track_caller]
    pub fn has_query_filter<F>(&mut self, name: &'static str, predicate: F) -> &mut Self
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        let model = self.model_mut();
        assert!(model.is_table(), "`has_query_filter` is for a table: call it on the field of the context, not on a query that `where_`, `take` or another operator returned");
        let condition = semantics::condition(&model.source, predicate(&E::columns()).into_node());
        model.set_query_filter(name, condition);
        self
    }
}

impl<E, R, O, S: Clone> Queryable<E, R, O, S> {
    /// The same query without the query filters of its tables, like `IgnoreQueryFilters()`: see
    /// [`has_query_filter`](Queryable::has_query_filter).
    ///
    /// It is about every table that the query reads so far, on both sides of a join, in a union and in a
    /// subquery.
    /// A table that is joined later keeps its filters, so call it last, or on that table. What an
    /// `include` adds has none either, also when it comes later, as in Entity Framework.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres};
    /// #[derive(Entity)]
    /// #[entity(table = "posts")]
    /// struct Post { id: i64, is_deleted: bool }
    ///
    /// let mut posts = Post::query();
    /// query!(posts.has_query_filter("SoftDeletion", |p| !p.is_deleted));
    /// let all = query!(posts.where_(|p| p.id > 100)).ignore_query_filters();
    /// assert_eq!(all.to_sql(&Postgres).sql, r#"SELECT "id", "is_deleted" FROM "posts" WHERE "id" > $1"#);
    /// ```
    pub fn ignore_query_filters(&self) -> Self {
        self.without_filters(&Ignored::All)
    }

    /// The same query without the query filters of these names, like `IgnoreQueryFilters(["..."])` of
    /// Entity Framework 10. The other filters stay. A name that no filter has is not an error, as
    /// there. It is about the same tables as [`ignore_query_filters`](Self::ignore_query_filters).
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres};
    /// #[derive(Entity)]
    /// #[entity(table = "posts")]
    /// struct Post { id: i64, tenant_id: i64, is_deleted: bool }
    ///
    /// let mut posts = Post::query();
    /// query!(posts.has_query_filter("SoftDeletion", |p| !p.is_deleted).has_query_filter("Tenant", |p| p.tenant_id == 7));
    /// let with_deleted = query!(posts.ignore_query_filters_named(["SoftDeletion"]).select(|p| p.id));
    /// assert_eq!(with_deleted.to_sql(&Postgres).sql, r#"SELECT "id" FROM "posts" WHERE "tenant_id" = $1"#);
    /// ```
    pub fn ignore_query_filters_named<N: AsRef<str>>(&self, names: impl IntoIterator<Item = N>) -> Self {
        self.without_filters(&Ignored::named(names))
    }

    fn without_filters(&self, ignored: &Ignored) -> Self {
        let mut query = self.clone();
        query.model_mut().ignore_query_filters(ignored);
        query
    }
}
