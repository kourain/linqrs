//! Related entities loaded with the entities of a query, like `Include` and `ThenInclude` with
//! `AsSplitQuery()` in Entity Framework: one query reads the entities, and one more for each
//! navigation looks up the related rows of all of them by key.

use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use super::filters::{ContextFilters, Ignored};
use super::navigation::{Link, Loaded, LoadedStep, Related, RowKey, Rows};
use super::value::ValueKey;
use super::{
    AsyncExecutor, Dialect, Entity, Executor, Expr, FromRow, IncludedNavigation, Ordered, Projection, QueryError, QueryModel, Queryable, Scalar, SqlQuery, Statement, Translator,
    Unordered, Value, sql,
};

/// How many values the keys of one query have, to stay under the parameter limit of SQLite.
const KEYS_PER_QUERY: usize = 500;

/// The related entities that an include loads.
#[derive(Debug, Clone)]
pub(super) struct Step {
    /// The step of the entities that have the navigation: 0 for the entities of the query, which
    /// come before the steps of an [`Include`].
    pub(super) parent: usize,
    /// The position of the navigation in them.
    pub(super) navigation: usize,
    pub(super) rows: Rows,
    pub(super) columns: &'static [&'static str],
}

/// Gives the query of the rows of a navigation the filters that its table has in the `context`.
pub(super) fn in_context(context: &ContextFilters, mut model: QueryModel) -> Box<QueryModel> {
    model.filter_as(context);
    context.share_with(&mut model);
    Box::new(model)
}

/// Runs the queries of an include one after the other: `next_query` and `receive` take turns.
pub(super) struct Loader<'i> {
    /// The query of the entities, until it runs. `None` when the program has them.
    entities: Option<&'i QueryModel>,
    steps: &'i [Step],
    /// For the entities of each step, the step whose rows have their columns, and where these begin.
    places: Vec<(usize, usize)>,
    pub(super) loaded: Loaded,
    /// The step being read.
    step: usize,
    /// The keys of the step that are still to be looked up.
    pending: std::vec::IntoIter<Vec<Value>>,
    /// The comments of the query of the entities, which those of the related rows have too.
    tags: Vec<&'i str>,
}

impl<'i> Loader<'i> {
    /// Loads the navigation of `step` for entities that the program has. Each finds its rows by one of the
    /// `keys`, and none by one with `NULL`.
    pub(super) fn of_entities(step: &'i Step, keys: Vec<RowKey>) -> Self {
        let mut loader = Self::new(None, std::slice::from_ref(step));
        loader.loaded.steps[1].parent_keys = keys;
        loader
    }

    fn new(entities: Option<&'i QueryModel>, steps: &'i [Step]) -> Self {
        let related = steps.iter().map(|step| LoadedStep {
            parent: Some((step.parent, step.navigation)),
            is_within: matches!(step.rows, Rows::Within(_)),
            ..LoadedStep::default()
        });
        let mut places = vec![(0, 0)];
        for (index, step) in (1..).zip(steps) {
            places.push(match step.rows {
                Rows::Query { .. } => (index, 0),
                Rows::Within(offset) => (places[step.parent].0, places[step.parent].1 + offset),
            });
        }
        Loader {
            entities,
            tags: entities.map(QueryModel::all_tags).unwrap_or_default(),
            steps,
            places,
            loaded: Loaded {
                steps: std::iter::once(LoadedStep::default()).chain(related).collect(),
            },
            step: 0,
            pending: Vec::new().into_iter(),
        }
    }

