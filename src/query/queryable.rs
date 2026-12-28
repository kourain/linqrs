use std::fmt;
use std::marker::PhantomData;

use super::expr::{AggregateFunction, BinaryOp, Function, Node};
#[cfg(feature = "sql")]
use super::{Dialect, FromRow, QueryError, RowReader, SqlQuery};
use super::entity::assert_key;
use super::joins::Relations;
use super::{
    Direction, Entity, EntityValues, Expr, GroupedQueryable, JoinKind, KeyValue, Projection, QueryModel, QuerySource, SetOperator, Source, SqlValue,
    Statement, Translator, Value, semantics,
};

type Marker<E, R, O> = PhantomData<fn() -> (E, R, O)>;

const JOINED: &str = "a joined query cannot be wrapped in a subquery: call where_, order_by, distinct, select, group_by and aggregates before skip, take or a group's select";

/// Marks a [`Queryable`] that `then_by` can extend, like `IOrderedQueryable` in .NET.
pub struct Ordered;

/// Marks a [`Queryable`] that has no ordering to extend.
pub struct Unordered;

/// A query that reads `E` and returns rows of type `R`, like `IQueryable<R>`. `E` is an
/// entity, or a tuple of entities after a join.
///
/// Query closures receive `E`'s column handles and must be translated by the
/// [`query!`](macro@crate::query) or [`expr!`](macro@crate::expr) macro, which turns their
/// body into an expression tree:
///
/// ```ignore
/// let adults = query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name));
/// ```
///
/// A query only builds a statement: render it with [`to_sql`](Self::to_sql) or
/// [`translate`](Self::translate) and run it with a database library of your choice, or run it
/// with `to_list_on` and the `db-sqlite` or `db-sqlite-async` feature.
///
/// `S` is the query's source, like the provider of an `IQueryable`: `()` for a query that is
/// not bound to a database, or a connection or pool with the `dbctx` feature, which runs the
/// query with `to_list()` or `first_async()`. Operators take `&self` and return a new query,
/// like LINQ operators, so a query kept in a field can be queried many times.
pub struct Queryable<E, R = E, O = Unordered, S = ()> {
    state: QueryModel,
    source: S,
    _marker: Marker<E, R, O>,
}

impl<E: Entity> Queryable<E> {
    /// Starts a query over the table of `E`, the same as `E::query()`.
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
    /// let sql = Queryable::<User>::new().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users""#);
    /// ```
    pub fn new() -> Self {
        Self::from_parts(table::<E>(), ())
    }
}

impl<E: Entity> Default for Queryable<E> {
    fn default() -> Self {
        Self::new()
    }
}

fn table<E: Entity>() -> QueryModel {
    let mut model = QueryModel::new(Source::Table {
        name: E::TABLE,
        columns: E::COLUMNS,
        alias: None,
    });
    model.relations = vec![Relations::new(E::REQUIRED)];
    model
}

#[cfg(feature = "dbctx")]
impl<E: Entity, S: super::DataSource> Queryable<E, E, Unordered, S> {
    /// Starts a query over the table of `E` that runs on `source`, like a `DbSet<E>` of a
    /// `DbContext`. [`Table`](super::Table) names its type.
    ///
    /// ```ignore
    /// struct AppDb {
    ///     user: Table<User, SqlitePool>,
    /// }
    ///
    /// let db = AppDb { user: Table::from_source(pool) };
    /// let user = query!(db.user.where_(|m| m.id == 1)).first_async().await?;
    /// ```
    pub fn from_source(source: S) -> Self {
        Self::from_parts(table::<E>(), source)
    }
}

impl<E, R, O, S> Queryable<E, R, O, S> {
    pub(crate) fn from_parts(state: QueryModel, source: S) -> Self {
        Self {
            state,
            source,
            _marker: PhantomData,
        }
    }

    /// The source the query runs on: `()` for a query that is not bound to a database.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// assert_eq!(User::query().source(), &());
    /// ```
    pub fn source(&self) -> &S {
        &self.source
    }

    /// The same query on another source, such as `User::query().with_source(&connection)`.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// let bound = User::query().with_source("any source");
    /// assert_eq!(bound.source(), &"any source");
    /// ```
    pub fn with_source<S2>(&self, source: S2) -> Queryable<E, R, O, S2> {
        Queryable::from_parts(self.state.clone(), source)
    }

    /// The same query, with a context leaving the entities it returns untracked, like
    /// `AsNoTracking()`: `update` then writes every column, and the concurrency tokens it checks
    /// are those the entity has. Use it for entities that are only read. On one side of a join,
    /// a union or an include, it holds for the whole query.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// assert!(User::query().as_no_tracking().model().no_tracking);
    /// assert!(!User::query().model().no_tracking);
    /// ```
    pub fn as_no_tracking(&self) -> Self
    where
        S: Clone,
    {
        let mut state = self.state.clone();
        state.no_tracking = true;
        Queryable::from_parts(state, self.source.clone())
    }

    /// Puts `tag` as a comment before the SQL of the query, like `TagWith`, so that a log or the database shows from
    /// where a statement comes. A text of several lines becomes as many comments, and nothing in it is SQL. The tags of a
    /// subquery and of both sides of a join or a union stand there too, and the queries of an include have those of the
    /// entities. `execute_update` and `execute_delete` keep them.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// let sql = query!(User::query().tag_with("Adults of the report").where_(|u| u.age > 17).select(|u| u.id)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, "-- Adults of the report\n\nSELECT \"id\" FROM \"users\" WHERE \"age\" > $1");
    /// ```
    pub fn tag_with(&self, tag: impl Into<String>) -> Self
    where
        S: Clone,
    {
        let mut state = self.state.clone();
        state.tags.push(tag.into());
        Queryable::from_parts(state, self.source.clone())
    }

    /// Puts the file and line of the call as a comment before the SQL of the query, like `TagWithCallSite`.
    ///
    /// ```ignore
    /// let users = db.user.tag_with_call_site().to_list()?;      // -- File: src/users.rs:42
    /// ```
    #[track_caller]
    pub fn tag_with_call_site(&self) -> Self
    where
        S: Clone,
    {
        let place = std::panic::Location::caller();
        self.tag_with(format!("File: {}:{}", place.file(), place.line()))
    }

