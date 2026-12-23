//! Related entities loaded with the entities of a query, like `Include` and `ThenInclude` with
//! `AsSplitQuery()` in Entity Framework: one query reads the entities, and one more for each
//! include looks up the related rows of all of them by key.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use super::filters::named;
use super::value::ValueKey;
use super::{AsyncExecutor, Dialect, Entity, Executor, Expr, FromRow, Node, QueryError, QueryModel, QueryOperand, Queryable, RowReader, Snapshot, SqlQuery, Statement, Translator, Value, sql};

/// How many keys one query looks up, to stay under the parameter limit of SQLite.
const KEYS_PER_QUERY: usize = 500;

/// The queries of an include: the entities first, then each relation after the entities it
/// belongs to.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Plan {
    steps: Vec<Step>,
}

#[derive(Debug, Clone)]
struct Step {
    model: QueryModel,
    columns: &'static [&'static str],
    /// How the rows relate to those of an earlier step: `None` for the first.
    link: Option<Link>,
}

#[derive(Debug, Clone)]
struct Link {
    /// The step with the entities the rows relate to.
    parent: usize,
    /// The key of those entities, from their columns.
    parent_key: Node,
    /// The key of the rows that equals it, from their columns.
    key: Node,
    /// Whether an entity has only the first row of its key, for `include_one`.
    single: bool,
}

impl Plan {
    fn of<E: Entity>(model: QueryModel) -> Self {
        Plan {
            steps: vec![Step {
                model,
                columns: E::COLUMNS,
                link: None,
            }],
        }
    }

    /// Adds the entities of `related` whose `key` equals the `parent_key` of the first step.
    /// Its steps stay together, as [`Included::read`] expects.
    fn relate(&self, related: Plan, parent_key: Node, key: Node, single: bool) -> Self {
        let mut plan = self.clone();
        let first = plan.steps.len();
        plan.steps.extend(related.steps.into_iter().map(|mut step| {
            if let Some(link) = &mut step.link {
                link.parent += first;
            }
            step
        }));
        plan.steps[first].link = Some(Link {
            parent: 0,
            parent_key,
            key,
            single,
        });
        plan
    }

    /// The columns to read in `step`: those of the entity, then its keys for the relations
    /// that belong to it, and last its own key.
    fn projection(&self, step: usize) -> Vec<Node> {
        let columns = self.steps[step].columns.iter().map(|name| Node::column(name));
        let keys = self.relations(step).map(|(_, link)| link.parent_key.clone());
        let own = self.steps[step].link.iter().map(|link| link.key.clone());
        columns.chain(keys).chain(own).collect()
    }

    /// The relations that belong to `parent`, with their steps.
    fn relations(&self, parent: usize) -> impl Iterator<Item = (usize, &Link)> {
        let links = self.steps.iter().enumerate().filter_map(|(step, found)| Some((step, found.link.as_ref()?)));
        links.filter(move |(_, link)| link.parent == parent)
    }

    fn entities_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        let mut model = self.steps[0].model.clone();
        model.projection = Some(self.projection(0));
        dialect.translate(Statement::Select(&model))
    }

    /// The query of the rows in `step` whose key is one of `keys`.
    fn related_sql<D: Dialect + ?Sized>(&self, dialect: &D, step: usize, keys: &[Value]) -> SqlQuery {
        let Step { model, link, .. } = &self.steps[step];
        let link = link.as_ref().expect("only the first step has no key");
        sql::rows_of_keys(dialect, model, &self.projection(step), &link.key, keys)
    }

    /// Whether a context tracks the entities: `as_no_tracking` on one of the queries holds for
    /// all of them.
    #[cfg(feature = "dbctx")]
    fn is_tracked(&self) -> bool {
        !self.steps.iter().any(|step| step.model.no_tracking)
    }

    fn load<X: Executor + ?Sized>(&self, executor: &X) -> Result<Loaded, QueryError> {
        let mut loader = Loader::new(self);
        while let Some(query) = loader.next_query(executor.dialect()) {
            loader.receive(executor.fetch(&query)?);
        }
        Ok(loader.finish())
    }

    async fn load_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Loaded, QueryError> {
        let mut loader = Loader::new(self);
        while let Some(query) = loader.next_query(executor.dialect()) {
            loader.receive(executor.fetch(query).await?);
        }
        Ok(loader.finish())
    }
}