    /// The next query to run, or `None` when every row is there.
    pub(super) fn next_query<D: Dialect + ?Sized>(&mut self, dialect: &D) -> Option<SqlQuery> {
        if let Some(entities) = self.entities.take() {
            return Some(dialect.translate(Statement::Select(&entities.with_required())));
        }
        loop {
            if let Some(step) = self.step.checked_sub(1).map(|step| &self.steps[step])
                && let Rows::Query { link, model } = &step.rows
            {
                let count = (KEYS_PER_QUERY / link.related.len()).max(1);
                let keys: Vec<Vec<Value>> = self.pending.by_ref().take(count).collect();
                if !keys.is_empty() {
                    let query = sql::rows_of_keys(dialect, model, step.columns, link, &keys);
                    return Some(query.tagged(&self.tags));
                }
            }
            // The step is complete, and so are the rows that the next one relates to.
            self.step += 1;
            self.pending = distinct(&self.loaded.steps.get(self.step)?.parent_keys).into_iter();
        }
    }

    /// Takes the rows of the query that `next_query` returned.
    pub(super) fn receive(&mut self, rows: Vec<Vec<Value>>) {
        let link = self.step.checked_sub(1).and_then(|step| self.link(step));
        // The steps that find their rows by a key in these ones, and where the key's entity begins.
        let is_child = |step: &usize| self.places[self.steps[*step].parent].0 == self.step;
        let child = |step: usize| Some((step + 1, self.link(step)?, self.places[self.steps[step].parent].1));
        let children: Vec<(usize, Link, usize)> = (0..self.steps.len()).filter(is_child).filter_map(child).collect();
        for row in rows {
            let loaded = &mut self.loaded.steps[self.step];
            if let Some(link) = link {
                // A table between has the key of the other entity, which comes after the columns of the row.
                let key = match link.between {
                    Some(_) => key_of(&row, row.len().saturating_sub(1), &[0]),
                    None => key_of(&row, 0, link.related),
                };
                let group = loaded.groups.entry(key).or_default();
                if link.single && !group.is_empty() {
                    continue;
                }
                group.push(loaded.rows.len());
            }
            for (child, link, first) in &children {
                self.loaded.steps[*child].parent_keys.push(key_of(&row, *first, link.entity));
            }
            self.loaded.steps[self.step].rows.push(row);
        }
    }

    /// How the step at `index` of the include finds its rows, unless other ones have them.
    fn link(&self, index: usize) -> Option<Link> {
        match &self.steps[index].rows {
            Rows::Query { link, .. } => Some(*link),
            Rows::Within(_) => None,
        }
    }

    /// Reads the entities with the related ones.
    fn finish<E: Entity + FromRow>(mut self) -> Result<Vec<E>, QueryError> {
        let steps = &mut self.loaded.steps;
        steps[0].uses = vec![1; steps[0].rows.len()];
        for index in 1..steps.len() {
            let (before, rest) = steps.split_at_mut(index);
            let step = &mut rest[0];
            let parent = &before[self.steps[index - 1].parent];
            if step.is_within {
                step.uses = parent.uses.clone();
                continue;
            }
            step.uses = vec![0; step.rows.len()];
            for (key, count) in step.parent_keys.iter().zip(&parent.uses) {
                step.groups.get(key).into_iter().flatten().for_each(|row| step.uses[*row] += count);
            }
        }
        (0..self.loaded.steps[0].rows.len()).map(|row| self.loaded.read(0, row)).collect()
    }
}

/// The values of the columns at `positions` of the entity whose columns begin at `first`. A row that
/// lacks one fails when it is read.
pub(super) fn key_of(row: &[Value], first: usize, positions: &[usize]) -> RowKey {
    positions.iter().map(|&position| ValueKey(row.get(first + position).cloned().unwrap_or(Value::Null))).collect()
}

/// The keys to look up: each once, and none that is `NULL` in a column.
pub(super) fn distinct(keys: &[RowKey]) -> Vec<Vec<Value>> {
    let mut seen = HashSet::new();
    let known = keys.iter().filter(|key| key.iter().all(|value| value.0 != Value::Null));
    known.filter(|&key| seen.insert(key)).map(|key| key.iter().map(|value| value.0.clone()).collect()).collect()
}

