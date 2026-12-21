use super::Node;

/// The translator-independent form of a query: the intermediate representation that
/// [`Translator`]s turn into SQL or into another library's query builder.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QueryModel {
    pub source: Source,
    /// The `WHERE` condition. Repeated `where_` calls are already combined with `AND`.
    pub filter: Option<Node>,
    /// The selected expressions, or `None` for every column of the source.
    pub projection: Option<Vec<Node>>,
    pub ordering: Vec<(Node, Direction)>,
    pub distinct: bool,
    pub skip: Option<u64>,
    pub take: Option<u64>,
}

impl QueryModel {
    pub(crate) fn new(source: Source) -> Self {
        Self {
            source,
            filter: None,
            projection: None,
            ordering: Vec::new(),
            distinct: false,
            skip: None,
            take: None,
        }
    }

    /// Whether the model reads a table directly, without `DISTINCT`, paging or a subquery,
    /// so that a count can skip the subquery.
    pub fn is_plain(&self) -> bool {
        matches!(self.source, Source::Table { .. }) && !self.distinct && self.skip.is_none() && self.take.is_none()
    }
}

/// Where a query reads its rows from.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Source {
    /// An entity's table and its columns in declaration order.
    Table { name: &'static str, columns: &'static [&'static str] },
    /// An inner query, used when filtering, ordering or `distinct` follows `skip` or `take`.
    Subquery(Box<QueryModel>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Ascending,
    Descending,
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
}

/// Turns a query into a backend's form: SQL text with the built-in `sql` feature, or a
/// query builder of another library such as `sea_query::SelectStatement`.
pub trait Translator {
    type Output;

    fn translate(&self, statement: Statement<'_>) -> Self::Output;
}