/// The rows a [`Plan`] read, by step.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Loaded {
    steps: Vec<LoadedStep>,
}

#[derive(Debug, Default)]
struct LoadedStep {
    /// The columns of every row.
    rows: Vec<Vec<Value>>,
    /// How many entities are still to be read from each row: every order of a user reads the
    /// user of its own, so that entities need not be `Clone`.
    uses: Vec<usize>,
    /// The rows of each key.
    groups: HashMap<ValueKey, Vec<usize>>,
    /// The key of every row in the step the rows relate to.
    parent_keys: Vec<ValueKey>,
}

impl Loaded {
    /// The rows of `step` that relate to the row `parent` of the step they belong to.
    fn related(&self, step: usize, parent: usize) -> Vec<usize> {
        let step = &self.steps[step];
        step.groups.get(&step.parent_keys[parent]).cloned().unwrap_or_default()
    }

    /// The columns of a row for one more entity: the last one gets the values themselves.
    fn take(&mut self, step: usize, row: usize) -> Vec<Value> {
        let step = &mut self.steps[step];
        step.uses[row] -= 1;
        if step.uses[row] == 0 { std::mem::take(&mut step.rows[row]) } else { step.rows[row].clone() }
    }

    fn read_all<R: Included>(mut self) -> Result<Vec<R>, QueryError> {
        (0..self.steps[0].rows.len()).map(|row| R::read(&mut self, 0, row)).collect()
    }
}

/// Runs the queries of a plan one after the other: `next_query` and `receive` take turns.
struct Loader<'p> {
    plan: &'p Plan,
    loaded: Loaded,
    /// The step being read, or `None` before the first query.
    step: Option<usize>,
    /// The keys of the step that are still to be looked up.
    pending: std::vec::IntoIter<Value>,
}

impl<'p> Loader<'p> {
    fn new(plan: &'p Plan) -> Self {
        Loader {
            plan,
            loaded: Loaded {
                steps: plan.steps.iter().map(|_| LoadedStep::default()).collect(),
            },
            step: None,
            pending: Vec::new().into_iter(),
        }
    }

    /// The next query to run, or `None` when every row is there.
    fn next_query<D: Dialect + ?Sized>(&mut self, dialect: &D) -> Option<SqlQuery> {
        let Some(mut step) = self.step else {
            self.step = Some(0);
            return Some(self.plan.entities_sql(dialect));
        };
        loop {
            let keys: Vec<Value> = self.pending.by_ref().take(KEYS_PER_QUERY).collect();
            if !keys.is_empty() {
                return Some(self.plan.related_sql(dialect, step, &keys));
            }
            // The step is complete, and so are the rows that the next one relates to.
            step += 1;
            self.step = Some(step);
            self.pending = distinct(&self.loaded.steps.get(step)?.parent_keys).into_iter();
        }
    }

    /// Takes the rows of the query that `next_query` returned.
    fn receive(&mut self, rows: Vec<Vec<Value>>) {
        let step = self.step.expect("next_query returned a query");
        let Step { columns, link, .. } = &self.plan.steps[step];
        let relations: Vec<usize> = self.plan.relations(step).map(|(relation, _)| relation).collect();
        for mut row in rows {
            let mut keys = row.split_off(columns.len().min(row.len())).into_iter();
            let mut next_key = || ValueKey(keys.next().unwrap_or(Value::Null));
            let parent_keys: Vec<ValueKey> = relations.iter().map(|_| next_key()).collect();
            let loaded = &mut self.loaded.steps[step];
            if let Some(link) = link {
                let group = loaded.groups.entry(next_key()).or_default();
                if link.single && !group.is_empty() {
                    continue;
                }
                group.push(loaded.rows.len());
            }
            loaded.rows.push(row);
            for (relation, key) in relations.iter().zip(parent_keys) {
                self.loaded.steps[*relation].parent_keys.push(key);
            }
        }
    }