/// A query of entities with their related entities, from `include`, like an `IIncludableQueryable`
/// with `AsSplitQuery()`: it returns the entities of type `E` with the navigations filled that it
/// includes. Filter, order and page the entities before or after `include`, and run it with
/// `to_list`, `first` and the other operators below.
///
/// `N` is the entity that the last `include` or `then_include` loads, for the next `then_include`.
///
/// ```ignore
/// let blogs: Vec<Blog> = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).where_(|b| b.id < 9)).to_list_async().await?;
/// println!("{}", blogs[0].posts[0].title);
/// ```
pub struct Include<E, N = (), O = Unordered, S = ()> {
    query: Queryable<E, E, O, S>,
    steps: Vec<Step>,
    /// The step of `N`.
    last: usize,
    _marker: PhantomData<fn() -> N>,
}

impl<E: Entity + FromRow, O, S: Clone> Queryable<E, E, O, S> {
    /// Loads a navigation of every entity too, like `Include(b => b.Posts)` with `AsSplitQuery()`:
    /// one query reads the entities, and another one the related rows of all of them. The field of
    /// the navigation says whether they are several: a `Vec<Post>` gets all of them, an
    /// `Option<Blog>` the one that there is. The navigations that no query includes stay empty, but
    /// one that is a `Blog` without `Option` is always there: every query of the entity joins it.
    ///
    /// The closure may filter, order and page the related rows, like a filtered include: `skip` and
    /// `take` count those of each entity on their own. Call `then_include` for a navigation of the
    /// related entities, and `include` again for another one of the entity itself.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts)).to_list()?;
    /// let blogs = query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 3).order_by_descending(|p| p.stars).take(5))).to_list()?;
    /// let posts = query!(db.post.include(|p| p.blog).include(|p| p.tags)).to_list()?;
    /// let blogs = query!(db.blog.include(|b| b.posts).then_include(|p| p.author)).to_list()?;
    /// ```
    #[track_caller]
    pub fn include<I, F>(&self, navigation: F) -> Include<E, I::Entity, O, S>
    where
        I: IncludedNavigation,
        F: FnOnce(&E::Columns) -> I,
    {
        Include::<E, (), O, S>::of(self.clone(), Vec::new()).include(navigation)
    }
}

impl<E, O, S> Include<E, (), O, S> {
    fn of(query: Queryable<E, E, O, S>, steps: Vec<Step>) -> Self {
        Include {
            query,
            steps,
            last: 0,
            _marker: PhantomData,
        }
    }
}

impl<E, N, O, S: Clone> Clone for Include<E, N, O, S> {
    fn clone(&self) -> Self {
        Include {
            query: self.query.clone(),
            steps: self.steps.clone(),
            last: self.last,
            _marker: PhantomData,
        }
    }
}

impl<E, N, O, S> fmt::Debug for Include<E, N, O, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Include").field("query", &self.query).field("steps", &self.steps).finish_non_exhaustive()
    }
}

impl<E, N, O, S> Include<E, N, O, S> {
    /// The source the include runs on: `()` for one that is not bound to a database.
    ///
    /// ```ignore
    /// let source = include.source();
    /// ```
    pub fn source(&self) -> &S {
        self.query.source()
    }
}

impl<E: Entity + FromRow, N, O, S: Clone> Include<E, N, O, S> {
    /// The include with another query of the entities.
    fn with<O2>(&self, query: Queryable<E, E, O2, S>) -> Include<E, (), O2, S> {
        Include::of(query, self.steps.clone())
    }