    /// The query with a new state, on the same source.
    fn with_state<R2, O2>(&self, state: QueryModel) -> Queryable<E, R2, O2, S>
    where
        S: Clone,
    {
        Queryable::from_parts(state, self.source.clone())
    }

    pub(crate) fn model_mut(&mut self) -> &mut QueryModel {
        &mut self.state
    }

    /// The model, also of a query whose `E` is no source of rows for the compiler.
    pub(crate) fn model_ref(&self) -> &QueryModel {
        &self.state
    }

    fn retype<R2, O2>(self) -> Queryable<E, R2, O2, S> {
        Queryable::from_parts(self.state, self.source)
    }
}

impl<E, R, O, S: Clone> Clone for Queryable<E, R, O, S> {
    fn clone(&self) -> Self {
        Self::from_parts(self.state.clone(), self.source.clone())
    }
}

impl<E, R, O, S> fmt::Debug for Queryable<E, R, O, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Queryable").field("state", &self.state).finish()
    }
}

/// A query passed to [`Queryable::join`], [`Queryable::union`] and the other operators that
/// combine two queries: a `Queryable` or a reference to one, on any source.
pub trait QueryOperand<E, R> {
    /// The query's model.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::QueryOperand;
    ///
    /// let users = User::query();
    /// assert_eq!((&users).into_model(), users.into_model());
    /// ```
    fn into_model(self) -> QueryModel;
}

impl<E, R, O, S> QueryOperand<E, R> for Queryable<E, R, O, S> {
    fn into_model(self) -> QueryModel {
        self.state
    }
}

impl<E, R, O, S> QueryOperand<E, R> for &Queryable<E, R, O, S> {
    fn into_model(self) -> QueryModel {
        self.state.clone()
    }
}

/// A query that can be the inner side of [`Queryable::join`] and the other joins: one of an entity, or
/// one of the rows of SQL written by hand, by value or by reference.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be the inner side of a join",
    note = "a join reads the whole rows of one table or of `sql_query`: call `select` after `join`, and to join a third table, call `join` on the joined query"
)]
pub trait JoinOperand<E, R>: QueryOperand<E, R> {}

// `do_not_recommend` lets the error for another query say the above, not what these need.
#[diagnostic::do_not_recommend]
impl<E: Entity, O, S> JoinOperand<E, E> for Queryable<E, E, O, S> {}

#[diagnostic::do_not_recommend]
impl<E: Entity, O, S> JoinOperand<E, E> for &Queryable<E, E, O, S> {}

/// Wraps `state` in a subquery when `nest` is set.
///
/// # Panics
///
/// Panics when a joined query must be nested: its columns are qualified with the join's
/// table aliases, which a subquery hides.
#[track_caller]
fn nested<E: QuerySource>(mut state: QueryModel, nest: bool) -> QueryModel {
    if !nest {
        return state;
    }
    assert!(E::TABLES == 1, "{JOINED}");
    let (no_tracking, relations) = (state.no_tracking, state.relations_of_rows());
    // The projection moves out, so that what follows can use every column of the entity. It
    // stays where `DISTINCT` and `GROUP BY` depend on it.
    let projection = if state.distinct || !state.group_by.is_empty() { None } else { state.projection.take() };
    let ordering = state.ordering.clone();
    let mut outer = QueryModel::new(Source::Subquery {
        query: Box::new(state),
        alias: None,
    });
    // A subquery has no order of its own: the outer query repeats it, as in Entity Framework.
    if ordering.iter().all(|(key, _)| semantics::sorts(&outer.source, key)) {
        outer.ordering = ordering;
    }
    outer.projection = projection;
    outer.no_tracking = no_tracking;
    outer.relations = relations;
    outer
}

pub(crate) fn and(left: Option<Node>, right: Option<Node>) -> Option<Node> {
    match (left, right) {
        (Some(left), Some(right)) => Some(Node::Binary(BinaryOp::And, Box::new(left), Box::new(right))),
        (left, right) => left.or(right),
    }
}

/// One side of a join: the table or the SQL written by hand when the query adds nothing to it,
/// otherwise the query as a subquery. Either way it takes the alias of `position`.
pub(crate) fn join_operand(mut state: QueryModel, position: u8) -> Source {
    let is_bare = state.is_bare();
    match &mut state.source {
        Source::Table { alias, .. } | Source::Sql { alias, .. } | Source::Elements { alias, .. } if is_bare => {
            *alias = Some(position);
            state.source
        }
        _ => Source::Subquery {
            query: Box::new(state),
            alias: Some(position),
        },
    }
}

impl<E: QuerySource, R, O, S: Clone> Queryable<E, R, O, S> {
    fn columns() -> E::Columns {
        E::columns_at(None)
    }

    #[track_caller]
    fn nested_state(&self, nest: bool) -> QueryModel {
        nested::<E>(self.state.clone(), nest)
    }

    fn is_grouped(&self) -> bool {
        !self.state.group_by.is_empty()
    }

    #[track_caller]
    pub(crate) fn filtered(&self, condition: Node) -> Queryable<E, R, Unordered, S> {
        let nest = self.state.is_paged() || self.is_grouped();
        let mut state = self.nested_state(nest);
        let condition = semantics::condition(&state.source, condition);
        state.restrict(condition);
        self.with_state(state)
    }

    fn scalar<T>(self, kind: ScalarKind) -> Scalar<T, S> {
        Scalar::new(self.state, self.source, kind)
    }

    // Filtering and projection

