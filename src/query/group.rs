use std::fmt;
use std::marker::PhantomData;

use super::expr::{AggregateFunction, BinaryOp, Node};
#[cfg(feature = "sql")]
use super::{Dialect, SqlQuery};
use super::{Direction, Expr, Function, Ordered, Projection, QueryModel, QuerySource, Queryable, Scalar, Statement, Translator, Unordered, Value, semantics};

/// A query grouped with [`Queryable::group_by`], like `IQueryable<IGrouping<K, E>>`.
///
/// `where_` filters groups with `HAVING`, `order_by` sorts them, and `select` turns each
/// group into one row. Their closures receive a [`Group`]:
///
/// ```ignore
/// let ages = query!(User::query()
///     .group_by(|u| u.age)
///     .where_(|g| g.count() > 1)
///     .order_by_descending(|g| g.count())
///     .select(|g| (g.key(), g.count(), g.max(|u| u.name))));
/// ```
pub struct GroupedQueryable<E, P, O = Unordered, S = ()> {
    state: QueryModel,
    key: P,
    source: S,
    _marker: PhantomData<fn() -> (E, O)>,
}

impl<E, P: Clone, O, S: Clone> Clone for GroupedQueryable<E, P, O, S> {
    fn clone(&self) -> Self {
        Self::from_parts(self.state.clone(), self.key.clone(), self.source.clone())
    }
}

impl<E, P, O, S> fmt::Debug for GroupedQueryable<E, P, O, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GroupedQueryable").field("state", &self.state).finish()
    }
}

impl<E, P, O, S> GroupedQueryable<E, P, O, S> {
    fn from_parts(state: QueryModel, key: P, source: S) -> Self {
        Self {
            state,
            key,
            source,
            _marker: PhantomData,
        }
    }
}

impl<E, P, S> GroupedQueryable<E, P, Unordered, S> {
    pub(crate) fn new(state: QueryModel, key: P, source: S) -> Self {
        Self::from_parts(state, key, source)
    }
}

impl<E: QuerySource, P: Projection + Clone, O, S: Clone> GroupedQueryable<E, P, O, S> {
    fn group(&self) -> Group<E, P> {
        Group {
            key: self.key.clone(),
            _entity: PhantomData,
        }
    }

    /// Keeps the groups that satisfy `predicate`, with `HAVING`. Repeated calls are
    /// combined with `AND`.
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
    /// let sql = query!(User::query().group_by(|u| u.age).where_(|g| g.count() >= 2).select(|g| g.key())).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age" HAVING COUNT(*) >= $1"#);
    /// ```
    #[track_caller]
    pub fn where_<F>(&self, predicate: F) -> Self
    where
        F: FnOnce(&Group<E, P>) -> Expr<bool>,
    {
        let condition = semantics::condition(&self.state.source, predicate(&self.group()).into_node());
        let mut this = self.clone();
        this.state.having = Some(match this.state.having.take() {
            Some(existing) => Node::Binary(BinaryOp::And, Box::new(existing), Box::new(condition)),
            None => condition,
        });
        this
    }

    /// Sorts the groups by `key_selector`, ascending, replacing any earlier ordering.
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
    /// let sql = query!(User::query().group_by(|u| u.age).order_by(|g| g.count()).select(|g| (g.key(), g.count()))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", COUNT(*) FROM "users" GROUP BY "age" ORDER BY COUNT(*)"#);
    /// ```
    #[track_caller]
    pub fn order_by<K, F>(&self, key_selector: F) -> GroupedQueryable<E, P, Ordered, S>
    where
        F: FnOnce(&Group<E, P>) -> Expr<K>,
    {
        let key = key_selector(&self.group()).into_node();
        self.ordered(key, Direction::Ascending)
    }

    /// Sorts the groups by `key_selector`, descending, replacing any earlier ordering.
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
    /// let sql = query!(User::query().group_by(|u| u.age).order_by_descending(|g| g.max(|u| u.id)).select(|g| g.key())).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age" ORDER BY MAX("id") DESC"#);
    /// ```
    #[track_caller]
    pub fn order_by_descending<K, F>(&self, key_selector: F) -> GroupedQueryable<E, P, Ordered, S>
    where
        F: FnOnce(&Group<E, P>) -> Expr<K>,
    {
        let key = key_selector(&self.group()).into_node();
        self.ordered(key, Direction::Descending)
    }