    /// Adds a navigation of the entities of the step `parent`.
    ///
    /// # Panics
    ///
    /// Panics when the navigation is there already with another condition, order or page.
    #[track_caller]
    fn add<T: Entity>(&self, parent: usize, related: Related) -> Include<E, T, O, S> {
        let context = sql::context_of(self.query.model_ref());
        let Related { navigation, rows } = related;
        let rows = match rows {
            Rows::Query { link, model } => Rows::Query { link, model: in_context(&context, *model) },
            within => within,
        };

        let mut steps = self.steps.clone();
        let known = steps.iter().position(|step| step.parent == parent && step.navigation == navigation);
        let last = match known {
            Some(index) => {
                if let (Rows::Query { model: known, .. }, Rows::Query { model, .. }) = (&mut steps[index].rows, rows) {
                    let whole = in_context(&context, T::query().model().clone());
                    if *known == whole {
                        *known = model;
                    } else {
                        assert!(
                            model == whole || model == *known,
                            "a navigation is included twice with different conditions, orders or pages: give them to one of the two, and leave the other as in `include(|b| b.posts)`"
                        );
                    }
                }
                index + 1
            }
            None => {
                steps.push(Step {
                    parent,
                    navigation,
                    rows,
                    columns: T::COLUMNS,
                });
                steps.len()
            }
        };
        Include {
            query: self.query.clone(),
            steps,
            last,
            _marker: PhantomData,
        }
    }

    /// Loads another navigation of every entity too, like a second `Include(b => b.Tags)`. See
    /// [`Queryable::include`].
    ///
    /// The same navigation may be included again, to call `then_include` for another navigation of
    /// the related entities. It is loaded once.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).include(|b| b.tags)).to_list()?;
    /// let blogs = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).include(|b| b.posts).then_include(|p| p.tags)).to_list()?;
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the same navigation is included twice with different conditions, orders or pages,
    /// as it fails in Entity Framework.
    #[track_caller]
    pub fn include<I, F>(&self, navigation: F) -> Include<E, I::Entity, O, S>
    where
        I: IncludedNavigation,
        F: FnOnce(&E::Columns) -> I,
    {
        self.add(0, navigation(&E::columns()).into_related())
    }

    /// Loads a navigation of the entities that the `include` or `then_include` before it loads, like
    /// `ThenInclude(p => p.Author)`.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).then_include(|p| p.comments).then_include(|c| c.author)).to_list()?;
    /// ```
    ///
    /// # Panics
    ///
    /// Panics as [`include`](Self::include) does.
    #[track_caller]
    pub fn then_include<I, F>(&self, navigation: F) -> Include<E, I::Entity, O, S>
    where
        N: Entity,
        I: IncludedNavigation,
        F: FnOnce(&N::Columns) -> I,
    {
        self.add(self.last, navigation(&N::columns()).into_related())
    }