    /// Keeps the rows that satisfy `predicate`. Repeated calls are combined with `AND`.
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
    /// let min_age = 18;
    /// let sql = query!(User::query().where_(|u| u.age >= min_age && u.email.is_some())).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "age" >= $1 AND "email" IS NOT NULL"#);
    /// assert_eq!(sql.params, [Value::Int(18)]);
    /// ```
    #[track_caller]
    pub fn where_<F>(&self, predicate: F) -> Queryable<E, R, Unordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        let condition = predicate(&Self::columns()).into_node();
        self.filtered(condition)
    }

    /// Returns `selector`'s columns or expressions instead of the whole entity.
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
    /// let names: Queryable<User, (i64, String)> = query!(User::query().select(|u| (u.id, u.name.to_uppercase())));
    /// assert_eq!(names.to_sql(&Postgres).sql, r#"SELECT "id", UPPER("name") FROM "users""#);
    /// ```
    #[track_caller]
    pub fn select<P, F>(&self, selector: F) -> Queryable<E, P::Output, O, S>
    where
        P: Projection,
        F: FnOnce(&E::Columns) -> P,
    {
        let projection = selector(&Self::columns()).into_nodes();
        let nest = self.state.distinct || self.is_grouped();
        let mut state = self.nested_state(nest);
        state.projection = Some(semantics::values(&state.source, projection));
        self.with_state(state)
    }

    // Ordering

    /// Sorts the rows by `key_selector`, ascending, replacing any earlier ordering.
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
    /// let sql = query!(User::query().order_by(|u| u.name)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "name""#);
    /// ```
    #[track_caller]
    pub fn order_by<K, F>(&self, key_selector: F) -> Queryable<E, R, Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        let key = key_selector(&Self::columns()).into_node();
        self.ordered(key, Direction::Ascending)
    }

    /// Sorts the rows by `key_selector`, descending, replacing any earlier ordering.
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
    /// let sql = query!(User::query().order_by_descending(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" DESC"#);
    /// ```
    #[track_caller]
    pub fn order_by_descending<K, F>(&self, key_selector: F) -> Queryable<E, R, Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        let key = key_selector(&Self::columns()).into_node();
        self.ordered(key, Direction::Descending)
    }

    #[track_caller]
    fn ordered(&self, key: Node, direction: Direction) -> Queryable<E, R, Ordered, S> {
        let nest = self.state.is_paged();
        let mut state = self.nested_state(nest);
        state.ordering = vec![(semantics::value(&state.source, key), direction)];
        self.with_state(state)
    }

    /// Returns the rows in a random order, with `ORDER BY RANDOM()`, like `Shuffle` in
    /// .NET 10. It replaces any earlier ordering.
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
    /// let sql = User::query().shuffle().take(3).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY RANDOM() LIMIT 3"#);
    /// ```
    pub fn shuffle(&self) -> Queryable<E, R, Unordered, S> {
        let random = Node::Function(Function::Random, Vec::new());
        self.ordered(random, Direction::Ascending).retype()
    }

    // Partitioning and set operations

    /// Removes duplicate rows.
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
    /// let sql = query!(User::query().select(|u| u.age).distinct()).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT DISTINCT "age" FROM "users""#);
    /// ```
    #[track_caller]
    pub fn distinct(&self) -> Queryable<E, R, Unordered, S> {
        let nest = self.state.is_paged();
        let mut state = self.nested_state(nest);
        if nest {
            // The order may depend on columns that the distinct rows do not have.
            state.ordering.clear();
        }
        state.distinct = true;
        self.with_state(state)
    }

    /// Skips the first `count` rows.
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
    /// let sql = query!(User::query().order_by(|u| u.id).skip(20)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "id" OFFSET 20"#);
    /// ```
    pub fn skip(&self, count: u64) -> Queryable<E, R, Unordered, S> {
        let mut state = self.state.clone();
        state.skip = Some(state.skip.unwrap_or(0).saturating_add(count));
        state.take = state.take.map(|take| take.saturating_sub(count));
        self.with_state(state)
    }

    /// Returns at most `count` rows.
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
    /// let sql = query!(User::query().order_by(|u| u.id).skip(20).take(10)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "id" LIMIT 10 OFFSET 20"#);
    /// ```
    pub fn take(&self, count: u64) -> Queryable<E, R, Unordered, S> {
        let mut state = self.state.clone();
        state.take = Some(state.take.map_or(count, |take| take.min(count)));
        self.with_state(state)
    }

    fn compound(&self, operator: SetOperator, other: QueryModel) -> Queryable<E, R, Unordered, S> {
        let no_tracking = self.state.no_tracking || other.no_tracking;
        let relations = self.state.relations_of_rows();
        let mut state = QueryModel::new(Source::Compound {
            operator,
            left: Box::new(self.state.clone()),
            right: Box::new(other),
        });
        state.no_tracking = no_tracking;
        state.relations = relations;
        self.with_state(state)
    }

    /// The distinct rows of both queries, with `UNION`. Later clauses read the combined
    /// rows through a subquery.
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
    /// let young = query!(User::query().where_(|u| u.age < 18).select(|u| u.id));
    /// let old = query!(User::query().where_(|u| u.age > 65).select(|u| u.id));
    /// let sql = young.union(old).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "id" FROM "users" WHERE "age" < $1 UNION SELECT "id" FROM "users" WHERE "age" > $2) AS "t0""#);
    /// ```
    pub fn union<E2, Q: QueryOperand<E2, R>>(&self, other: Q) -> Queryable<E, R, Unordered, S> {
        self.compound(SetOperator::Union, other.into_model())
    }

    /// The rows of both queries, duplicates included, with `UNION ALL`.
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
    /// let names = query!(User::query().select(|u| u.name));
    /// let sql = names.clone().concat(names).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "name" FROM "users" UNION ALL SELECT "name" FROM "users") AS "t0""#);
    /// ```
    pub fn concat<E2, Q: QueryOperand<E2, R>>(&self, other: Q) -> Queryable<E, R, Unordered, S> {
        self.compound(SetOperator::UnionAll, other.into_model())
    }

    /// The distinct rows that both queries return, with `INTERSECT`.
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
    /// let ages = query!(User::query().select(|u| u.age));
    /// let with_email = query!(User::query().where_(|u| u.email.is_some()).select(|u| u.age));
    /// let sql = ages.intersect(with_email).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "age" FROM "users" INTERSECT SELECT "age" FROM "users" WHERE "email" IS NOT NULL) AS "t0""#);
    /// ```
    pub fn intersect<E2, Q: QueryOperand<E2, R>>(&self, other: Q) -> Queryable<E, R, Unordered, S> {
        self.compound(SetOperator::Intersect, other.into_model())
    }

    /// The distinct rows of this query that `other` does not return, with `EXCEPT`.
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
    /// let ages = query!(User::query().select(|u| u.age));
    /// let without_email = query!(User::query().where_(|u| u.email.is_none()).select(|u| u.age));
    /// let sql = ages.except(without_email).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "age" FROM "users" EXCEPT SELECT "age" FROM "users" WHERE "email" IS NULL) AS "t0""#);
    /// ```
    pub fn except<E2, Q: QueryOperand<E2, R>>(&self, other: Q) -> Queryable<E, R, Unordered, S> {
        self.compound(SetOperator::Except, other.into_model())
    }

    // Joins

    #[track_caller]
    fn joined<I, R2>(&self, kind: JoinKind, inner: QueryModel, on: Option<Node>) -> Queryable<(E, I), R2, Unordered, S> {
        let (left, filter, ordering) = if E::TABLES == 1 {
            (join_operand(self.state.clone(), 0), None, Vec::new())
        } else {
            let state = self.state.clone();
            assert!(
                state.projection.is_none() && !state.distinct && !state.is_paged() && state.group_by.is_empty(),
                "a joined query can be joined again only before select, distinct, skip, take or group_by"
            );
            (state.source, state.filter, state.ordering)
        };
        let no_tracking = self.state.no_tracking || inner.no_tracking;
        // A side that is a table alone is no query any more.
        let tags = [self.state.tags.as_slice(), &inner.tags].concat();
        let mut relations = self.state.relations_of_rows();
        relations.resize(usize::from(E::TABLES), Relations::default());
        relations.push(inner.relations_of_rows().pop().unwrap_or_default());
        let right = join_operand(inner, E::TABLES);
        // A right join keeps every inner row, so a filter on the outer rows moves into the
        // join condition instead of the `WHERE` clause.
        let (on, filter) = match kind {
            JoinKind::Right => (and(on, filter), None),
            _ => (on, filter),
        };
        let source = Source::Join {
            kind,
            left: Box::new(left),
            right: Box::new(right),
            on: None,
        };
        if let Some(on) = &on {
            semantics::check(&source, on);
        }
        let Source::Join { kind, left, right, .. } = source else { unreachable!() };
        let mut state = QueryModel::new(Source::Join { kind, left, right, on });
        state.tags = tags;
        state.filter = filter;
        state.ordering = ordering;
        state.no_tracking = no_tracking;
        state.relations = relations;
        Queryable::from_parts(state, self.source.clone())
    }

    fn join_condition<I, K, OK, IK>(outer_key: OK, inner_key: IK) -> Node
    where
        I: QuerySource,
        OK: FnOnce(&E::Columns) -> Expr<K>,
        IK: FnOnce(&I::Columns) -> Expr<K>,
    {
        let outer = outer_key(&E::columns_at(Some(0))).into_node();
        let inner = inner_key(&I::columns_at(Some(E::TABLES))).into_node();
        Node::Binary(BinaryOp::Eq, Box::new(outer), Box::new(inner))
    }

    /// Pairs each row with every row of `inner` that has an equal key, with `INNER JOIN`.
    /// Later closures receive both tables' columns, as in `|(u, o)| u.id == o.user_id`.
    ///
    /// # Panics
    ///
    /// Panics if this query is already a join and has a `select`, `distinct`, `skip`,
    /// `take` or `group_by`.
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
    /// let sql = query!(User::query()
    ///     .join(Order::query(), |u| u.id, |o| o.user_id)
    ///     .where_(|(_, o)| o.total > 100.0)
    ///     .select(|(u, o)| (u.name, o.total)))
    /// .to_sql(&Postgres);
    /// assert_eq!(
    ///     sql.sql,
    ///     r#"SELECT "j0"."name", "j1"."total" FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id" WHERE "j1"."total" > $1"#
    /// );
    /// ```
    #[track_caller]
    pub fn join<I, RI, K, Q, OK, IK>(&self, inner: Q, outer_key: OK, inner_key: IK) -> Queryable<(E, I), (R, RI), Unordered, S>
    where
        I: QuerySource,
        Q: JoinOperand<I, RI>,
        OK: FnOnce(&E::Columns) -> Expr<K>,
        IK: FnOnce(&I::Columns) -> Expr<K>,
    {
        let on = Self::join_condition::<I, K, OK, IK>(outer_key, inner_key);
        self.joined(JoinKind::Inner, inner.into_model(), Some(on))
    }

    /// Pairs each row with every row of `inner` that has an equal key, or with `None`,
    /// with `LEFT JOIN`.
    ///
    /// The columns of `inner` keep their Rust types in later closures, so a `select` of an
    /// inner column such as `o.id` has the type `i64` even though rows without a match
    /// return `NULL` there. Read such a column as an `Option` when you load the rows.
    ///
    /// # Panics
    ///
    /// Panics in the same cases as [`join`](Self::join).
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
    /// let rows = query!(User::query().left_join(Order::query(), |u| u.id, |o| o.user_id).select(|(u, o)| (u.name, o.id)));
    /// assert_eq!(
    ///     rows.to_sql(&Postgres).sql,
    ///     r#"SELECT "j0"."name", "j1"."id" FROM "users" AS "j0" LEFT JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id""#
    /// );
    /// ```
    #[track_caller]
    pub fn left_join<I, RI, K, Q, OK, IK>(&self, inner: Q, outer_key: OK, inner_key: IK) -> Queryable<(E, I), (R, Option<RI>), Unordered, S>
    where
        I: QuerySource,
        Q: JoinOperand<I, RI>,
        OK: FnOnce(&E::Columns) -> Expr<K>,
        IK: FnOnce(&I::Columns) -> Expr<K>,
    {
        let on = Self::join_condition::<I, K, OK, IK>(outer_key, inner_key);
        self.joined(JoinKind::Left, inner.into_model(), Some(on))
    }

    /// Pairs each row of `inner` with every row that has an equal key, or with `None`,
    /// with `RIGHT JOIN`. SQLite supports it from version 3.39.
    ///
    /// As with [`left_join`](Self::left_join), the columns of this query keep their Rust
    /// types although they are `NULL` in rows without a match.
    ///
    /// # Panics
    ///
    /// Panics in the same cases as [`join`](Self::join).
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
    /// let sql = query!(User::query().right_join(Order::query(), |u| u.id, |o| o.user_id).select(|(u, o)| (u.name, o.id))).to_sql(&Postgres);
    /// assert_eq!(
    ///     sql.sql,
    ///     r#"SELECT "j0"."name", "j1"."id" FROM "users" AS "j0" RIGHT JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id""#
    /// );
    /// ```
    #[track_caller]
    pub fn right_join<I, RI, K, Q, OK, IK>(&self, inner: Q, outer_key: OK, inner_key: IK) -> Queryable<(E, I), (Option<R>, RI), Unordered, S>
    where
        I: QuerySource,
        Q: JoinOperand<I, RI>,
        OK: FnOnce(&E::Columns) -> Expr<K>,
        IK: FnOnce(&I::Columns) -> Expr<K>,
    {
        let on = Self::join_condition::<I, K, OK, IK>(outer_key, inner_key);
        self.joined(JoinKind::Right, inner.into_model(), Some(on))
    }

    /// Pairs each row with every row of `inner`, with `CROSS JOIN`, like a `SelectMany`
    /// over a second table. Filter the pairs with `where_`.
    ///
    /// # Panics
    ///
    /// Panics in the same cases as [`join`](Self::join).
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
    /// let sql = query!(User::query()
    ///     .select_many(Order::query())
    ///     .where_(|(u, o)| u.id == o.user_id)
    ///     .select(|(u, o)| (u.name, o.total)))
    /// .to_sql(&Postgres);
    /// assert_eq!(
    ///     sql.sql,
    ///     r#"SELECT "j0"."name", "j1"."total" FROM "users" AS "j0" CROSS JOIN "orders" AS "j1" WHERE "j0"."id" = "j1"."user_id""#
    /// );
    /// ```
    #[track_caller]
    pub fn select_many<I, RI, Q>(&self, inner: Q) -> Queryable<(E, I), (R, RI), Unordered, S>
    where
        I: QuerySource,
        Q: JoinOperand<I, RI>,
    {
        self.joined(JoinKind::Cross, inner.into_model(), None)
    }

    // Grouping

    /// Groups the rows by `key_selector`, one column or a tuple of them, with `GROUP BY`.
    /// Closures on the result receive a [`Group`](super::Group) with the key and aggregates
    /// such as `g.count()`.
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
    /// let sql = query!(User::query().group_by(|u| u.age).where_(|g| g.count() > 1).select(|g| (g.key(), g.count()))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", COUNT(*) FROM "users" GROUP BY "age" HAVING COUNT(*) > $1"#);
    /// ```
    #[track_caller]
    pub fn group_by<P, F>(&self, key_selector: F) -> GroupedQueryable<E, P, Unordered, S>
    where
        P: Projection + Clone,
        F: FnOnce(&E::Columns) -> P,
    {
        let key = key_selector(&Self::columns());
        let nest = self.state.is_paged() || self.state.distinct || self.is_grouped();
        let mut state = self.nested_state(nest);
        let nodes = semantics::values(&state.source, key.clone().into_nodes());
        state.ordering.clear();
        state.group_by = nodes.clone();
        state.projection = Some(nodes);
        GroupedQueryable::new(state, key, self.source.clone())
    }

    /// Counts the rows of each key, like `CountBy`: `group_by` with a `select` of the key
    /// and `COUNT(*)`.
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
    /// let counts: Queryable<User, (i32, usize)> = query!(User::query().count_by(|u| u.age));
    /// assert_eq!(counts.to_sql(&Postgres).sql, r#"SELECT "age", COUNT(*) FROM "users" GROUP BY "age""#);
    /// ```
    #[track_caller]
    pub fn count_by<K, F>(&self, key_selector: F) -> Queryable<E, (K, usize), Unordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.group_by(key_selector).select(|group| (group.key(), group.count()))
    }

    // Element operators

    /// At most `count` rows, of which an operator takes the first. SQL written by hand that is not a
    /// query, such as `UPDATE ... RETURNING`, has no limit: it runs to its end.
    fn at_most(&self, count: u64) -> Queryable<E, R, Unordered, S> {
        match self.state.as_written() {
            Some(sql) if !sql.is_query() => self.with_state(self.state.clone()),
            _ => self.take(count),
        }
    }

    /// The first row, with `LIMIT 1`. The database returns no row when there is none.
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
    /// let sql = query!(User::query().order_by(|u| u.age)).first().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" LIMIT 1"#);
    /// ```
    pub fn first(&self) -> Scalar<R, S> {
        self.at_most(1).scalar(ScalarKind::Rows(Fetch::First))
    }

    /// The first row or nothing, with `LIMIT 1`. Same SQL as [`first`](Self::first).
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
    /// let sql = query!(User::query().where_(|u| u.name == "Eve")).first_or_default().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "name" = $1 LIMIT 1"#);
    /// ```
    pub fn first_or_default(&self) -> Scalar<Option<R>, S> {
        self.at_most(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }

    /// The only row, with `LIMIT 2` so that a second row can be detected.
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
    /// let sql = query!(User::query().where_(|u| u.id == 7)).single().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "id" = $1 LIMIT 2"#);
    /// ```
    pub fn single(&self) -> Scalar<R, S> {
        self.at_most(2).scalar(ScalarKind::Rows(Fetch::Single))
    }

    /// The only row or nothing, with `LIMIT 2`. Same SQL as [`single`](Self::single).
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
    /// let sql = query!(User::query().select(|u| u.name).where_(|u| u.id == 7)).single_or_default().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "name" FROM "users" WHERE "id" = $1 LIMIT 2"#);
    /// ```
    pub fn single_or_default(&self) -> Scalar<Option<R>, S> {
        self.at_most(2).scalar(ScalarKind::Rows(Fetch::SingleOrDefault))
    }

    /// The row at `index`, with `LIMIT 1 OFFSET index`.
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
    /// let sql = query!(User::query().order_by(|u| u.id)).element_at(2).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "id" LIMIT 1 OFFSET 2"#);
    /// ```
    pub fn element_at(&self, index: u64) -> Scalar<R, S> {
        self.skip(index).take(1).scalar(ScalarKind::Rows(Fetch::First))
    }

    /// The row at `index` or nothing. Same SQL as [`element_at`](Self::element_at).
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
    /// let sql = query!(User::query().order_by(|u| u.id).select(|u| u.name)).element_at_or_default(5).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "name" FROM "users" ORDER BY "id" LIMIT 1 OFFSET 5"#);
    /// ```
    pub fn element_at_or_default(&self, index: u64) -> Scalar<Option<R>, S> {
        self.skip(index).take(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }

    /// The row with the smallest key, with `ORDER BY key LIMIT 1`.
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
    /// let sql = query!(User::query().select(|u| u.name).min_by(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "name" FROM "users" ORDER BY "age" LIMIT 1"#);
    /// ```
    #[track_caller]
    pub fn min_by<K, F>(&self, key_selector: F) -> Scalar<Option<R>, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.order_by(key_selector).take(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }

    /// The row with the largest key, with `ORDER BY key DESC LIMIT 1`.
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
    /// let sql = query!(User::query().select(|u| u.name).max_by(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "name" FROM "users" ORDER BY "age" DESC LIMIT 1"#);
    /// ```
    #[track_caller]
    pub fn max_by<K, F>(&self, key_selector: F) -> Scalar<Option<R>, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.order_by_descending(key_selector).take(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }

    // Quantifiers

    /// Counts the rows instead of returning them.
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
    /// let sql = query!(User::query().where_(|u| u.age >= 18)).count().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM "users" WHERE "age" >= $1"#);
    /// ```
    pub fn count(&self) -> Scalar<usize, S> {
        self.clone().scalar(ScalarKind::Count)
    }

    /// Counts the rows as an `i64`, like `LongCount`. Same SQL as [`count`](Self::count).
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
    /// let sql = User::query().take(100).long_count().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM (SELECT "id", "name", "age", "email" FROM "users" LIMIT 100) AS "t0""#);
    /// ```
    pub fn long_count(&self) -> Scalar<i64, S> {
        self.clone().scalar(ScalarKind::Count)
    }

    /// Checks whether any row exists instead of returning them. For `Any(predicate)`, call
    /// `where_` first.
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
    /// let sql = query!(User::query().where_(|u| u.age > 60)).any().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT EXISTS (SELECT "id", "name", "age", "email" FROM "users" WHERE "age" > $1)"#);
    /// ```
    pub fn any(&self) -> Scalar<bool, S> {
        Scalar::exists(self.state.clone(), self.source.clone())
    }

    /// Checks whether every row satisfies `predicate`, as `NOT EXISTS` of a row that does
    /// not. A row where `predicate` is `NULL` does not count against it.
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
    /// let sql = query!(User::query().all(|u| u.age >= 18)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT NOT EXISTS (SELECT "id", "name", "age", "email" FROM "users" WHERE NOT "age" >= $1)"#);
    /// ```
    #[track_caller]
    pub fn all<F>(&self, predicate: F) -> Scalar<bool, S>
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        let condition = predicate(&Self::columns()).into_node();
        self.filtered(Node::Not(Box::new(condition))).scalar(ScalarKind::NotExists)
    }

    /// Checks whether the query's only column contains `value`, as `value IN (...)`. It
    /// needs a `select` of one column, so that `value` has the row type.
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
    /// let sql = query!(User::query().select(|u| u.name)).contains("Eve").to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT $1 IN (SELECT "name" FROM "users")"#);
    /// assert_eq!(sql.params, [Value::Text("Eve".into())]);
    /// ```
    pub fn contains<V>(&self, value: &V) -> Scalar<bool, S>
    where
        V: SqlValue<R> + ?Sized,
    {
        let value = value.to_value();
        self.clone().scalar(ScalarKind::Contains(value))
    }

    // Aggregation

    #[track_caller]
    fn aggregate<T>(&self, function: AggregateFunction, argument: Node, complete: impl FnOnce(Node) -> Node) -> Scalar<T, S> {
        let mut state = self.state.clone();
        if !state.distinct && !self.is_grouped() {
            // The argument is about the columns of the entity, whatever `select` chose.
            state.projection = None;
        }
        let aggregate = Node::Aggregate(function, Some(Box::new(argument)));
        let aggregate = if state.is_plain() {
            semantics::value(&state.source, aggregate)
        } else {
            assert!(E::TABLES == 1, "{JOINED}");
            let rows = Source::Subquery {
                query: Box::new(state.clone()),
                alias: None,
            };
            semantics::value(&rows, aggregate)
        };
        Scalar::new(state, self.source.clone(), ScalarKind::Aggregate(complete(aggregate)))
    }

    /// The sum of `selector` over the rows, with `COALESCE(SUM(...), 0)` so that no rows
    /// sum to zero as in .NET.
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
    /// let sql = query!(User::query().sum(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT COALESCE(SUM("age"), $1) FROM "users""#);
    /// assert_eq!(sql.params, [Value::Int(0)]);
    /// ```
    #[track_caller]
    pub fn sum<T, F>(&self, selector: F) -> Scalar<T, S>
    where
        T: Default + SqlValue<T>,
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        let argument = selector(&Self::columns()).into_node();
        let zero = Node::Value(T::default().to_value());
        self.aggregate(AggregateFunction::Sum, argument, |sum| Node::Coalesce(Box::new(sum), Box::new(zero)))
    }

    /// The smallest value of `selector`, `None` when there are no rows.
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
    /// let sql = query!(User::query().min(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT MIN("age") FROM "users""#);
    /// ```
    #[track_caller]
    pub fn min<T, F>(&self, selector: F) -> Scalar<Option<T>, S>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        let argument = selector(&Self::columns()).into_node();
        self.aggregate(AggregateFunction::Min, argument, |aggregate| aggregate)
    }

    /// The largest value of `selector`, `None` when there are no rows.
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
    /// let sql = query!(Order::query().where_(|o| o.user_id == 1).max(|o| o.total)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT MAX("total") FROM "orders" WHERE "user_id" = $1"#);
    /// ```
    #[track_caller]
    pub fn max<T, F>(&self, selector: F) -> Scalar<Option<T>, S>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        let argument = selector(&Self::columns()).into_node();
        self.aggregate(AggregateFunction::Max, argument, |aggregate| aggregate)
    }

    /// The mean of `selector`, `None` when there are no rows.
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
    /// let sql = query!(User::query().average(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT CAST(AVG("age") AS DOUBLE PRECISION) FROM "users""#);
    /// ```
    #[track_caller]
    pub fn average<T, F>(&self, selector: F) -> Scalar<Option<f64>, S>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        let argument = selector(&Self::columns()).into_node();
        self.aggregate(AggregateFunction::Average, argument, |aggregate| aggregate)
    }

    // Translation

    /// The translator-independent form of the query.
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
    /// let query = query!(User::query().where_(|u| u.age > 1).take(5));
    /// assert_eq!(query.model().take, Some(5));
    /// assert!(query.model().filter.is_some());
    /// ```
    pub fn model(&self) -> &QueryModel {
        &self.state
    }

    /// Translates the query with `translator`, such as a SQL dialect or `SeaQuery`.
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
    /// let sql = User::query().take(1).translate(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" LIMIT 1"#);
    /// ```
    pub fn translate<T: Translator + ?Sized>(&self, translator: &T) -> T::Output {
        translator.translate(Statement::Select(&self.state.with_required()))
    }

    /// Renders the query as SQL for `dialect` with the built-in translator.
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
    /// use linqrs::query::MySql;
    ///
    /// let sql = query!(User::query().where_(|u| u.name.starts_with("A"))).to_sql(&MySql);
    /// assert_eq!(sql.sql, r"SELECT `id`, `name`, `age`, `email` FROM `users` WHERE `name` LIKE ? ESCAPE '\\'");
    /// assert_eq!(sql.params, [Value::Text("A%".into())]);
    /// ```
    #[cfg(feature = "sql")]
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.translate(dialect)
    }
}