    fn finish(mut self) -> Loaded {
        for (index, step) in self.plan.steps.iter().enumerate() {
            let mut uses = vec![0; self.loaded.steps[index].rows.len()];
            match &step.link {
                None => uses.fill(1),
                Some(link) => {
                    let loaded = &self.loaded.steps[index];
                    for (key, count) in loaded.parent_keys.iter().zip(&self.loaded.steps[link.parent].uses) {
                        loaded.groups.get(key).into_iter().flatten().for_each(|row| uses[*row] += count);
                    }
                }
            }
            self.loaded.steps[index].uses = uses;
        }
        self.loaded
    }
}

/// The keys to look up: each once, and none for a row whose key is `NULL`.
fn distinct(keys: &[ValueKey]) -> Vec<Value> {
    let mut seen = HashSet::new();
    keys.iter().filter(|key| key.0 != Value::Null && seen.insert(*key)).map(|key| key.0.clone()).collect()
}

/// What an include returns for one entity: the entity, or a tuple of the entity and what each
/// include loads, such as `(User, Vec<Order>)`. An include of an include nests them, as in
/// `(User, Vec<(Order, Vec<Line>)>)`.
pub trait Included: Sized {
    /// The entity that the others relate to.
    type Entity: Entity;

    /// How many steps of a [`Plan`] it reads.
    #[doc(hidden)]
    const STEPS: usize;

    /// Reads the entity from a row of `step`, and its relations from the steps after it.
    #[doc(hidden)]
    fn read(loaded: &mut Loaded, step: usize, row: usize) -> Result<Self, QueryError>;

    /// Adds the values of every entity to `out`, for a context that tracks them.
    #[doc(hidden)]
    fn record(&self, out: &mut Vec<Snapshot>);
}

impl<E: Entity + FromRow> Included for E {
    type Entity = E;

    const STEPS: usize = 1;

    fn read(loaded: &mut Loaded, step: usize, row: usize) -> Result<Self, QueryError> {
        E::from_row(&mut RowReader::new(loaded.take(step, row)))
    }

    fn record(&self, out: &mut Vec<Snapshot>) {
        self.snapshots(out);
    }
}

/// What one include adds to an entity: a `Vec` from `include_many` or an `Option` from
/// `include_one`.
pub trait Relation: Sized {
    #[doc(hidden)]
    const STEPS: usize;

    /// Reads the rows of `step` that relate to the row `parent`.
    #[doc(hidden)]
    fn read(loaded: &mut Loaded, step: usize, parent: usize) -> Result<Self, QueryError>;

    #[doc(hidden)]
    fn record(&self, out: &mut Vec<Snapshot>);
}

impl<T: Included> Relation for Vec<T> {
    const STEPS: usize = T::STEPS;

    fn read(loaded: &mut Loaded, step: usize, parent: usize) -> Result<Self, QueryError> {
        loaded.related(step, parent).into_iter().map(|row| T::read(loaded, step, row)).collect()
    }

    fn record(&self, out: &mut Vec<Snapshot>) {
        self.iter().for_each(|related| related.record(out));
    }
}

impl<T: Included> Relation for Option<T> {
    const STEPS: usize = T::STEPS;

    fn read(loaded: &mut Loaded, step: usize, parent: usize) -> Result<Self, QueryError> {
        loaded.related(step, parent).first().map(|row| T::read(loaded, step, *row)).transpose()
    }

    fn record(&self, out: &mut Vec<Snapshot>) {
        self.iter().for_each(|related| related.record(out));
    }
}

/// An entity and its relations with one more relation, for an include after another one: the
/// tuple gets one more element.
pub trait AndIncluded<T> {
    /// The longer tuple.
    type Output;
}

