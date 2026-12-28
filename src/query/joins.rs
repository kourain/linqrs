//! The tables that a query joins for its navigations. In a closure, `p.blog.name` is a column of the
//! related entity, found by the foreign key as in Entity Framework, and a navigation without `Option`
//! is joined by every query that returns its entity. Both stay as they are in the model of a query, and
//! become joins when it is translated, one for each path.

use std::borrow::Cow;

use super::expr::BinaryOp;
use super::filters::{ContextFilters, Ignored, QueryFilters};
use super::navigation::Link;
use super::queryable::{and, join_operand};
use super::required::Required;
use super::{Entity, JoinKind, Node, QueryModel, Source, Statement, StoreType, ValueKind};

/// Why a translator finds no [`Node::Related`].
#[cfg(any(feature = "sql", feature = "sea-query"))]
pub(crate) const UNJOINED: &str = "a statement has a joined table for each navigation";

/// A navigation to one entity, as a step of the path of a [`Node::Related`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hop {
    pub(crate) link: Link,
    /// The columns of the entity that has the navigation.
    entity: &'static [&'static str],
    table: &'static str,
    pub(crate) columns: &'static [&'static str],
    /// Whether there may be no related entity.
    pub(crate) is_optional: bool,
}

impl Hop {
    pub(crate) const fn new<E: Entity, T: Entity>(link: Link, is_optional: bool) -> Self {
        Hop {
            link,
            entity: E::COLUMNS,
            table: T::TABLE,
            columns: T::COLUMNS,
            is_optional,
        }
    }

    /// The columns of the entity that lead to the related one.
    pub(crate) fn foreign(&self) -> impl Iterator<Item = &'static str> {
        let entity = self.entity;
        self.link.entity.iter().map(move |&position| entity[position])
    }

    /// The columns of the related entity with the same values.
    fn related(&self) -> impl Iterator<Item = &'static str> {
        let columns = self.columns;
        self.link.related.iter().map(move |&position| columns[position])
    }

    /// The related entities, with the filters that their table has in the context.
    fn rows(&self, filters: &ContextFilters) -> QueryModel {
        let mut model = QueryModel::new(Source::Table {
            name: self.table,
            columns: self.columns,
            alias: None,
        });
        model.relations = vec![Relations::default()];
        model.filter_as(filters);
        filters.share_with(&mut model);
        model
    }
}

/// What a query needs to read the entities that relate to those of one of its tables.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Relations {
    /// The navigations without `Option`, when the query returns the entities.
    pub(crate) required: &'static [Required],
    /// The query filters of the context that the table is of.
    pub(crate) filters: ContextFilters,
    /// Where a query of the rows of a navigation, such as `b.posts`, has these filters from, until it is
    /// translated.
    pub(crate) origin: Option<Origin>,
}

/// The entity whose navigation a query in its closure reads.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Origin {
    /// How many queries are between this one and that of the entity.
    pub(crate) depth: usize,
    /// The position of its table.
    pub(crate) table: Option<u8>,
    /// The filters that this query leaves out.
    pub(crate) ignored: Vec<Ignored>,
}

impl Relations {
    /// Those of a table that is in no context.
    pub(crate) fn new(required: &'static [Required]) -> Self {
        Relations {
            required,
            ..Relations::default()
        }
    }
}

pub(crate) fn column(name: &'static str, table: Option<u8>) -> Node {
    Node::Column {
        table,
        name,
        kind: ValueKind::Plain,
        store: StoreType::Unknown,
        nullable: false,
    }
}

fn equal(left: Node, right: Node) -> Node {
    Node::Binary(BinaryOp::Eq, Box::new(left), Box::new(right))
}