    /// Keeps the entities that satisfy `predicate`, like `Where` after `Include`. To filter the
    /// related entities, call `where_` in the closure of `include`.
    ///
    /// ```ignore
    /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 7)).first_or_default_async().await?;
    /// ```
    #[track_caller]
    pub fn where_<F>(&self, predicate: F) -> Include<E, (), Unordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        self.with(self.query.where_(predicate))
    }

    /// Sorts the entities by `key_selector`, ascending, replacing any earlier ordering.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).order_by(|b| b.name)).to_list()?;
    /// ```
    #[track_caller]
    pub fn order_by<K, F>(&self, key_selector: F) -> Include<E, (), Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.with(self.query.order_by(key_selector))
    }

    /// Sorts the entities by `key_selector`, descending, replacing any earlier ordering.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).order_by_descending(|b| b.id)).to_list()?;
    /// ```
    #[track_caller]
    pub fn order_by_descending<K, F>(&self, key_selector: F) -> Include<E, (), Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.with(self.query.order_by_descending(key_selector))
    }

    /// Skips the first `count` entities.
    ///
    /// ```ignore
    /// let page = query!(db.blog.include(|b| b.posts).order_by(|b| b.id).skip(20).take(10)).to_list()?;
    /// ```
    pub fn skip(&self, count: u64) -> Include<E, (), Unordered, S> {
        self.with(self.query.skip(count))
    }

    /// Returns at most `count` entities, each with all its related ones.
    ///
    /// ```ignore
    /// let page = query!(db.blog.include(|b| b.posts).order_by(|b| b.id).take(10)).to_list()?;
    /// ```
    pub fn take(&self, count: u64) -> Include<E, (), Unordered, S> {
        self.with(self.query.take(count))
    }

    /// Returns `selector`'s columns instead of the entities. It loads no related entities, as
    /// `Select` ignores an `Include` in Entity Framework.
    ///
    /// ```ignore
    /// let names = query!(db.blog.include(|b| b.posts).select(|b| b.name)).to_list()?;
    /// ```
    #[track_caller]
    pub fn select<P, F>(&self, selector: F) -> Queryable<E, P::Output, O, S>
    where
        P: Projection,
        F: FnOnce(&E::Columns) -> P,
    {
        self.query.select(selector)
    }

    /// The number of entities, without loading any.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).where_(|b| b.id > 7));
    /// let (count, page) = (blogs.count().execute()?, blogs.take(10).to_list()?);
    /// ```
    pub fn count(&self) -> Scalar<usize, S> {
        self.query.count()
    }

    /// Whether there is an entity, without loading any.
    ///
    /// ```ignore
    /// let found = query!(db.blog.include(|b| b.posts).where_(|b| b.id > 7)).any().execute()?;
    /// ```
    pub fn any(&self) -> Scalar<bool, S> {
        self.query.any()
    }

    /// The first query, which reads the entities, like `ToQueryString()` of a split query. The
    /// queries of the related rows depend on the keys it returns.
    ///
    /// ```ignore
    /// let sql = include.to_sql(&Sqlite);
    /// ```
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.query.to_sql(dialect)
    }

    /// The same include, with a context leaving the entities it returns and their related entities
    /// untracked, like `AsNoTracking()`.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts)).as_no_tracking().to_list()?;
    /// ```
    pub fn as_no_tracking(&self) -> Self {
        Include {
            query: self.query.as_no_tracking(),
            ..self.clone()
        }
    }

    /// The same include with a comment before the SQL of its queries, like `TagWith`. See [`Queryable::tag_with`].
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts)).tag_with("Blogs of the start page").to_list()?;
    /// ```
    pub fn tag_with(&self, tag: impl Into<String>) -> Self {
        Include {
            query: self.query.tag_with(tag),
            ..self.clone()
        }
    }

    /// The same with the file and line of the call, like `TagWithCallSite`.
    #[track_caller]
    pub fn tag_with_call_site(&self) -> Self {
        Include {
            query: self.query.tag_with_call_site(),
            ..self.clone()
        }
    }

    /// The same include without the query filters of its tables, like `IgnoreQueryFilters()`: of the
    /// entities and of everything that it loads. See [`Queryable::ignore_query_filters`].
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts)).ignore_query_filters().to_list()?;
    /// ```
    pub fn ignore_query_filters(&self) -> Self {
        self.without_filters(&Ignored::All)
    }

    /// The same include without the query filters of these names, like `IgnoreQueryFilters(["..."])`.
    /// See [`Queryable::ignore_query_filters_named`].
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts));
    /// let with_deleted = blogs.ignore_query_filters_named(["SoftDeletion"]).to_list()?;
    /// ```
    pub fn ignore_query_filters_named<T: AsRef<str>>(&self, names: impl IntoIterator<Item = T>) -> Self {
        self.without_filters(&Ignored::named(names))
    }

    fn without_filters(&self, ignored: &Ignored) -> Self {
        let mut include = self.clone();
        include.query.model_mut().ignore_query_filters(ignored);
        for step in &mut include.steps {
            if let Rows::Query { model, .. } = &mut step.rows {
                model.ignore_query_filters(ignored);
            }
        }
        include
    }

    /// The entity that `scalar` reads, with its related entities.
    fn scalar<T>(&self, scalar: Scalar<T, S>, one: fn(Vec<E>) -> Result<T, QueryError>) -> IncludeScalar<T, E, S> {
        let query = Queryable::from_parts(scalar.model().clone(), scalar.source().clone());
        IncludeScalar { include: self.with(query), one }
    }

    /// The first entity with its related entities, like `First`. No entity is
    /// [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 1)).first().execute()?;
    /// ```
    pub fn first(&self) -> IncludeScalar<E, E, S> {
        self.scalar(self.query.first(), first)
    }

    /// The first entity with its related entities or `None`, like `FirstOrDefault`.
    ///
    /// ```ignore
    /// let found = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 9)).first_or_default().execute()?;
    /// ```
    pub fn first_or_default(&self) -> IncludeScalar<Option<E>, E, S> {
        self.scalar(self.query.first_or_default(), first_or_default)
    }

    /// The only entity with its related entities, like `Single`. No entity is
    /// [`QueryError::NoElements`] and a second one is [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Rust")).single().execute()?;
    /// ```
    pub fn single(&self) -> IncludeScalar<E, E, S> {
        self.scalar(self.query.single(), |rows| at_most_one(rows)?.ok_or(QueryError::NoElements))
    }

    /// The only entity with its related entities or `None`, like `SingleOrDefault`. A second
    /// one is [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let found = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Zig")).single_or_default().execute()?;
    /// ```
    pub fn single_or_default(&self) -> IncludeScalar<Option<E>, E, S> {
        self.scalar(self.query.single_or_default(), at_most_one)
    }

    /// Runs the queries on `executor` and returns every entity with its related entities.
    ///
    /// ```ignore
    /// let blogs = query!(Blog::query().include(|b| b.posts)).to_list_on(&connection)?;
    /// ```
    pub fn to_list_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<E>, QueryError> {
        let mut loader = Loader::new(Some(self.query.model_ref()), &self.steps);
        while let Some(query) = loader.next_query(executor.dialect()) {
            loader.receive(executor.fetch(&query)?);
        }
        loader.finish()
    }

    /// Runs the queries on `executor` asynchronously: a pool or a `SharedConnection`, since it
    /// is used several times.
    ///
    /// ```ignore
    /// let blogs = query!(Blog::query().include(|b| b.posts)).to_list_on_async(&pool).await?;
    /// ```
    pub async fn to_list_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<Vec<E>, QueryError> {
        let mut loader = Loader::new(Some(self.query.model_ref()), &self.steps);
        while let Some(query) = loader.next_query(executor.dialect()) {
            loader.receive(executor.fetch(query).await?);
        }
        loader.finish()
    }
}

