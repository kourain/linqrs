//! Related entities loaded with their parents, like `Include` with `AsSplitQuery()` in Entity
//! Framework: the parents first, then the related rows of all of them in a second query.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use super::{AsyncExecutor, Dialect, Entity, Executor, Expr, FromRow, Node, QueryError, QueryModel, QueryOperand, Queryable, RowReader, SqlQuery, Statement, Translator, Unordered, Value};

/// How many keys one query of related rows looks up, to stay under the parameter limit of
/// SQLite.
const KEYS_PER_QUERY: usize = 500;

/// A key value that rows are grouped by. Floats compare by their bits, so that every value
/// hashes.
struct GroupKey(Value);

impl PartialEq for GroupKey {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Value::Float(left), Value::Float(right)) => left.to_bits() == right.to_bits(),
            (left, right) => left == right,
        }
    }
}

impl Eq for GroupKey {}

impl Hash for GroupKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            Value::Null => 0u8.hash(state),
            Value::Bool(flag) => (1u8, flag).hash(state),
            Value::Int(number) => (2u8, number).hash(state),
            Value::Float(number) => (3u8, number.to_bits()).hash(state),
            Value::Text(text) => (4u8, text).hash(state),
            Value::Blob(bytes) => (5u8, bytes).hash(state),
        }
    }
}

/// The parents read by an include, with their keys, and the distinct keys to look up.
type Parents<P> = (Vec<(P, Value)>, Vec<Value>);

/// The two queries of an include: the parents with their key, and the related rows, looked up
/// by their key in the parents' keys.
struct Plan {
    parents: QueryModel,
    parent_width: usize,
    children: QueryModel,
    child_key: Node,
    child_width: usize,
}

impl Plan {
    fn new<P: Entity + FromRow, C: Entity + FromRow>(parents: &QueryModel, parent_key: Node, children: QueryModel, child_key: Node) -> Self {
        let columns = |names: &'static [&'static str]| names.iter().map(|name| Node::Column { table: None, name }).collect::<Vec<_>>();
        let mut parents = parents.clone();
        let mut projection = columns(P::COLUMNS);
        projection.push(parent_key);
        parents.projection = Some(projection);
        Plan {
            parents,
            parent_width: P::WIDTH,
            children,
            child_key,
            child_width: C::WIDTH,
        }
    }

    fn parents_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        dialect.translate(Statement::Select(&self.parents))
    }

    /// The query of the related rows whose key is one of `keys`.
    fn children_sql<C: Entity, D: Dialect + ?Sized>(&self, dialect: &D, keys: &[Value]) -> SqlQuery {
        let condition = Node::In {
            target: Box::new(self.child_key.clone()),
            values: keys.to_vec(),
        };
        let mut model = Queryable::<C, C, Unordered, ()>::from_parts(self.children.clone(), ()).filtered(condition).model().clone();
        let mut projection: Vec<Node> = C::COLUMNS.iter().map(|name| Node::Column { table: None, name }).collect();
        projection.push(self.child_key.clone());
        model.projection = Some(projection);
        dialect.translate(Statement::Select(&model))
    }

    /// Reads the parents and their keys, and the distinct keys to look up.
    fn read_parents<P: FromRow>(&self, rows: Vec<Vec<Value>>) -> Result<Parents<P>, QueryError> {
        let mut parents = Vec::with_capacity(rows.len());
        let mut keys = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for mut row in rows {
            let key = row.pop().unwrap_or(Value::Null);
            row.truncate(self.parent_width);
            let parent = P::from_row(&mut RowReader::new(row))?;
            if key != Value::Null && seen.insert(GroupKey(key.clone())) {
                keys.push(key.clone());
            }
            parents.push((parent, key));
        }
        Ok((parents, keys))
    }

    /// Adds the related rows of one query to the groups of their keys, in their order. They
    /// stay values until `assemble`, which reads them for each parent with their key.
    fn read_children(&self, rows: Vec<Vec<Value>>, groups: &mut HashMap<GroupKey, Vec<Vec<Value>>>) {
        for mut row in rows {
            let key = row.pop().unwrap_or(Value::Null);
            row.truncate(self.child_width);
            groups.entry(GroupKey(key)).or_default().push(row);
        }
    }

    /// Gives every parent the related rows of its key. Parents that share a key, such as
    /// orders of one user, each read the rows, as Entity Framework fixes up every parent, so
    /// that entities need not be `Clone`.
    fn assemble<P, C: FromRow>(parents: Vec<(P, Value)>, mut groups: HashMap<GroupKey, Vec<Vec<Value>>>) -> Result<Vec<(P, Vec<C>)>, QueryError> {
        let mut uses: HashMap<GroupKey, usize> = HashMap::new();
        for (_, key) in &parents {
            *uses.entry(GroupKey(key.clone())).or_default() += 1;
        }
        parents
            .into_iter()
            .map(|(parent, key)| {
                let key = GroupKey(key);
                let remaining = uses.get_mut(&key).expect("every parent key was counted");
                *remaining -= 1;
                let rows = if *remaining == 0 { groups.remove(&key) } else { groups.get(&key).cloned() };
                let children = rows.unwrap_or_default().into_iter().map(|row| C::from_row(&mut RowReader::new(row))).collect::<Result<Vec<C>, _>>()?;
                Ok((parent, children))
            })
            .collect()
    }

    fn load<P: FromRow, C: Entity + FromRow, X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<(P, Vec<C>)>, QueryError> {
        let (parents, keys) = self.read_parents(executor.fetch(&self.parents_sql(executor.dialect()))?)?;
        let mut groups = HashMap::new();
        for keys in keys.chunks(KEYS_PER_QUERY) {
            let rows = executor.fetch(&self.children_sql::<C, _>(executor.dialect(), keys))?;
            self.read_children(rows, &mut groups);
        }
        Self::assemble(parents, groups)
    }

    async fn load_async<P: FromRow, C: Entity + FromRow, X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Vec<(P, Vec<C>)>, QueryError> {
        let query = self.parents_sql(executor.dialect());
        let (parents, keys) = self.read_parents(executor.fetch(query).await?)?;
        let mut groups = HashMap::new();
        for keys in keys.chunks(KEYS_PER_QUERY) {
            let query = self.children_sql::<C, _>(executor.dialect(), keys);
            self.read_children(executor.fetch(query).await?, &mut groups);
        }
        Self::assemble(parents, groups)
    }
}