/// What of an expression belongs to a query around it, for [`Node::navigations_mut`].
enum Navigated<'n> {
    /// A [`Node::Related`] of the query.
    Column(&'n mut Node),
    /// A query of the rows of one of its navigations.
    Rows(&'n mut QueryModel),
}

impl Node {
    /// Calls `change` with everything in this node that starts at an entity of the query that the node
    /// is `depth` subqueries inside of.
    fn navigations_mut(&mut self, depth: usize, change: &mut dyn FnMut(Navigated<'_>)) {
        match self {
            Node::Related { .. } if depth == 0 => return change(Navigated::Column(self)),
            Node::Outer(node) if depth > 0 => return node.navigations_mut(depth - 1, change),
            Node::Outer(_) => return,
            Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } => query.each_mut(&mut |query| {
                if query.relations.iter().any(|relations| relations.origin.as_ref().is_some_and(|origin| origin.depth == depth)) {
                    change(Navigated::Rows(query));
                }
                query.own_expressions_mut(&mut |node| node.navigations_mut(depth + 1, change));
            }),
            _ => {}
        }
        for child in self.children_mut() {
            child.navigations_mut(depth, change);
        }
    }

    /// Whether this is a [`Node::Related`] whose path starts from the table at `position` of a join.
    fn starts_at(&self, position: u8) -> bool {
        matches!(self, Node::Related { table, .. } if *table == Some(position))
    }

    /// The value of a [`Node::Related`] as a subquery, for an expression that no join can come before.
    fn into_subquery(self, filters: &ContextFilters) -> Node {
        let Node::Related { table, path, name, kind, store, nullable } = self else {
            return self;
        };
        let (hop, rest) = path.split_first().expect("a path has a step");
        let mut rows = hop.rows(filters);
        for (foreign, related) in hop.foreign().zip(hop.related()) {
            rows.restrict(equal(column(related, None), Node::Outer(Box::new(column(foreign, table)))));
        }
        rows.projection = Some(vec![match rest {
            [] => Node::Column { table: None, name, kind, store, nullable },
            _ => Node::Related {
                table: None,
                path: rest.to_vec(),
                name,
                kind,
                store,
                nullable,
            },
        }]);
        Node::Subquery(Box::new(rows))
    }

    /// The same expression with a subquery for each navigation, on a row of a table in the context of
    /// `filters`.
    #[cfg(feature = "sql")]
    pub(crate) fn with_subqueries(mut self, filters: &ContextFilters) -> Node {
        self.navigations_mut(0, &mut |found| match found {
            Navigated::Column(node) => take(node, |node| node.into_subquery(filters)),
            Navigated::Rows(rows) => rows.start_from(filters),
        });
        self.subqueries_mut(&mut QueryModel::join_related);
        self
    }

    /// The tables whose query filters apply to this condition on a table of a context, through its
    /// navigations.
    #[cfg(feature = "dbctx")]
    pub(crate) fn filtered_tables(&self) -> Vec<&'static str> {
        let mut tables = Vec::new();
        self.clone().navigations_mut(0, &mut |found| match found {
            Navigated::Column(Node::Related { path, .. }) => tables.extend(path.iter().map(|hop| hop.table)),
            Navigated::Column(_) => {}
            Navigated::Rows(rows) => {
                if let Source::Table { name, .. } = rows.source {
                    tables.push(name);
                }
                rows.own_expressions_mut(&mut |node| tables.extend(node.filtered_tables()));
            }
        });
        tables
    }
}

/// Replaces the node at `place` by what `change` makes of it.
fn take(place: &mut Node, change: impl FnOnce(Node) -> Node) {
    let node = std::mem::replace(place, Node::Value(super::Value::Null));
    *place = change(node);
}

impl QueryModel {
    /// The relations of the tables that the query reads, by their position, for one that reads its rows:
    /// only entities need others.
    pub(crate) fn relations_of_rows(&self) -> Vec<Relations> {
        let mut relations = self.relations.clone();
        if self.projection.is_some() {
            relations.iter_mut().for_each(|relations| relations.required = &[]);
        }
        relations
    }

    /// Whether anything in the query, or in one in it, uses a navigation.
    fn navigates(&self) -> bool {
        fn is_in(node: &Node) -> bool {
            let mut found = matches!(node, Node::Related { .. });
            if let Node::Subquery(query) | Node::Exists { query, .. } | Node::InQuery { query, .. } = node {
                found |= query.navigates();
            }
            found || node.children().into_iter().any(is_in)
        }

        let mut found = self.relations.iter().any(|relations| relations.origin.is_some());
        self.expressions(&mut |node| found |= is_in(node));
        found
    }

