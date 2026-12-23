//! The navigations without `Option`, such as `blog: Blog`: every query that returns the entity joins
//! their rows, like a navigation with `AutoInclude()` in Entity Framework.

use std::borrow::Cow;

use super::entity::EntityValues;
use super::expr::BinaryOp;
use super::filters::ContextFilters;
use super::navigation::Link;
use super::queryable::{and, join_operand};
use super::{JoinKind, Node, QueryModel, Source, Value, ValueKind};

/// A navigation without `Option`, for [`Entity::REQUIRED`](super::Entity::REQUIRED).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Required {
    pub(crate) link: Link,
    /// The columns of the entity that has the navigation.
    entity: &'static [&'static str],
    table: &'static str,
    columns: &'static [&'static str],
    /// The navigations without `Option` of the related entity.
    required: &'static [Required],
}

impl Required {
    /// The navigation to `T` in `E`, by the foreign key with `field`.
    pub const fn new<E: EntityValues, T: EntityValues>(field: Option<&str>) -> Self {
        Required {
            link: Link::to_required::<E, T>(field),
            entity: E::COLUMNS,
            table: T::TABLE,
            columns: T::COLUMNS,
            required: T::REQUIRED,
        }
    }

    /// How many columns its rows add to those of the entity.
    fn width(&self) -> usize {
        self.columns.len() + self.required.iter().map(Required::width).sum::<usize>()
    }
}

/// What a query needs to read the entities that relate to those of one of its tables.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Relations {
    /// The navigations without `Option`.
    pub(crate) required: &'static [Required],
    /// The query filters of the context that the table is of.
    pub(crate) filters: ContextFilters,
}

impl Relations {
    /// Those of a table that is in no context.
    pub(crate) fn new(required: &'static [Required]) -> Self {
        Relations {
            required,
            filters: ContextFilters::default(),
        }
    }
}

/// Where the columns of the navigation at `index` of `required` begin in a row, which has the `own`
/// columns of the entity first.
pub(crate) fn offset(own: usize, required: &[Required], index: usize) -> usize {
    own + required[..index].iter().map(Required::width).sum::<usize>()
}

/// Whether `row`, of an outer join, has no entity with `own` columns, or not every row that the entity
/// requires.
pub(crate) fn is_missing(row: &[Value], own: usize, required: &[Required]) -> bool {
    let is_null = |columns: &[Value]| columns.iter().all(|value| *value == Value::Null);
    row.get(..own).is_some_and(is_null)
        || (0..required.len()).any(|index| {
            let row = row.get(offset(own, required, index)..).unwrap_or_default();
            is_missing(row, required[index].columns.len(), required[index].required)
        })
}

fn column(name: &'static str, table: Option<u8>) -> Node {
    Node::Column {
        table,
        name,
        kind: ValueKind::Plain,
        nullable: false,
    }
}

/// The columns that a query of one table returns after [`QueryModel::with_required`]: the `own` ones
/// of the entity and those of the rows it requires, in the order in which they are joined.
#[cfg(feature = "sql")]
pub(crate) fn columns_of(own: &'static [&'static str], required: &'static [Required]) -> Vec<Node> {
    fn collect(required: &'static [Required], tables: &mut Vec<&'static [&'static str]>) {
        for navigation in required {
            tables.push(navigation.columns);
            collect(navigation.required, tables);
        }
    }

    let mut tables = vec![own];
    collect(required, &mut tables);
    let is_alone = tables.len() == 1;
    let positions = (0u8..).map(|position| (!is_alone).then_some(position));
    tables.iter().zip(positions).flat_map(|(columns, table)| columns.iter().map(move |name| column(name, table))).collect()
}

impl QueryModel {
    /// The relations of the entities that the query returns, by the position of their table: none when
    /// it returns something else.
    pub(crate) fn relations_of_rows(&self) -> Vec<Relations> {
        if self.projection.is_some() { Vec::new() } else { self.relations.clone() }
    }

    /// The query with a join for each navigation without `Option` of the entities that it returns.
    /// Its rows have the columns of the related entity after those of the entity that requires it.
    pub(crate) fn with_required(&self) -> Cow<'_, QueryModel> {
        if self.projection.is_some() || self.relations.iter().all(|relations| relations.required.is_empty()) {
            return Cow::Borrowed(self);
        }
        let mut model = self.clone();
        let source = std::mem::replace(&mut model.source, Source::Table { name: "", columns: &[], alias: None });
        let mut joins = Joins {
            next: self.relations.len() as u8,
            relations: &self.relations,
        };
        let source = if matches!(source, Source::Join { .. }) {
            source
        } else {
            join_operand(QueryModel::new(source), 0)
        };
        model.source = joins.attach(source);
        Cow::Owned(model)
    }
}

struct Joins<'m> {
    /// The position of the next table.
    next: u8,
    /// Those of the tables that the query has already, by their position.
    relations: &'m [Relations],
}

impl Joins<'_> {
    /// Puts the rows that the entities of each table in `source` require right after that table.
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
        match self.relations.get(usize::from(position)) {
            Some(relations) => self.join(source, position, relations.required, &relations.filters, kind),
            None => source,
        }
    }

    /// Joins the rows that the entity at `position` requires.
    fn join(&mut self, source: Source, position: u8, required: &'static [Required], filters: &ContextFilters, kind: JoinKind) -> Source {
        required.iter().fold(source, |source, navigation| {
            let related = self.next;
            self.next = self.next.checked_add(1).expect("a query joins at most 255 tables");
            let mut table = QueryModel::new(Source::Table {
                name: navigation.table,
                columns: navigation.columns,
                alias: None,
            });
            table.filter_as(filters);
            let keys = navigation.link.entity.iter().zip(navigation.link.related).map(|(&foreign, &key)| {
                let foreign = column(navigation.entity[foreign], Some(position));
                Node::Binary(BinaryOp::Eq, Box::new(foreign), Box::new(column(navigation.columns[key], Some(related))))
            });
            let joined = Source::Join {
                kind,
                left: Box::new(source),
                right: Box::new(join_operand(table, related)),
                on: keys.map(Some).reduce(and).flatten(),
            };
            self.join(joined, related, navigation.required, filters, kind)
        })
    }
}

impl Source {
    /// The position of the table or subquery in a join.
    fn position(&self) -> u8 {
        match self {
            Source::Table { alias, .. } | Source::Subquery { alias, .. } | Source::Sql { alias, .. } => alias.unwrap_or(0),
            Source::Join { .. } | Source::Compound { .. } => 0,
        }
    }
}