/// Parents with their related rows, from `include_many`, like `Include` of a collection with
/// `AsSplitQuery()`. Run it with `to_list` and the other operators below.
pub struct IncludeMany<P, C, S = ()> {
    plan: Plan,
    source: S,
    _marker: PhantomData<fn() -> (P, C)>,
}

/// Parents with the related row their key refers to, from `include_one`, like `Include` of a
/// reference with `AsSplitQuery()`.
pub struct IncludeOne<P, C, S = ()> {
    plan: Plan,
    source: S,
    _marker: PhantomData<fn() -> (P, C)>,
}

impl<P: Entity + FromRow, O, S: Clone> Queryable<P, P, O, S> {
    /// Loads every parent of the query with the rows of `children` whose `child_key` equals
    /// its `parent_key`, like `Include(u => u.Orders)`. `children` may filter and order the
    /// related rows, like a filtered include. Two queries run: the parents, then the related
    /// rows of all of them.
    ///
    /// ```ignore
    /// let users: Vec<(User, Vec<Order>)> = query!(db.user.where_(|u| u.age >= 18).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list_async().await?;
    /// ```
    pub fn include_many<C, K, Q, PK, CK>(&self, children: Q, parent_key: PK, child_key: CK) -> IncludeMany<P, C, S>
    where
        C: Entity + FromRow,
        Q: QueryOperand<C, C>,
        PK: FnOnce(&P::Columns) -> Expr<K>,
        CK: FnOnce(&C::Columns) -> Expr<K>,
    {
        IncludeMany {
            plan: Plan::new::<P, C>(self.model(), parent_key(&P::columns()).into_node(), children.into_model(), child_key(&C::columns()).into_node()),
            source: self.source().clone(),
            _marker: PhantomData,
        }
    }

    /// Loads every parent of the query with the row of `related` whose `related_key` equals
    /// its `key`, or `None`, like `Include(o => o.User)`.
    ///
    /// ```ignore
    /// let orders: Vec<(Order, Option<User>)> = query!(db.order.include_one(&db.user, |o| o.user_id, |u| u.id)).to_list()?;
    /// ```
    pub fn include_one<C, K, Q, PK, CK>(&self, related: Q, key: PK, related_key: CK) -> IncludeOne<P, C, S>
    where
        C: Entity + FromRow,
        Q: QueryOperand<C, C>,
        PK: FnOnce(&P::Columns) -> Expr<K>,
        CK: FnOnce(&C::Columns) -> Expr<K>,
    {
        IncludeOne {
            plan: Plan::new::<P, C>(self.model(), key(&P::columns()).into_node(), related.into_model(), related_key(&C::columns()).into_node()),
            source: self.source().clone(),
            _marker: PhantomData,
        }
    }
}

impl<P, C, S> IncludeMany<P, C, S> {
    /// The source the include runs on: `()` for one that is not bound to a database.
    ///
    /// ```ignore
    /// let source = include.source();
    /// ```
    pub fn source(&self) -> &S {
        &self.source
    }
}

impl<P, C, S> IncludeOne<P, C, S> {
    /// The source the include runs on: `()` for one that is not bound to a database.
    ///
    /// ```ignore
    /// let source = include.source();
    /// ```
    pub fn source(&self) -> &S {
        &self.source
    }
}