    /// Gives a query of the rows of a navigation the filters of the context that its entity is of.
    fn start_from(&mut self, filters: &ContextFilters) {
        for relations in &mut self.relations {
            if let Some(origin) = relations.origin.take() {
                relations.filters = filters.clone();
                origin.ignored.iter().for_each(|ignored| relations.filters.ignore(ignored));
            }
        }
        if let (Source::Table { .. }, [relations]) = (&self.source, self.relations.as_slice()) {
            let filters = relations.filters.clone();
            self.filter_as(&filters);
        }
    }

    /// The query with a join for each navigation that its expressions use.
    pub(crate) fn with_joins(&self) -> Cow<'_, QueryModel> {
        self.joined(false)
    }

    /// The query with a join also for each navigation without `Option` of the entities that it returns.
    /// Its rows have the columns of the related entity after those of the entity that requires it.
    pub(crate) fn with_required(&self) -> Cow<'_, QueryModel> {
        self.joined(true)
    }

    fn join_related(&mut self) {
        if let Cow::Owned(joined) = self.with_joins() {
            *self = joined;
        }
    }

    fn joined(&self, returns_entities: bool) -> Cow<'_, QueryModel> {
        let requires = returns_entities && self.projection.is_none() && self.relations.iter().any(|relations| !relations.required.is_empty());
        let navigates = self.navigates();
        if !requires && !navigates {
            return Cow::Borrowed(self);
        }
        let mut model = self.clone();
        let mut joins = Joins::new(self);
        if requires {
            joins.require();
        }
        let returned = joins.next;
        if navigates {
            joins.resolve(&mut model);
        }
        if joins.next > returned {
            model.returned_tables = Some(returned);
        }
        if joins.tables.iter().any(|related| !related.is_empty()) {
            let source = std::mem::replace(&mut model.source, Source::Table { name: "", columns: &[], alias: None });
            let source = if matches!(source, Source::Join { .. }) {
                source
            } else {
                join_operand(QueryModel::new(source), 0)
            };
            model.source = joins.attach(source);
        }
        Cow::Owned(model)
    }
}

/// A table joined for a navigation, with those of the navigations that go on from there.
struct Joined {
    hop: Hop,
    position: u8,
    related: Vec<Joined>,
}

struct Joins {
    /// The position of the next table.
    next: u8,
    /// Those of the tables that the query has already, by their position.
    relations: Vec<Relations>,
    /// What to join to each of them.
    tables: Vec<Vec<Joined>>,
}

impl Joins {
    fn new(model: &QueryModel) -> Self {
        let tables = model.source.tables();
        let mut relations = model.relations.clone();
        relations.resize(tables, Relations::default());
        Joins {
            next: tables as u8,
            relations,
            tables: std::iter::repeat_with(Vec::new).take(tables).collect(),
        }
    }

    fn new_position(next: &mut u8) -> u8 {
        let position = *next;
        *next = next.checked_add(1).expect("a query joins at most 255 tables");
        position
    }

    /// Joins the rows that the entities of the query require.
    fn require(&mut self) {
        fn all(required: &'static [Required], next: &mut u8) -> Vec<Joined> {
            let join = |navigation: &Required| Joined {
                hop: navigation.hop,
                position: Joins::new_position(next),
                related: all(navigation.required, next),
            };
            required.iter().map(join).collect()
        }

        for (table, relations) in self.tables.iter_mut().zip(&self.relations) {
            *table = all(relations.required, &mut self.next);
        }
    }

    /// Replaces the navigations in the expressions of `model` and of the queries in it.
    fn resolve(&mut self, model: &mut QueryModel) {
        model.source.queries_mut(&mut QueryModel::join_related);
        model.source.conditions_mut(&mut |on, right| {
            on.navigations_mut(0, &mut |found| match found {
                // The joins of the right table come after its own, and so after this condition.
                Navigated::Column(node) if node.starts_at(right) => {
                    let filters = self.filters(Some(right)).clone();
                    take(node, |node| node.into_subquery(&filters));
                }
                found => self.replace(found),
            });
        });
        model.expressions_beside_source_mut(&mut |node| node.navigations_mut(0, &mut |found| self.replace(found)));
        // The parts of the condition are for a query that is still to be changed.
        model.query_filters = QueryFilters::default();
        model.own_expressions_mut(&mut |node| node.subqueries_mut(&mut QueryModel::join_related));
    }