    #[track_caller]
    fn ordered(&self, key: Node, direction: Direction) -> GroupedQueryable<E, P, Ordered, S> {
        let mut state = self.state.clone();
        state.ordering = vec![(semantics::value(&state.source, key), direction)];
        GroupedQueryable::from_parts(state, self.key.clone(), self.source.clone())
    }

    /// Turns each group into one row of `selector`'s key parts and aggregates.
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
    /// let rows: Queryable<User, (i32, bool, usize)> =
    ///     query!(User::query().group_by(|u| (u.age, u.email.is_some())).select(|g| (g.key().0, g.key().1, g.count())));
    /// assert_eq!(
    ///     rows.to_sql(&Postgres).sql,
    ///     r#"SELECT "age", "email" IS NOT NULL, COUNT(*) FROM "users" GROUP BY "age", "email" IS NOT NULL"#
    /// );
    /// ```
    #[track_caller]
    pub fn select<Q, F>(&self, selector: F) -> Queryable<E, Q::Output, O, S>
    where
        Q: Projection,
        F: FnOnce(&Group<E, P>) -> Q,
    {
        let projection = selector(&self.group()).into_nodes();
        let mut state = self.state.clone();
        state.projection = Some(semantics::values(&state.source, projection));
        Queryable::from_parts(state, self.source.clone())
    }

    /// Counts the groups.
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
    /// let sql = query!(User::query().group_by(|u| u.age)).count().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM (SELECT "age" FROM "users" GROUP BY "age") AS "t0""#);
    /// ```
    pub fn count(&self) -> Scalar<usize, S> {
        Scalar::count(self.state.clone(), self.source.clone())
    }

    /// Checks whether there is any group.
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
    /// let sql = query!(User::query().group_by(|u| u.age).where_(|g| g.count() > 3)).any().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT EXISTS (SELECT "age" FROM "users" GROUP BY "age" HAVING COUNT(*) > $1)"#);
    /// ```
    pub fn any(&self) -> Scalar<bool, S> {
        Scalar::exists(self.state.clone(), self.source.clone())
    }

    /// The translator-independent form of the query, which selects the group keys.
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
    /// let groups = query!(User::query().group_by(|u| (u.age, u.name)));
    /// assert_eq!(groups.model().group_by.len(), 2);
    /// ```
    pub fn model(&self) -> &QueryModel {
        &self.state
    }

    /// Translates the query of the group keys with `translator`.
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
    /// let sql = query!(User::query().group_by(|u| u.age)).translate(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age""#);
    /// ```
    pub fn translate<T: Translator + ?Sized>(&self, translator: &T) -> T::Output {
        translator.translate(Statement::Select(&self.state.with_joins()))
    }

    /// Renders the query of the group keys as SQL for `dialect`.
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
    /// let sql = query!(User::query().group_by(|u| (u.age, u.name))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", "name" FROM "users" GROUP BY "age", "name""#);
    /// ```
    #[cfg(feature = "sql")]
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.translate(dialect)
    }
}

impl<E: QuerySource, P: Projection + Clone, S: Clone> GroupedQueryable<E, P, Ordered, S> {
    /// Sorts groups with equal keys by `key_selector`, ascending.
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
    /// let sql = query!(User::query().group_by(|u| u.age).order_by_descending(|g| g.count()).then_by(|g| g.key()).select(|g| g.key())).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age" ORDER BY COUNT(*) DESC, "age""#);
    /// ```
    #[track_caller]
    pub fn then_by<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&Group<E, P>) -> Expr<K>,
    {
        let key = semantics::value(&self.state.source, key_selector(&self.group()).into_node());
        let mut this = self.clone();
        this.state.ordering.push((key, Direction::Ascending));
        this
    }

    /// Sorts groups with equal keys by `key_selector`, descending.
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
    /// let sql = query!(User::query().group_by(|u| u.age).order_by(|g| g.count()).then_by_descending(|g| g.key()).select(|g| g.key())).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age" ORDER BY COUNT(*), "age" DESC"#);
    /// ```
    #[track_caller]
    pub fn then_by_descending<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&Group<E, P>) -> Expr<K>,
    {
        let key = semantics::value(&self.state.source, key_selector(&self.group()).into_node());
        let mut this = self.clone();
        this.state.ordering.push((key, Direction::Descending));
        this
    }
}

/// One group in the closures of a [`GroupedQueryable`], like `IGrouping<K, E>`: its key
/// and aggregates over its rows. Aggregate closures receive the rows' columns, as in
/// `g.sum(|u| u.age)`.
pub struct Group<E, P> {
    key: P,
    _entity: PhantomData<fn() -> E>,
}