impl<E: QuerySource, R, S: Clone> Queryable<E, R, Ordered, S> {
    /// Sorts rows with equal keys by `key_selector`, ascending.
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
    /// let sql = query!(User::query().order_by_descending(|u| u.age).then_by(|u| u.name)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" DESC, "name""#);
    /// ```
    #[track_caller]
    pub fn then_by<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        let mut state = self.state.clone();
        let key = semantics::value(&state.source, key_selector(&Self::columns()).into_node());
        state.ordering.push((key, Direction::Ascending));
        self.with_state(state)
    }

    /// Sorts rows with equal keys by `key_selector`, descending.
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
    /// let sql = query!(User::query().order_by(|u| u.age).then_by_descending(|u| u.id)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age", "id" DESC"#);
    /// ```
    #[track_caller]
    pub fn then_by_descending<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        let mut state = self.state.clone();
        let key = semantics::value(&state.source, key_selector(&Self::columns()).into_node());
        state.ordering.push((key, Direction::Descending));
        self.with_state(state)
    }

    #[track_caller]
    fn reversed(&self) -> Queryable<E, R, Unordered, S> {
        let ordering = self.state.ordering.clone();
        let nest = self.state.is_paged();
        let mut state = self.nested_state(nest);
        state.ordering = ordering.into_iter().map(|(key, direction)| (key, direction.reversed())).collect();
        self.with_state(state)
    }

    /// Returns the rows in the opposite order, like `Reverse` after `OrderBy`.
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
    /// let sql = query!(User::query().order_by(|u| u.age).then_by_descending(|u| u.id)).reverse().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" DESC, "id""#);
    /// ```
    pub fn reverse(&self) -> Queryable<E, R, Ordered, S> {
        self.reversed().retype()
    }

    /// The last row in the query's order, read as the first row of the reversed order.
    /// Like Entity Framework Core, it needs an ordering.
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
    /// let sql = query!(User::query().order_by(|u| u.age)).last().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" DESC LIMIT 1"#);
    /// ```
    pub fn last(&self) -> Scalar<R, S> {
        self.reversed().take(1).scalar(ScalarKind::Rows(Fetch::First))
    }

    /// The last row or nothing. Same SQL as [`last`](Self::last).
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
    /// let sql = query!(User::query().order_by(|u| u.id).select(|u| u.name)).last_or_default().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "name" FROM "users" ORDER BY "id" DESC LIMIT 1"#);
    /// ```
    pub fn last_or_default(&self) -> Scalar<Option<R>, S> {
        self.reversed().take(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }
}