impl<E: Entity + FromRow, N, S: Clone> Include<E, N, Ordered, S> {
    /// Sorts entities with equal keys by `key_selector`, ascending.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).order_by(|b| b.name).then_by(|b| b.id)).to_list()?;
    /// ```
    #[track_caller]
    pub fn then_by<K, F>(&self, key_selector: F) -> Include<E, (), Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.with(self.query.then_by(key_selector))
    }

    /// Sorts entities with equal keys by `key_selector`, descending.
    ///
    /// ```ignore
    /// let blogs = query!(db.blog.include(|b| b.posts).order_by(|b| b.name).then_by_descending(|b| b.id)).to_list()?;
    /// ```
    #[track_caller]
    pub fn then_by_descending<K, F>(&self, key_selector: F) -> Include<E, (), Ordered, S>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.with(self.query.then_by_descending(key_selector))
    }

    /// The last entity in the order of the query with its related entities, like `Last`. No entity is
    /// [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let newest = query!(db.blog.include(|b| b.posts).order_by(|b| b.id)).last().execute()?;
    /// ```
    pub fn last(&self) -> IncludeScalar<E, E, S> {
        self.scalar(self.query.last(), first)
    }

    /// The last entity in the order of the query with its related entities or `None`, like
    /// `LastOrDefault`.
    ///
    /// ```ignore
    /// let newest = query!(db.blog.include(|b| b.posts).order_by(|b| b.id)).last_or_default().execute()?;
    /// ```
    pub fn last_or_default(&self) -> IncludeScalar<Option<E>, E, S> {
        self.scalar(self.query.last_or_default(), first_or_default)
    }
}