macro_rules! impl_included {
    ($($relation:ident $index:tt),+) => {
        impl<P: Entity + FromRow, $($relation: Relation),+> Included for (P, $($relation),+) {
            type Entity = P;

            const STEPS: usize = 1 $(+ $relation::STEPS)+;

            fn read(loaded: &mut Loaded, step: usize, row: usize) -> Result<Self, QueryError> {
                let entity = P::from_row(&mut RowReader::new(loaded.take(step, row)))?;
                let mut next = step + 1;
                // The step of each relation comes after the steps of those before it.
                let mut steps = |count| {
                    let first = next;
                    next += count;
                    first
                };
                Ok((entity, $($relation::read(loaded, steps($relation::STEPS), row)?),+))
            }

            fn record(&self, out: &mut Vec<Snapshot>) {
                self.0.snapshots(out);
                $(self.$index.record(out);)+
            }
        }
    };
}

impl_included!(R1 1);
impl_included!(R1 1, R2 2);
impl_included!(R1 1, R2 2, R3 3);
impl_included!(R1 1, R2 2, R3 3, R4 4);
impl_included!(R1 1, R2 2, R3 3, R4 4, R5 5);
impl_included!(R1 1, R2 2, R3 3, R4 4, R5 5, R6 6);
impl_included!(R1 1, R2 2, R3 3, R4 4, R5 5, R6 6, R7 7);
impl_included!(R1 1, R2 2, R3 3, R4 4, R5 5, R6 6, R7 7, R8 8);

macro_rules! impl_and_included {
    ($($relation:ident),+) => {
        impl<P, $($relation,)+ T> AndIncluded<T> for (P, $($relation),+) {
            type Output = (P, $($relation,)+ T);
        }
    };
}

impl_and_included!(R1);
impl_and_included!(R1, R2);
impl_and_included!(R1, R2, R3);
impl_and_included!(R1, R2, R3, R4);
impl_and_included!(R1, R2, R3, R4, R5);
impl_and_included!(R1, R2, R3, R4, R5, R6);
impl_and_included!(R1, R2, R3, R4, R5, R6, R7);

/// The entities an include loads: a query of them, or an include of its own, like
/// `ThenInclude`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a query of entities that can be included",
    label = "expected a query of whole entities, or an include",
    note = "`include_many` and `include_one` load whole entities: leave out `select` and joins"
)]
pub trait Related {
    /// What it returns for one related entity.
    type Row: Included;

    #[doc(hidden)]
    fn into_plan(self) -> Plan;
}

impl<E: Entity + FromRow, O, S> Related for Queryable<E, E, O, S> {
    type Row = E;

    fn into_plan(self) -> Plan {
        Plan::of::<E>(self.into_model())
    }
}

impl<E: Entity + FromRow, O, S> Related for &Queryable<E, E, O, S> {
    type Row = E;

    fn into_plan(self) -> Plan {
        Plan::of::<E>(self.into_model())
    }
}

impl<R: Included, S> Related for Include<R, S> {
    type Row = R;

    fn into_plan(self) -> Plan {
        self.plan
    }
}

impl<R: Included, S> Related for &Include<R, S> {
    type Row = R;

    fn into_plan(self) -> Plan {
        self.plan.clone()
    }
}

/// The columns of the entity that `R` starts with, as a query closure receives them.
type ColumnsOf<R> = <<R as Included>::Entity as Entity>::Columns;

fn key_of<R: Included, K>(key: impl FnOnce(&ColumnsOf<R>) -> Expr<K>) -> Node {
    key(&<R::Entity as Entity>::columns()).into_node()
}

/// A query of entities with their related entities, from `include_many` and `include_one`,
/// like an `IQueryable` with `Include` and `AsSplitQuery()`. It returns rows of type `R`: a
/// tuple of the entity and what each include loads. Filter, order and page the entities before
/// the first include, and run it with `to_list`, `first` and the other operators below.
///
/// ```ignore
/// let include = query!(db.order.where_(|o| o.total > 5.0).include_one(&db.user, |o| o.user_id, |u| u.id));
/// let orders: Vec<(Order, Option<User>)> = include.to_list_async().await?;
/// ```
pub struct Include<R, S = ()> {
    plan: Plan,
    source: S,
    _marker: PhantomData<fn() -> R>,
}