impl<E: EntityValues, O, S: Clone> Queryable<E, E, O, S> {
    /// The entity with `key`, or `None`, like `DbSet.Find`: a value of the key's type, or a
    /// tuple of them for a key of several fields. It does not compile for an entity without a
    /// key. Run it with `execute`, or call `find_async` on a table bound to an async source.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// let sql = User::query().find(7).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "id" = $1 LIMIT 1"#);
    /// assert_eq!(sql.params, [Value::Int(7)]);
    /// ```
    #[track_caller]
    pub fn find<K: KeyValue<E::Key>>(&self, key: K) -> Scalar<Option<E>, S> {
        const { assert_key::<E>() };
        self.with_key(key.key_values())
    }

    /// The entity whose key columns have `values`, in their order, or `None`.
    #[track_caller]
    pub(crate) fn with_key(&self, values: Vec<Value>) -> Scalar<Option<E>, S> {
        let condition = E::KEY
            .iter()
            .zip(values)
            .map(|(&position, value)| {
                Node::Binary(BinaryOp::Eq, Box::new(Node::column(E::COLUMNS[position])), Box::new(Node::Value(value)))
            })
            .reduce(|left, right| Node::Binary(BinaryOp::And, Box::new(left), Box::new(right)))
            .expect("an entity with a key has a key column");
        self.filtered(condition).take(1).scalar(ScalarKind::Rows(Fetch::FirstOrDefault))
    }
}