fn first<E>(rows: Vec<E>) -> Result<E, QueryError> {
    rows.into_iter().next().ok_or(QueryError::NoElements)
}

fn first_or_default<E>(rows: Vec<E>) -> Result<Option<E>, QueryError> {
    Ok(rows.into_iter().next())
}

fn at_most_one<E>(rows: Vec<E>) -> Result<Option<E>, QueryError> {
    if rows.len() > 1 {
        return Err(QueryError::MoreThanOneElement);
    }
    Ok(rows.into_iter().next())
}

/// One entity with its related entities, from `first`, `single`, `last` and their `_or_default` forms
/// on an [`Include`]. Run it with `execute`, like a [`Scalar`].
pub struct IncludeScalar<T, E, S = ()> {
    include: Include<E, (), Unordered, S>,
    one: fn(Vec<E>) -> Result<T, QueryError>,
}

impl<T, E, S: Clone> Clone for IncludeScalar<T, E, S> {
    fn clone(&self) -> Self {
        IncludeScalar {
            include: self.include.clone(),
            one: self.one,
        }
    }
}

impl<T, E, S> fmt::Debug for IncludeScalar<T, E, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncludeScalar").field("include", &self.include).finish_non_exhaustive()
    }
}

impl<T, E: Entity + FromRow, S: Clone> IncludeScalar<T, E, S> {
    /// Runs the queries on `executor`.
    ///
    /// ```ignore
    /// let blog = query!(Blog::query().include(|b| b.posts)).first().execute_on(&connection)?;
    /// ```
    pub fn execute_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<T, QueryError> {
        (self.one)(self.include.to_list_on(executor)?)
    }

    /// Runs the queries on `executor` asynchronously: a pool or a `SharedConnection`.
    ///
    /// ```ignore
    /// let blog = query!(Blog::query().include(|b| b.posts)).first().execute_on_async(&pool).await?;
    /// ```
    pub async fn execute_on_async<X: AsyncExecutor + Copy>(&self, executor: X) -> Result<T, QueryError> {
        (self.one)(self.include.to_list_on_async(executor).await?)
    }
}

#[cfg(feature = "dbctx")]
mod bound {
    use std::future::Future;

    use super::{Include, IncludeScalar};
    use crate::query::dbctx::track;
    use crate::query::{AsyncExecutor, DataSource, Entity, Executor, FromRow, Ordered, QueryError};