impl<P: Entity + FromRow, O, S: Clone> Queryable<P, P, O, S> {
    /// Loads every entity of the query with the entities of `related` whose `related_key`
    /// equals its `key`, like `Include(u => u.Orders)` with `AsSplitQuery()`: one query reads
    /// the entities, and another one the related rows of all of them. They come back as
    /// `(User, Vec<Order>)`.
    ///
    /// `related` may filter, order and page the rows, like a filtered include: `skip` and `take`
    /// count the rows of each entity on their own. It may also be an include, like
    /// `ThenInclude`. Call `include_many` or `include_one` again for another relation of the same
    /// entity: the tuple gets one more element.
    ///
    /// ```ignore
    /// let users: Vec<(User, Vec<Order>)> = query!(db.user.include_many(db.order.order_by_descending(|o| o.total).take(3), |u| u.id, |o| o.user_id)).to_list()?;
    /// let users: Vec<(User, Vec<(Order, Vec<Line>)>)> =
    ///     query!(db.user.include_many(db.order.include_many(&db.line, |o| o.id, |l| l.order_id), |u| u.id, |o| o.user_id)).to_list()?;
    /// ```
    pub fn include_many<Q, K, PK, RK>(&self, related: Q, key: PK, related_key: RK) -> Include<(P, Vec<Q::Row>), S>
    where
        Q: Related,
        PK: FnOnce(&P::Columns) -> Expr<K>,
        RK: FnOnce(&ColumnsOf<Q::Row>) -> Expr<K>,
    {
        let plan = Plan::of::<P>(self.model().clone());
        Include::new(plan.relate(related.into_plan(), key(&P::columns()).into_node(), key_of::<Q::Row, K>(related_key), false), self.source().clone())
    }

    /// Loads every entity of the query with the first entity of `related` whose `related_key`
    /// equals its `key`, or `None`, like `Include(o => o.User)` with `AsSplitQuery()`. They come
    /// back as `(Order, Option<User>)`. Wrap the key in `Some` when the other one is nullable,
    /// as in `|e| e.manager_id, |m| Some(m.id)`.
    ///
    /// ```ignore
    /// let orders: Vec<(Order, Option<User>)> = query!(db.order.include_one(&db.user, |o| o.user_id, |u| u.id)).to_list()?;
    /// let orders: Vec<(Order, Option<User>, Vec<Line>)> =
    ///     query!(db.order.include_one(&db.user, |o| o.user_id, |u| u.id).include_many(&db.line, |o| o.id, |l| l.order_id)).to_list()?;
    /// ```
    pub fn include_one<Q, K, PK, RK>(&self, related: Q, key: PK, related_key: RK) -> Include<(P, Option<Q::Row>), S>
    where
        Q: Related,
        PK: FnOnce(&P::Columns) -> Expr<K>,
        RK: FnOnce(&ColumnsOf<Q::Row>) -> Expr<K>,
    {
        let plan = Plan::of::<P>(self.model().clone());
        Include::new(plan.relate(related.into_plan(), key(&P::columns()).into_node(), key_of::<Q::Row, K>(related_key), true), self.source().clone())
    }
}

impl<R, S> Include<R, S> {
    fn new(plan: Plan, source: S) -> Self {
        Include {
            plan,
            source,
            _marker: PhantomData,
        }
    }

    /// The source the include runs on: `()` for one that is not bound to a database.
    ///
    /// ```ignore
    /// let source = include.source();
    /// ```
    pub fn source(&self) -> &S {
        &self.source
    }

    /// The first query, which reads the entities and their keys, like `ToQueryString()` of a
    /// split query. The queries of the related rows depend on the keys it returns.
    ///
    /// ```ignore
    /// let sql = include.to_sql(&Sqlite);
    /// ```
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.plan.entities_sql(dialect)
    }
}

impl<R, S: Clone> Clone for Include<R, S> {
    fn clone(&self) -> Self {
        Self::new(self.plan.clone(), self.source.clone())
    }
}

impl<R, S> fmt::Debug for Include<R, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Include").field("plan", &self.plan).finish_non_exhaustive()
    }
}