/// How an element operator turns the rows it fetched into one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fetch {
    /// The first row; no row is an error.
    First,
    /// The first row, or `None`.
    FirstOrDefault,
    /// The only row; no row or a second row is an error.
    Single,
    /// The only row, or `None`; a second row is an error.
    SingleOrDefault,
}

#[derive(Debug, Clone)]
enum ScalarKind {
    // Read only when running the query, which needs the `sql` feature.
    Rows(#[cfg_attr(not(feature = "sql"), allow(dead_code))] Fetch),
    Count,
    Exists,
    NotExists,
    Aggregate(Node),
    Contains(Value),
}

/// A query that returns one value of type `T`, such as a count, an aggregate or a single
/// row.
pub struct Scalar<T, S = ()> {
    state: QueryModel,
    source: S,
    kind: ScalarKind,
    _type: PhantomData<fn() -> T>,
}

impl<T, S: Clone> Clone for Scalar<T, S> {
    fn clone(&self) -> Self {
        Self::new(self.state.clone(), self.source.clone(), self.kind.clone())
    }
}

impl<T, S> fmt::Debug for Scalar<T, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scalar").field("state", &self.state).field("kind", &self.kind).finish()
    }
}

impl<T, S> Scalar<T, S> {
    fn new(state: QueryModel, source: S, kind: ScalarKind) -> Self {
        Self {
            state,
            source,
            kind,
            _type: PhantomData,
        }
    }