impl<E: QuerySource, P: Clone> Group<E, P> {
    /// The group's key: an expression, or a tuple of them for a key of several columns.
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
    /// let ages: Queryable<User, i32> = query!(User::query().group_by(|u| u.age).select(|g| g.key()));
    /// assert_eq!(ages.to_sql(&Postgres).sql, r#"SELECT "age" FROM "users" GROUP BY "age""#);
    /// ```
    pub fn key(&self) -> P {
        self.key.clone()
    }

    fn aggregate<T, U, F>(function: AggregateFunction, selector: F) -> Expr<T>
    where
        F: FnOnce(&E::Columns) -> Expr<U>,
    {
        let argument = selector(&E::columns_at(None)).into_node();
        Expr::new(Node::Aggregate(function, Some(Box::new(argument))))
    }

    /// The number of rows in the group, with `COUNT(*)`.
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
    /// let sql = query!(User::query().group_by(|u| u.age).select(|g| (g.key(), g.count()))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", COUNT(*) FROM "users" GROUP BY "age""#);
    /// ```
    pub fn count(&self) -> Expr<usize> {
        Expr::new(Node::Aggregate(AggregateFunction::Count, None))
    }

    /// The number of rows in the group as an `i64`. Same SQL as [`count`](Self::count).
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
    /// let counts: Queryable<User, (i32, i64)> = query!(User::query().group_by(|u| u.age).select(|g| (g.key(), g.long_count())));
    /// assert_eq!(counts.to_sql(&Postgres).sql, r#"SELECT "age", COUNT(*) FROM "users" GROUP BY "age""#);
    /// ```
    pub fn long_count(&self) -> Expr<i64> {
        Expr::new(Node::Aggregate(AggregateFunction::Count, None))
    }

    /// The sum of `selector` over the group's rows.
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
    /// let sql = query!(Order::query().group_by(|o| o.user_id).select(|g| (g.key(), g.sum(|o| o.total)))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "user_id", SUM("total") FROM "orders" GROUP BY "user_id""#);
    /// ```
    pub fn sum<T, F>(&self, selector: F) -> Expr<T>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        Self::aggregate(AggregateFunction::Sum, selector)
    }

    /// The smallest value of `selector` in the group.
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
    /// let sql = query!(User::query().group_by(|u| u.age).select(|g| (g.key(), g.min(|u| u.name)))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", MIN("name") FROM "users" GROUP BY "age""#);
    /// ```
    pub fn min<T, F>(&self, selector: F) -> Expr<T>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        Self::aggregate(AggregateFunction::Min, selector)
    }

    /// The largest value of `selector` in the group.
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
    /// let sql = query!(Order::query().group_by(|o| o.user_id).select(|g| (g.key(), g.max(|o| o.total)))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "user_id", MAX("total") FROM "orders" GROUP BY "user_id""#);
    /// ```
    pub fn max<T, F>(&self, selector: F) -> Expr<T>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        Self::aggregate(AggregateFunction::Max, selector)
    }

    /// The mean of `selector` over the group's rows.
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
    /// let sql = query!(Order::query().group_by(|o| o.user_id).select(|g| (g.key(), g.average(|o| o.total)))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "user_id", CAST(AVG("total") AS DOUBLE PRECISION) FROM "orders" GROUP BY "user_id""#);
    /// ```
    pub fn average<T, F>(&self, selector: F) -> Expr<f64>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        Self::aggregate(AggregateFunction::Average, selector)
    }

    /// The texts of `selector` over the group in one, with `separator` between them, like
    /// `string.Join(", ", g.Select(u => u.Name))`. The database chooses their order.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Postgres, Queryable, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// let sql = query!(User::query().group_by(|u| u.age).select(|g| (g.key(), g.join_text(|u| u.name, ", ")))).to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "age", STRING_AGG("name", $1) FROM "users" GROUP BY "age""#);
    /// ```
    pub fn join_text<F>(&self, selector: F, separator: &str) -> Expr<String>
    where
        F: FnOnce(&E::Columns) -> Expr<String>,
    {
        let text = selector(&E::columns_at(None)).into_node();
        let parts = Node::Function(Function::Separated, vec![text, Node::Value(Value::Text(separator.to_owned()))]);
        Expr::new(Node::Aggregate(AggregateFunction::Join, Some(Box::new(parts))))
    }
}

