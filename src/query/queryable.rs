use std::fmt;
use std::marker::PhantomData;

use super::expr::{BinaryOp, Node};
#[cfg(feature = "sql")]
use super::{Dialect, SqlQuery};
use super::{Direction, Entity, Expr, Projection, QueryModel, Source, Statement, Translator};

type Marker<E, R, O> = PhantomData<fn() -> (E, R, O)>;

/// Marks a [`Queryable`] that `then_by` can extend, like `IOrderedQueryable` in .NET.
pub struct Ordered;

/// Marks a [`Queryable`] that has no ordering to extend.
pub struct Unordered;

/// A query over the table of entity `E` that returns rows of type `R`, like `IQueryable<R>`.
///
/// Query closures receive `E::Columns` and must be translated by the [`query!`](macro@crate::query)
/// or [`expr!`](macro@crate::expr) macro, which turns their body into an expression tree:
///
/// ```ignore
/// let adults = query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name));
/// ```
pub struct Queryable<E, R = E, O = Unordered> {
    state: QueryModel,
    _marker: Marker<E, R, O>,
}

impl<E: Entity> Queryable<E> {
    pub fn new() -> Self {
        Self::from_state(QueryModel::new(Source::Table { name: E::TABLE, columns: E::COLUMNS }))
    }
}

impl<E: Entity> Default for Queryable<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E, R, O> Queryable<E, R, O> {
    fn from_state(state: QueryModel) -> Self {
        Self { state, _marker: PhantomData }
    }
}

impl<E, R, O> Clone for Queryable<E, R, O> {
    fn clone(&self) -> Self {
        Self::from_state(self.state.clone())
    }
}

impl<E, R, O> fmt::Debug for Queryable<E, R, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queryable").field("state", &self.state).finish()
    }
}

impl<E: Entity, R, O> Queryable<E, R, O> {
    fn retype<R2, O2>(self) -> Queryable<E, R2, O2> {
        Queryable::from_state(self.state)
    }

    fn nested_if(self, nest: bool) -> QueryModel {
        if nest { QueryModel::new(Source::Subquery(Box::new(self.state))) } else { self.state }
    }

    fn is_paged(&self) -> bool {
        self.state.skip.is_some() || self.state.take.is_some()
    }

    /// Keeps the rows that satisfy `predicate`. Repeated calls are combined with `AND`.
    pub fn where_<F>(self, predicate: F) -> Queryable<E, R>
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        let condition = predicate(&E::columns()).into_node();
        let nest = self.is_paged();
        let mut state = self.nested_if(nest);
        state.filter = Some(match state.filter.take() {
            Some(existing) => Node::Binary(BinaryOp::And, Box::new(existing), Box::new(condition)),
            None => condition,
        });
        Queryable::from_state(state)
    }

    /// Returns `selector`'s columns or expressions instead of the whole entity.
    pub fn select<P, F>(self, selector: F) -> Queryable<E, P::Output>
    where
        P: Projection,
        F: FnOnce(&E::Columns) -> P,
    {
        let projection = selector(&E::columns()).into_nodes();
        let nest = self.state.distinct;
        let mut state = self.nested_if(nest);
        state.projection = Some(projection);
        Queryable::from_state(state)
    }

    /// Sorts the rows by `key_selector`, ascending, replacing any earlier ordering.
    pub fn order_by<K, F>(self, key_selector: F) -> Queryable<E, R, Ordered>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.ordered(key_selector(&E::columns()).into_node(), Direction::Ascending)
    }

    /// Sorts the rows by `key_selector`, descending, replacing any earlier ordering.
    pub fn order_by_descending<K, F>(self, key_selector: F) -> Queryable<E, R, Ordered>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.ordered(key_selector(&E::columns()).into_node(), Direction::Descending)
    }

    fn ordered(self, key: Node, direction: Direction) -> Queryable<E, R, Ordered> {
        let nest = self.is_paged();
        let mut state = self.nested_if(nest);
        state.ordering = vec![(key, direction)];
        Queryable::from_state(state)
    }

    /// Removes duplicate rows.
    pub fn distinct(self) -> Queryable<E, R> {
        let nest = self.is_paged();
        let mut state = self.nested_if(nest);
        state.distinct = true;
        Queryable::from_state(state)
    }

    /// Skips the first `count` rows.
    pub fn skip(mut self, count: u64) -> Queryable<E, R> {
        self.state.skip = Some(self.state.skip.unwrap_or(0).saturating_add(count));
        self.state.take = self.state.take.map(|take| take.saturating_sub(count));
        self.retype()
    }

    /// Returns at most `count` rows.
    pub fn take(mut self, count: u64) -> Queryable<E, R> {
        self.state.take = Some(self.state.take.map_or(count, |take| take.min(count)));
        self.retype()
    }

    /// Counts the rows instead of returning them.
    pub fn count(self) -> Scalar<usize> {
        Scalar::new(self.state, ScalarKind::Count)
    }

    /// Checks whether any row exists instead of returning them.
    pub fn any(self) -> Scalar<bool> {
        Scalar::new(self.state, ScalarKind::Exists)
    }

    /// The translator-independent form of the query.
    pub fn model(&self) -> &QueryModel {
        &self.state
    }

    /// Translates the query with `translator`, such as a SQL dialect or `SeaQuery`.
    pub fn translate<T: Translator + ?Sized>(&self, translator: &T) -> T::Output {
        translator.translate(Statement::Select(&self.state))
    }

    /// Renders the query as SQL for `dialect` with the built-in translator.
    #[cfg(feature = "sql")]
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.translate(dialect)
    }
}

impl<E: Entity, R> Queryable<E, R, Ordered> {
    /// Sorts rows with equal keys by `key_selector`, ascending.
    pub fn then_by<K, F>(mut self, key_selector: F) -> Self
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.state.ordering.push((key_selector(&E::columns()).into_node(), Direction::Ascending));
        self
    }

    /// Sorts rows with equal keys by `key_selector`, descending.
    pub fn then_by_descending<K, F>(mut self, key_selector: F) -> Self
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.state.ordering.push((key_selector(&E::columns()).into_node(), Direction::Descending));
        self
    }
}

#[derive(Clone, Copy)]
enum ScalarKind {
    Count,
    Exists,
}

/// A query that returns one value of type `T`, such as a count.
pub struct Scalar<T> {
    state: QueryModel,
    kind: ScalarKind,
    _type: PhantomData<fn() -> T>,
}

impl<T> Scalar<T> {
    fn new(state: QueryModel, kind: ScalarKind) -> Self {
        Self { state, kind, _type: PhantomData }
    }

    /// The translator-independent form of the underlying query.
    pub fn model(&self) -> &QueryModel {
        &self.state
    }

    /// Translates the query with `translator`, such as a SQL dialect or `SeaQuery`.
    pub fn translate<U: Translator + ?Sized>(&self, translator: &U) -> U::Output {
        translator.translate(match self.kind {
            ScalarKind::Count => Statement::Count(&self.state),
            ScalarKind::Exists => Statement::Exists(&self.state),
        })
    }

    /// Renders the query as SQL for `dialect` with the built-in translator.
    #[cfg(feature = "sql")]
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.translate(dialect)
    }
}