    pub(crate) fn count(state: QueryModel, source: S) -> Self {
        Self::new(state, source, ScalarKind::Count)
    }

    pub(crate) fn exists(mut state: QueryModel, source: S) -> Self {
        if state.distinct && state.skip.is_some() {
            // SQLite leaves `DISTINCT` out of an `EXISTS`, and would skip rows that are equal.
            state = QueryModel::new(Source::Subquery {
                query: Box::new(state),
                alias: None,
            });
            state.projection = Some(Vec::new());
        }
        Self::new(state, source, ScalarKind::Exists)
    }

    /// The scalar as a subquery, in an expression of another query.
    pub(crate) fn to_node(&self) -> Node {
        let mut query = self.state.clone();
        if !query.is_paged() {
            // Which rows there are does not depend on their order.
            query.ordering.clear();
        }
        match &self.kind {
            // SQL cannot report a second row here: `single` takes the first one, as in Entity Framework.
            ScalarKind::Rows(_) => {
                query.take = query.take.map(|take| take.min(1));
                Node::Subquery(Box::new(query))
            }
            ScalarKind::Count => Node::Subquery(Box::new(query.aggregated(Node::Aggregate(AggregateFunction::Count, None)))),
            ScalarKind::Aggregate(expression) => Node::Subquery(Box::new(query.aggregated(expression.clone()))),
            ScalarKind::Exists | ScalarKind::NotExists => {
                // Nor does it matter which values they have, or whether they are equal.
                (query.projection, query.distinct) = (Some(Vec::new()), false);
                Node::Exists {
                    query: Box::new(query),
                    negated: matches!(self.kind, ScalarKind::NotExists),
                }
            }
            ScalarKind::Contains(value) => Node::InQuery {
                target: Box::new(Node::Value(value.clone())),
                query: Box::new(query),
            },
        }
    }