impl<R: Included, S: Clone> Include<R, S> {
    /// Loads one more collection for every entity, like another `Include(b => b.Tags)`: the
    /// rows get one more element. See [`Queryable::include_many`].
    ///
    /// ```ignore
    /// let blogs: Vec<(Blog, Vec<Post>, Vec<Tag>)> =
    ///     query!(db.blog.include_many(&db.post, |b| b.id, |p| p.blog_id).include_many(&db.tag, |b| b.id, |t| t.blog_id)).to_list()?;
    /// ```
    pub fn include_many<Q, K, PK, RK>(&self, related: Q, key: PK, related_key: RK) -> Include<R::Output, S>
    where
        Q: Related,
        R: AndIncluded<Vec<Q::Row>>,
        PK: FnOnce(&ColumnsOf<R>) -> Expr<K>,
        RK: FnOnce(&ColumnsOf<Q::Row>) -> Expr<K>,
    {
        Include::new(self.plan.relate(related.into_plan(), key_of::<R, K>(key), key_of::<Q::Row, K>(related_key), false), self.source.clone())
    }

    /// Loads one more reference for every entity, like another `Include(p => p.Author)`: the
    /// rows get one more element. See [`Queryable::include_one`].
    ///
    /// ```ignore
    /// let posts: Vec<(Post, Option<Blog>, Option<Author>)> =
    ///     query!(db.post.include_one(&db.blog, |p| p.blog_id, |b| b.id).include_one(&db.author, |p| p.author_id, |a| a.id)).to_list()?;
    /// ```
    pub fn include_one<Q, K, PK, RK>(&self, related: Q, key: PK, related_key: RK) -> Include<R::Output, S>
    where
        Q: Related,
        R: AndIncluded<Option<Q::Row>>,
        PK: FnOnce(&ColumnsOf<R>) -> Expr<K>,
        RK: FnOnce(&ColumnsOf<Q::Row>) -> Expr<K>,
    {
        Include::new(self.plan.relate(related.into_plan(), key_of::<R, K>(key), key_of::<Q::Row, K>(related_key), true), self.source.clone())
    }

    /// The same include, with a context leaving the entities it returns untracked, like
    /// `AsNoTracking()`. On one of its queries, `as_no_tracking` does the same.
    ///
    /// ```ignore
    /// let users = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).as_no_tracking().to_list()?;
    /// ```
    pub fn as_no_tracking(&self) -> Self {
        let mut include = self.clone();
        include.plan.steps[0].model.no_tracking = true;
        include
    }

    /// The same include without the query filters of its tables, like `IgnoreQueryFilters()`: of the
    /// entities and of everything that is included so far. See [`Queryable::ignore_query_filters`].
    ///
    /// ```ignore
    /// let users = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).ignore_query_filters().to_list()?;
    /// ```
    pub fn ignore_query_filters(&self) -> Self {
        self.without_filters(&|_| true)
    }

    /// The same include without the query filters of these names, like `IgnoreQueryFilters(["..."])`.
    /// See [`Queryable::ignore_query_filters_named`].
    ///
    /// ```ignore
    /// let users = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id));
    /// let with_deleted = users.ignore_query_filters_named(["SoftDeletion"]).to_list()?;
    /// ```
    pub fn ignore_query_filters_named<N: AsRef<str>>(&self, names: impl IntoIterator<Item = N>) -> Self {
        self.without_filters(&named(names))
    }

    fn without_filters(&self, is_ignored: &dyn Fn(&str) -> bool) -> Self {
        let mut include = self.clone();
        include.plan.steps.iter_mut().for_each(|step| step.model.ignore_query_filters(is_ignored));
        include
    }

    /// The include with at most `count` entities, to be read as `one` says.
    fn scalar<T>(&self, count: u64, one: fn(Vec<R>) -> Result<T, QueryError>) -> IncludeScalar<T, R, S> {
        let mut include = self.clone();
        let model = &mut include.plan.steps[0].model;
        model.take = Some(model.take.map_or(count, |take| take.min(count)));
        IncludeScalar { include, one }
    }