fn first<P, C>(loaded: Vec<(P, Vec<C>)>) -> Vec<(P, Option<C>)> {
    loaded.into_iter().map(|(parent, related)| (parent, related.into_iter().next())).collect()
}

impl<P: FromRow, C: Entity + FromRow, S> IncludeMany<P, C, S> {
    /// The query of the parents, with their key as the last column.
    ///
    /// ```ignore
    /// let sql = include.parents_sql(&Sqlite);
    /// ```
    pub fn parents_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.plan.parents_sql(dialect)
    }

    /// Runs the two queries on `executor`.
    ///
    /// ```ignore
    /// let users = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on(&connection)?;
    /// ```
    pub fn to_list_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<(P, Vec<C>)>, QueryError> {
        self.plan.load(executor)
    }

    /// Runs the two queries on `executor` asynchronously: a pool or a `SharedConnection`.
    ///
    /// ```ignore
    /// let users = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on_async(&pool).await?;
    /// ```
    pub async fn to_list_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Vec<(P, Vec<C>)>, QueryError> {
        self.plan.load_async(executor).await
    }
}

impl<P: FromRow, C: Entity + FromRow, S> IncludeOne<P, C, S> {
    /// Runs the two queries on `executor`.
    ///
    /// ```ignore
    /// let orders = query!(Order::query().include_one(User::query(), |o| o.user_id, |u| u.id)).to_list_on(&connection)?;
    /// ```
    pub fn to_list_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<(P, Option<C>)>, QueryError> {
        self.plan.load(executor).map(first)
    }

    /// Runs the two queries on `executor` asynchronously: a pool or a `SharedConnection`.
    ///
    /// ```ignore
    /// let orders = query!(Order::query().include_one(User::query(), |o| o.user_id, |u| u.id)).to_list_on_async(&pool).await?;
    /// ```
    pub async fn to_list_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Vec<(P, Option<C>)>, QueryError> {
        self.plan.load_async(executor).await.map(first)
    }
}

#[cfg(feature = "dbctx")]
mod bound {
    use super::{IncludeMany, IncludeOne, Plan, first};
    use crate::query::{AsyncExecutor, DataSource, Entity, Executor, FromRow, QueryError};

    /// Records the parents and their related entities with the source, unless the include
    /// is `as_no_tracking`.
    fn track_loaded<P: FromRow, C: FromRow, S: DataSource>(plan: &Plan, source: &S, loaded: &[(P, Vec<C>)]) {
        if plan.parents.no_tracking {
            return;
        }
        let mut snapshots = Vec::new();
        for (parent, related) in loaded {
            parent.snapshots(&mut snapshots);
            related.iter().for_each(|row| row.snapshots(&mut snapshots));
        }
        if !snapshots.is_empty() {
            source.track(snapshots);
        }
    }

    impl<P: FromRow, C: Entity + FromRow, S> IncludeMany<P, C, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the two queries on the source, like `ToList()` of an `Include`.
        ///
        /// ```ignore
        /// let users = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).to_list()?;
        /// ```
        pub fn to_list(&self) -> Result<Vec<(P, Vec<C>)>, QueryError> {
            let loaded = self.plan.load(self.source.target())?;
            track_loaded(&self.plan, &self.source, &loaded);
            Ok(loaded)
        }
    }

    impl<P: FromRow, C: Entity + FromRow, S> IncludeMany<P, C, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the two queries on the source asynchronously, like `ToListAsync()` of an
        /// `Include`.
        ///
        /// ```ignore
        /// let users = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).to_list_async().await?;
        /// ```
        pub async fn to_list_async(&self) -> Result<Vec<(P, Vec<C>)>, QueryError> {
            let loaded = self.plan.load_async(self.source.target()).await?;
            track_loaded(&self.plan, &self.source, &loaded);
            Ok(loaded)
        }
    }

    impl<P: FromRow, C: Entity + FromRow, S> IncludeOne<P, C, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the two queries on the source.
        ///
        /// ```ignore
        /// let orders = query!(db.order.include_one(&db.user, |o| o.user_id, |u| u.id)).to_list()?;
        /// ```
        pub fn to_list(&self) -> Result<Vec<(P, Option<C>)>, QueryError> {
            let loaded = self.plan.load(self.source.target())?;
            track_loaded(&self.plan, &self.source, &loaded);
            Ok(first(loaded))
        }
    }

    impl<P: FromRow, C: Entity + FromRow, S> IncludeOne<P, C, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the two queries on the source asynchronously.
        ///
        /// ```ignore
        /// let orders = query!(db.order.include_one(&db.user, |o| o.user_id, |u| u.id)).to_list_async().await?;
        /// ```
        pub async fn to_list_async(&self) -> Result<Vec<(P, Option<C>)>, QueryError> {
            let loaded = self.plan.load_async(self.source.target()).await?;
            track_loaded(&self.plan, &self.source, &loaded);
            Ok(first(loaded))
        }
    }
}