    impl<E: Entity + FromRow, N, O, S> Include<E, N, O, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the queries on the source and returns every entity with its related entities,
        /// like `ToList()` of an `Include`.
        ///
        /// ```ignore
        /// let blogs: Vec<Blog> = query!(db.blog.include(|b| b.posts)).to_list()?;
        /// ```
        pub fn to_list(&self) -> Result<Vec<E>, QueryError> {
            let rows = self.to_list_on(self.source().target())?;
            track(self.query.model_ref(), self.source(), &rows);
            Ok(rows)
        }
    }

    impl<E: Entity + FromRow, N, O, S> Include<E, N, O, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the queries on the source asynchronously, like `ToListAsync()` of an
        /// `Include`.
        ///
        /// ```ignore
        /// let blogs: Vec<Blog> = query!(db.blog.include(|b| b.posts)).to_list_async().await?;
        /// ```
        pub fn to_list_async(&self) -> impl Future<Output = Result<Vec<E>, QueryError>> + use<E, N, O, S> {
            let include = self.clone();
            async move {
                let rows = include.to_list_on_async(include.source().target()).await?;
                track(include.query.model_ref(), include.source(), &rows);
                Ok(rows)
            }
        }

        /// The first entity with its related entities, like `FirstAsync`.
        ///
        /// ```ignore
        /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 1)).first_async().await?;
        /// ```
        pub fn first_async(&self) -> impl Future<Output = Result<E, QueryError>> + use<E, N, O, S> {
            self.first().execute_async()
        }

        /// The first entity with its related entities or `None`, like `FirstOrDefaultAsync`.
        ///
        /// ```ignore
        /// let found = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 9)).first_or_default_async().await?;
        /// ```
        pub fn first_or_default_async(&self) -> impl Future<Output = Result<Option<E>, QueryError>> + use<E, N, O, S> {
            self.first_or_default().execute_async()
        }

        /// The only entity with its related entities, like `SingleAsync`.
        ///
        /// ```ignore
        /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Rust")).single_async().await?;
        /// ```
        pub fn single_async(&self) -> impl Future<Output = Result<E, QueryError>> + use<E, N, O, S> {
            self.single().execute_async()
        }

        /// The only entity with its related entities or `None`, like `SingleOrDefaultAsync`.
        ///
        /// ```ignore
        /// let found = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Zig")).single_or_default_async().await?;
        /// ```
        pub fn single_or_default_async(&self) -> impl Future<Output = Result<Option<E>, QueryError>> + use<E, N, O, S> {
            self.single_or_default().execute_async()
        }

        /// The number of entities, without loading any, like `CountAsync`.
        ///
        /// ```ignore
        /// let count = query!(db.blog.include(|b| b.posts)).count_async().await?;
        /// ```
        pub fn count_async(&self) -> impl Future<Output = Result<usize, QueryError>> + use<E, N, O, S> {
            self.count().execute_async()
        }

        /// Whether there is an entity, without loading any, like `AnyAsync`.
        ///
        /// ```ignore
        /// let found = query!(db.blog.include(|b| b.posts)).any_async().await?;
        /// ```
        pub fn any_async(&self) -> impl Future<Output = Result<bool, QueryError>> + use<E, N, O, S> {
            self.any().execute_async()
        }
    }

    impl<E: Entity + FromRow, N, S> Include<E, N, Ordered, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// The last entity in the order of the query with its related entities, like `LastAsync`.
        ///
        /// ```ignore
        /// let newest = query!(db.blog.include(|b| b.posts).order_by(|b| b.id)).last_async().await?;
        /// ```
        pub fn last_async(&self) -> impl Future<Output = Result<E, QueryError>> + use<E, N, S> {
            self.last().execute_async()
        }

        /// The last entity in the order of the query with its related entities or `None`, like
        /// `LastOrDefaultAsync`.
        ///
        /// ```ignore
        /// let newest = query!(db.blog.include(|b| b.posts).order_by(|b| b.id)).last_or_default_async().await?;
        /// ```
        pub fn last_or_default_async(&self) -> impl Future<Output = Result<Option<E>, QueryError>> + use<E, N, S> {
            self.last_or_default().execute_async()
        }
    }

    impl<T, E: Entity + FromRow, S> IncludeScalar<T, E, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Runs the queries on the source.
        ///
        /// ```ignore
        /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 1)).first().execute()?;
        /// ```
        pub fn execute(&self) -> Result<T, QueryError> {
            (self.one)(self.include.to_list()?)
        }
    }

    impl<T, E: Entity + FromRow, S> IncludeScalar<T, E, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Runs the queries on the source asynchronously.
        ///
        /// ```ignore
        /// let blog = query!(db.blog.include(|b| b.posts).where_(|b| b.id == 1)).first().execute_async().await?;
        /// ```
        pub fn execute_async(&self) -> impl Future<Output = Result<T, QueryError>> + use<T, E, S> {
            let rows = self.include.to_list_async();
            let one = self.one;
            async move { one(rows.await?) }
        }
    }
}