    /// The first entity with its related entities, like `First`. No entity is
    /// [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let (user, orders) = query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).first().execute()?;
    /// ```
    pub fn first(&self) -> IncludeScalar<R, R, S> {
        self.scalar(1, |rows| rows.into_iter().next().ok_or(QueryError::NoElements))
    }

    /// The first entity with its related entities or `None`, like `FirstOrDefault`.
    ///
    /// ```ignore
    /// let found = query!(db.user.where_(|u| u.id == 9).include_many(&db.order, |u| u.id, |o| o.user_id)).first_or_default().execute()?;
    /// ```
    pub fn first_or_default(&self) -> IncludeScalar<Option<R>, R, S> {
        self.scalar(1, |rows| Ok(rows.into_iter().next()))
    }

    /// The only entity with its related entities, like `Single`. No entity is
    /// [`QueryError::NoElements`] and a second one is [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let (user, orders) = query!(db.user.where_(|u| u.name == "Eve").include_many(&db.order, |u| u.id, |o| o.user_id)).single().execute()?;
    /// ```
    pub fn single(&self) -> IncludeScalar<R, R, S> {
        self.scalar(2, |rows| at_most_one(rows)?.ok_or(QueryError::NoElements))
    }

    /// The only entity with its related entities or `None`, like `SingleOrDefault`. A second
    /// one is [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let found = query!(db.user.where_(|u| u.name == "Zoe").include_many(&db.order, |u| u.id, |o| o.user_id)).single_or_default().execute()?;
    /// ```
    pub fn single_or_default(&self) -> IncludeScalar<Option<R>, R, S> {
        self.scalar(2, at_most_one)
    }

    /// Runs the queries on `executor` and returns every entity with its related entities.
    ///
    /// ```ignore
    /// let users = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on(&connection)?;
    /// ```
    pub fn to_list_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<R>, QueryError> {
        self.plan.load(executor)?.read_all()
    }

    /// Runs the queries on `executor` asynchronously: a pool or a `SharedConnection`, since it
    /// is used several times.
    ///
    /// ```ignore
    /// let users = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on_async(&pool).await?;
    /// ```
    pub async fn to_list_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Vec<R>, QueryError> {
        self.plan.load_async(executor).await?.read_all()
    }
}

fn at_most_one<R>(rows: Vec<R>) -> Result<Option<R>, QueryError> {
    if rows.len() > 1 {
        return Err(QueryError::MoreThanOneElement);
    }
    Ok(rows.into_iter().next())
}

/// One entity with its related entities, from `first`, `single` and their `_or_default` forms
/// on an [`Include`]. Run it with `execute`, like a [`Scalar`](super::Scalar).
pub struct IncludeScalar<T, R, S = ()> {
    include: Include<R, S>,
    one: fn(Vec<R>) -> Result<T, QueryError>,
}

impl<T, R, S: Clone> Clone for IncludeScalar<T, R, S> {
    fn clone(&self) -> Self {
        IncludeScalar {
            include: self.include.clone(),
            one: self.one,
        }
    }
}

impl<T, R, S> fmt::Debug for IncludeScalar<T, R, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncludeScalar").field("include", &self.include).finish_non_exhaustive()
    }
}

impl<T, R: Included, S: Clone> IncludeScalar<T, R, S> {
    /// Runs the queries on `executor`.
    ///
    /// ```ignore
    /// let (user, orders) = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).first().execute_on(&connection)?;
    /// ```
    pub fn execute_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<T, QueryError> {
        (self.one)(self.include.to_list_on(executor)?)
    }

    /// Runs the queries on `executor` asynchronously: a pool or a `SharedConnection`.
    ///
    /// ```ignore
    /// let (user, orders) = query!(User::query().include_many(Order::query(), |u| u.id, |o| o.user_id)).first().execute_on_async(&pool).await?;
    /// ```
    pub async fn execute_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<T, QueryError> {
        (self.one)(self.include.to_list_on_async(executor).await?)
    }
}