    /// The source the query runs on: `()` for a query that is not bound to a database.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// assert_eq!(User::query().count().source(), &());
    /// ```
    pub fn source(&self) -> &S {
        &self.source
    }

    /// Turns the rows the statement returned into the operator's value, failing as the
    /// operator does in .NET.
    #[cfg(feature = "sql")]
    pub(crate) fn decode(&self, rows: Vec<Vec<Value>>) -> Result<T, QueryError>
    where
        T: FromRow,
    {
        let fetch = match self.kind {
            ScalarKind::Rows(fetch) => fetch,
            // Counts, quantifiers and aggregates return exactly one row of one column.
            _ => Fetch::First,
        };
        let found = rows.len();
        let mut rows = rows.into_iter();
        if found > 1 && matches!(fetch, Fetch::Single | Fetch::SingleOrDefault) {
            return Err(QueryError::MoreThanOneElement);
        }
        match (rows.next(), fetch) {
            (Some(row), Fetch::First | Fetch::Single) => T::from_row(&mut RowReader::new(row)),
            (Some(row), Fetch::FirstOrDefault | Fetch::SingleOrDefault) => T::from_found_row(&mut RowReader::new(row)),
            (None, Fetch::First | Fetch::Single) => Err(QueryError::NoElements),
            (None, Fetch::FirstOrDefault | Fetch::SingleOrDefault) => T::missing().ok_or(QueryError::NoElements),
        }
    }

    /// The translator-independent form of the underlying query.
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
    /// let first = User::query().first();
    /// assert_eq!(first.model().take, Some(1));
    /// ```
    pub fn model(&self) -> &QueryModel {
        &self.state
    }

    /// The statement that a translator renders.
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
    /// use linqrs::query::Statement;
    ///
    /// assert!(matches!(User::query().count().statement(), Statement::Count(_)));
    /// assert!(matches!(User::query().first().statement(), Statement::Select(_)));
    /// ```
    pub fn statement(&self) -> Statement<'_> {
        match &self.kind {
            ScalarKind::Rows(_) => Statement::Select(&self.state),
            ScalarKind::Count => Statement::Count(&self.state),
            ScalarKind::Exists => Statement::Exists(&self.state),
            ScalarKind::NotExists => Statement::NotExists(&self.state),
            ScalarKind::Aggregate(expression) => Statement::Aggregate {
                model: &self.state,
                expression,
            },
            ScalarKind::Contains(value) => Statement::Contains { model: &self.state, value },
        }
    }

    /// Translates the query with `translator`, such as a SQL dialect or `SeaQuery`.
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
    /// let sql = User::query().count().translate(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM "users""#);
    /// ```
    pub fn translate<U: Translator + ?Sized>(&self, translator: &U) -> U::Output {
        match self.statement() {
            Statement::Select(model) => translator.translate(Statement::Select(&model.with_required())),
            statement => statement.joined(|statement| translator.translate(statement)),
        }
    }

    /// Renders the query as SQL for `dialect` with the built-in translator.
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
    /// let sql = query!(User::query().where_(|u| u.email.is_none()).max(|u| u.age)).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT MAX("age") FROM "users" WHERE "email" IS NULL"#);
    /// ```
    #[cfg(feature = "sql")]
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.translate(dialect)
    }
}