    fn filters(&self, table: Option<u8>) -> &ContextFilters {
        &self.relations[usize::from(table.unwrap_or(0))].filters
    }

    fn replace(&mut self, found: Navigated<'_>) {
        match found {
            Navigated::Column(node) => {
                if let Node::Related { table, path, name, kind, store, nullable } = node {
                    *node = Node::Column {
                        table: Some(self.position(*table, path)),
                        name,
                        kind: *kind,
                        store: *store,
                        nullable: *nullable || path.iter().any(|hop| hop.is_optional),
                    };
                }
            }
            Navigated::Rows(rows) => {
                let table = rows.relations.iter().find_map(|relations| relations.origin.as_ref()).and_then(|origin| origin.table);
                rows.start_from(self.filters(table));
            }
        }
    }

    /// The position of the table at the end of `path`, which starts at the one at position `table`.
    /// Every path has its tables once.
    fn position(&mut self, table: Option<u8>, path: &[Hop]) -> u8 {
        let mut related = &mut self.tables[usize::from(table.unwrap_or(0))];
        let mut position = 0;
        for hop in path {
            let index = related.iter().position(|joined| joined.hop == *hop).unwrap_or_else(|| {
                related.push(Joined {
                    hop: *hop,
                    position: Joins::new_position(&mut self.next),
                    related: Vec::new(),
                });
                related.len() - 1
            });
            position = related[index].position;
            related = &mut related[index].related;
        }
        position
    }

    /// Puts the tables that relate to each one in `source` right after that one.
    fn attach(&mut self, source: Source) -> Source {
        // An outer join has rows without the entity, which stay.
        let (source, position, kind) = match source {
            Source::Join { kind, left, right, on } => {
                let (left, position) = (Box::new(self.attach(*left)), right.position());
                (Source::Join { kind, left, right, on }, position, if kind == JoinKind::Left { JoinKind::Left } else { JoinKind::Inner })
            }
            table => {
                let position = table.position();
                (table, position, JoinKind::Inner)
            }
        };
        let related = std::mem::take(&mut self.tables[usize::from(position)]);
        join(source, position, related, self.filters(Some(position)), kind)
    }
}

/// Joins the tables that relate to the one at `position`.
fn join(source: Source, position: u8, related: Vec<Joined>, filters: &ContextFilters, kind: JoinKind) -> Source {
    related.into_iter().fold(source, |source, joined| {
        let kind = if joined.hop.is_optional { JoinKind::Left } else { kind };
        let mut rows = joined.hop.rows(filters);
        rows.join_related();
        let keys = joined.hop.foreign().zip(joined.hop.related());
        let keys = keys.map(|(foreign, key)| equal(column(foreign, Some(position)), column(key, Some(joined.position))));
        let source = Source::Join {
            kind,
            left: Box::new(source),
            right: Box::new(join_operand(rows, joined.position)),
            on: keys.map(Some).reduce(and).flatten(),
        };
        join(source, joined.position, joined.related, filters, kind)
    })
}


impl Statement<'_> {
    /// The query that the statement is about.
    #[cfg(feature = "sql")]
    pub(crate) fn model(&self) -> &QueryModel {
        match self {
            Statement::Select(model) | Statement::Count(model) | Statement::Exists(model) | Statement::NotExists(model) => model,
            Statement::Contains { model, .. } | Statement::Aggregate { model, .. } => model,
        }
    }

    /// Calls `translate` with the statement whose navigations are joins.
    pub(crate) fn joined<R>(self, translate: impl FnOnce(Statement<'_>) -> R) -> R {
        match self {
            Statement::Select(model) => translate(Statement::Select(&model.with_joins())),
            Statement::Count(model) => translate(Statement::Count(&model.with_joins())),
            Statement::Exists(model) => translate(Statement::Exists(&model.with_joins())),
            Statement::NotExists(model) => translate(Statement::NotExists(&model.with_joins())),
            Statement::Contains { model, value } => translate(Statement::Contains { model: &model.with_joins(), value }),
            Statement::Aggregate { model, expression } => match model.clone().aggregated(expression.clone()).with_joins() {
                Cow::Owned(model) => translate(Statement::Select(&model)),
                // The aggregate alone needs no join.
                Cow::Borrowed(_) => translate(Statement::Aggregate { model, expression }),
            },
        }
    }
}