#[cfg(feature = "dbctx")]
mod bound {
    use std::future::Future;

    use super::{Include, IncludeScalar, Included, Plan};
    use crate::query::{AsyncExecutor, DataSource, Executor, QueryError};

    /// Records the entities and their related entities with the source.
    fn track<R: Included, S: DataSource>(plan: &Plan, source: &S, rows: &[R]) {
        if !plan.is_tracked() {
            return;
        }
        let mut snapshots = Vec::new();
        rows.iter().for_each(|row| row.record(&mut snapshots));
        if !snapshots.is_empty() {
            source.track(snapshots);
        }
    }

    impl<R: Included, S> Include<R, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the queries on the source and returns every entity with its related entities,
        /// like `ToList()` of an `Include`.
        ///
        /// ```ignore
        /// let users: Vec<(User, Vec<Order>)> = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).to_list()?;
        /// ```
        pub fn to_list(&self) -> Result<Vec<R>, QueryError> {
            let rows = self.to_list_on(self.source.target())?;
            track(&self.plan, &self.source, &rows);
            Ok(rows)
        }
    }

    impl<R: Included, S> Include<R, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the queries on the source asynchronously, like `ToListAsync()` of an
        /// `Include`.
        ///
        /// ```ignore
        /// let users: Vec<(User, Vec<Order>)> = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).to_list_async().await?;
        /// ```
        pub fn to_list_async(&self) -> impl Future<Output = Result<Vec<R>, QueryError>> + use<R, S> {
            let include = self.clone();
            async move {
                let rows = include.to_list_on_async(include.source.target()).await?;
                track(&include.plan, &include.source, &rows);
                Ok(rows)
            }
        }

        /// The first entity with its related entities, like `FirstAsync`.
        ///
        /// ```ignore
        /// let (user, orders) = query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).first_async().await?;
        /// ```
        pub fn first_async(&self) -> impl Future<Output = Result<R, QueryError>> + use<R, S> {
            self.first().execute_async()
        }

        /// The first entity with its related entities or `None`, like `FirstOrDefaultAsync`.
        ///
        /// ```ignore
        /// let found = query!(db.user.where_(|u| u.id == 9).include_many(&db.order, |u| u.id, |o| o.user_id)).first_or_default_async().await?;
        /// ```
        pub fn first_or_default_async(&self) -> impl Future<Output = Result<Option<R>, QueryError>> + use<R, S> {
            self.first_or_default().execute_async()
        }

        /// The only entity with its related entities, like `SingleAsync`.
        ///
        /// ```ignore
        /// let (user, orders) = query!(db.user.where_(|u| u.name == "Eve").include_many(&db.order, |u| u.id, |o| o.user_id)).single_async().await?;
        /// ```
        pub fn single_async(&self) -> impl Future<Output = Result<R, QueryError>> + use<R, S> {
            self.single().execute_async()
        }

        /// The only entity with its related entities or `None`, like `SingleOrDefaultAsync`.
        ///
        /// ```ignore
        /// let found = query!(db.user.where_(|u| u.name == "Zoe").include_many(&db.order, |u| u.id, |o| o.user_id)).single_or_default_async().await?;
        /// ```
        pub fn single_or_default_async(&self) -> impl Future<Output = Result<Option<R>, QueryError>> + use<R, S> {
            self.single_or_default().execute_async()
        }
    }

    impl<T, R: Included, S> IncludeScalar<T, R, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the queries on the source.
        ///
        /// ```ignore
        /// let (user, orders) = query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).first().execute()?;
        /// ```
        pub fn execute(&self) -> Result<T, QueryError> {
            (self.one)(self.include.to_list()?)
        }
    }

    impl<T, R: Included, S> IncludeScalar<T, R, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the queries on the source asynchronously.
        ///
        /// ```ignore
        /// let (user, orders) = query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).first().execute_async().await?;
        /// ```
        pub fn execute_async(&self) -> impl Future<Output = Result<T, QueryError>> + use<T, R, S> {
            let rows = self.include.to_list_async();
            let one = self.one;
            async move { one(rows.await?) }
        }
    }
}
