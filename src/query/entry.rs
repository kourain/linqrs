//! Navigations that are loaded into an entity that the program has already, like
//! `Entry(blog).Collection(b => b.Posts).Load()` of Entity Framework.

// Only a context needs to know what a navigation has already.
#![cfg_attr(not(feature = "dbctx"), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use super::include::{Loader, Step, distinct, in_context, key_of};
use super::navigation::{CollectionNavigation, Link, Loaded, Memory, ReferenceNavigation, Related, RelatedVisitor, RowKey, Rows, is_blank, is_unnumbered};
use super::value::{ValueKey, is_empty};
use super::{AsyncExecutor, Entity, EntityValues, Executor, Node, QueryError, Queryable, Unordered, Value, semantics, sql};

impl<E: Entity, S: Clone> Queryable<E, E, Unordered, S> {
    /// An entity that you have, to load one of its navigations now that no query has included, like
    /// `Entry(blog)` of a `DbSet`. [`collection`](EntityEntry::collection) chooses a list of it, and
    /// [`reference`](EntityEntry::reference) one related entity.
    ///
    /// ```ignore
    /// let mut blog = db.blog.find(1).execute()?.unwrap();
    /// if blog.is_public {
    ///     db.blog.entry(&mut blog).collection(|b| b.posts).load()?;
    /// }
    /// ```
    pub fn entry<'e>(&self, entity: &'e mut E) -> EntityEntry<'e, E, S> {
        self.entries([entity])
    }

    /// The same for several entities. One query loads the navigation of all of them, where Entity
    /// Framework runs one for each `Load()`.
    ///
    /// ```ignore
    /// db.post.entries(&mut blog.posts).reference(|p| p.author).load()?;
    /// ```
    pub fn entries<'e>(&self, entities: impl IntoIterator<Item = &'e mut E>) -> EntityEntry<'e, E, S> {
        EntityEntry {
            entities: entities.into_iter().collect(),
            table: self.clone(),
        }
    }
}

/// An entity that you have, or several, from [`entry`](Queryable::entry) and
/// [`entries`](Queryable::entries), like an `EntityEntry`.
#[must_use = "it loads nothing until `load` runs"]
pub struct EntityEntry<'e, E, S = ()> {
    entities: Vec<&'e mut E>,
    table: Queryable<E, E, Unordered, S>,
}

impl<E, S> fmt::Debug for EntityEntry<'_, E, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntityEntry").field("table", &self.table).field("entities", &self.entities.len()).finish()
    }
}

impl<'e, E: Entity, S: Clone> EntityEntry<'e, E, S> {
    /// Chooses a list of the entity, like `Collection(b => b.Posts)`. The closure may filter, order and
    /// page the related rows, as in an [`include`](Queryable::include), where Entity Framework loads with
    /// `Collection(b => b.Posts).Query().Where(...).Load()`.
    ///
    /// ```ignore
    /// db.blog.entry(&mut blog).collection(|b| b.posts).load()?;
    /// query!(db.blog.entry(&mut blog).collection(|b| b.posts.where_(|p| p.stars > 3))).load_async().await?;
    /// ```
    #[track_caller]
    pub fn collection<I, F>(self, navigation: F) -> NavigationEntry<'e, E, I::Entity, S>
    where
        I: CollectionNavigation,
        F: FnOnce(&E::Columns) -> I,
    {
        self.navigation(navigation(&E::columns()).into_related())
    }

    /// Chooses one related entity, like `Reference(p => p.Author)`. For a field without `Option`, which
    /// every query fills, this follows a foreign key that you have changed since.
    ///
    /// ```ignore
    /// db.post.entry(&mut post).reference(|p| p.author).load()?;
    /// ```
    #[track_caller]
    pub fn reference<I, F>(self, navigation: F) -> NavigationEntry<'e, E, I::Entity, S>
    where
        I: ReferenceNavigation,
        F: FnOnce(&E::Columns) -> I,
    {
        self.navigation(navigation(&E::columns()).into_query())
    }

    fn navigation<T: Entity>(self, related: Related) -> NavigationEntry<'e, E, T, S> {
        let Rows::Query { link, model } = related.rows else {
            unreachable!("only an include reads the rows of a navigation with those of its entity");
        };
        let is_whole = *model == *T::query().model();
        let table = self.table.model_ref();
        let mut model = in_context(&sql::context_of(table), *model);
        model.no_tracking = table.no_tracking;
        NavigationEntry {
            entities: self.entities,
            source: self.table.source().clone(),
            step: Step {
                parent: 0,
                navigation: related.navigation,
                rows: Rows::Query { link, model },
                columns: T::COLUMNS,
            },
            is_whole,
            _marker: PhantomData,
        }
    }
}

/// A navigation of an entity that you have, or of several, from [`collection`](EntityEntry::collection) and
/// [`reference`](EntityEntry::reference), like a `CollectionEntry` and a `ReferenceEntry`.
#[must_use = "it loads nothing until `load` runs"]
pub struct NavigationEntry<'e, E, T, S = ()> {
    entities: Vec<&'e mut E>,
    source: S,
    step: Step,
    /// Whether it reads all rows of the navigation, so that this is complete then.
    is_whole: bool,
    _marker: PhantomData<fn() -> T>,
}

impl<E, T, S> fmt::Debug for NavigationEntry<'_, E, T, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NavigationEntry").field("step", &self.step).field("entities", &self.entities.len()).finish_non_exhaustive()
    }
}

impl<E: EntityValues, T: Entity, S: Clone> NavigationEntry<'_, E, T, S> {
    /// A query of the related rows, like `Query()`: to count them, or to read some of them, without loading
    /// them into the entity.
    ///
    /// ```ignore
    /// let count = db.blog.entry(&mut blog).collection(|b| b.posts).query().count().execute()?;
    /// let best = query!(db.blog.entry(&mut blog).collection(|b| b.posts).query().where_(|p| p.stars > 3)).to_list()?;
    /// ```
    pub fn query(&self) -> Queryable<T, T, Unordered, S> {
        let Rows::Query { link, model } = &self.step.rows else {
            unreachable!("the navigation has a query of its own");
        };
        let keys: Vec<RowKey> = self.entities.iter().map(|entity| key_of(&entity.values(), 0, link.entity)).collect();
        let columns: Vec<Node> = link.related.iter().map(|&position| Node::column(T::COLUMNS[position])).collect();
        let mut model = (**model).clone();
        let condition = match link.between {
            Some(between) => between.contains(columns[0].clone(), sql::has_key(&[Node::column(between.own_column())], &distinct(&keys))),
            None => sql::has_key(&columns, &distinct(&keys)),
        };
        model.restrict(semantics::condition(&model.source, condition));
        Queryable::from_parts(model, self.source.clone())
    }
}

impl<E: EntityValues, T, S> NavigationEntry<'_, E, T, S> {
    /// Runs the query on `executor` and puts the related rows into the entity, as `load` does. No context
    /// knows then what is loaded already, so it always runs for a list.
    ///
    /// ```ignore
    /// Blog::query().entry(&mut blog).collection(|b| b.posts).load_on(&connection)?;
    /// ```
    pub fn load_on<X: Executor + ?Sized>(self, executor: &X) -> Result<(), QueryError> {
        let lookups = self.untracked();
        let loaded = read(&self.step, &lookups, executor)?;
        fill(self.entities, &self.step, loaded, lookups, &[], |_, _| ())
    }

    /// Runs the query on `executor` asynchronously, as [`load_on`](Self::load_on) does: a pool or a
    /// `SharedConnection`.
    ///
    /// ```ignore
    /// Blog::query().entry(&mut blog).collection(|b| b.posts).load_on_async(&pool).await?;
    /// ```
    pub async fn load_on_async<X: AsyncExecutor + Copy>(self, executor: X) -> Result<(), QueryError> {
        let lookups = self.untracked();
        let loaded = read_async(&self.step, &lookups, executor).await?;
        fill(self.entities, &self.step, loaded, lookups, &[], |_, _| ())
    }

    fn untracked(&self) -> Vec<Lookup> {
        self.entities.iter().map(|entity| Lookup::untracked(&**entity, self.step.navigation)).collect()
    }
}

fn read<X: Executor + ?Sized>(step: &Step, lookups: &[Lookup], executor: &X) -> Result<Loaded, QueryError> {
    let mut loader = Loader::of_entities(step, lookups.iter().map(Lookup::row_key).collect());
    while let Some(query) = loader.next_query(executor.dialect()) {
        loader.receive(executor.fetch(&query)?);
    }
    Ok(loader.loaded)
}

async fn read_async<X: AsyncExecutor + Copy>(step: &Step, lookups: &[Lookup], executor: X) -> Result<Loaded, QueryError> {
    let mut loader = Loader::of_entities(step, lookups.iter().map(Lookup::row_key).collect());
    while let Some(query) = loader.next_query(executor.dialect()) {
        loader.receive(executor.fetch(query).await?);
    }
    Ok(loader.loaded)
}

/// Puts the rows into the navigation at `position` of the `entities`, without those that are `leaving`, and calls
/// `done` for each entity that had some to look up.
/// The rows between the entities and those that were `loaded`, for a navigation with `link` over such a table.
fn rows_between(link: &Link, loaded: &Loaded) -> Option<Vec<Vec<Value>>> {
    let between = link.between?;
    Some(loaded.steps[1].rows.iter().map(|row| between.row_of(row, link.related[0])).collect())
}

fn fill<E: Entity>(entities: Vec<&mut E>, step: &Step, mut loaded: Loaded, mut lookups: Vec<Lookup>, leaving: &[bool], done: impl Fn(&E, Lookup)) -> Result<(), QueryError> {
    let position = step.navigation;
    let between = if let Rows::Query { link, .. } = &step.rows { rows_between(link, &loaded) } else { None };
    let values = between.as_ref().unwrap_or(&loaded.steps[1].rows);
    let rows = |(entity, lookup): (usize, &mut Lookup)| lookup.choose(loaded.related(1, entity), values, leaving);
    let rows: Vec<Vec<usize>> = lookups.iter_mut().enumerate().map(rows).collect();
    let step = &mut loaded.steps[1];
    step.uses = vec![0; step.rows.len()];
    rows.iter().flatten().for_each(|&row| step.uses[row] += 1);
    for ((entity, lookup), rows) in entities.into_iter().zip(lookups).zip(rows).filter(|((_, lookup), _)| lookup.key.is_some()) {
        if rows.is_empty() && lookup.held.link.required {
            return Err(QueryError::NoElements);
        }
        loaded.add_to(entity, position, rows)?;
        done(entity, lookup);
    }
    Ok(())
}

/// What `load` looks up for one entity.
#[doc(hidden)]
#[derive(Debug)]
pub struct Lookup {
    pub(crate) held: Held,
    /// The values by which the rows are found. `None` when there is nothing to load.
    pub(crate) key: Option<RowKey>,
    /// The keys of the entities that the program has taken out of the list. Their rows do not bring them back.
    pub(crate) taken: HashSet<RowKey>,
    /// The keys of those in the list for which there was a row.
    pub(crate) found: HashSet<RowKey>,
    /// What the context knows of the entity, when it tracks what is loaded.
    #[cfg(feature = "dbctx")]
    pub(crate) known: Option<super::loading::Known>,
}

impl Lookup {
    /// For an entity that no context tracks.
    pub(crate) fn untracked<E: EntityValues>(entity: &E, position: usize) -> Self {
        Self::of_unknown(entity, position, &mut AsTheyAre)
    }

    /// For one of which the context knows nothing.
    pub(crate) fn of_unknown<E: EntityValues>(entity: &E, position: usize, reader: &mut impl Reader) -> Self {
        let values = reader.read(entity);
        let held = Held::of(entity, position, reader);
        // As in Entity Framework, the foreign key counts when it is set.
        let key = held.key::<E>(&values, |_| held.has_foreign_key(&values));
        Lookup::new(held, key)
    }

    pub(crate) fn new(held: Held, key: Option<RowKey>) -> Self {
        Lookup {
            held,
            key,
            taken: HashSet::new(),
            found: HashSet::new(),
            #[cfg(feature = "dbctx")]
            known: None,
        }
    }

    /// The key for the loader, which looks up none with `NULL`.
    fn row_key(&self) -> RowKey {
        self.key.clone().unwrap_or_else(|| vec![ValueKey(Value::Null)])
    }

    /// Those of `rows` whose entities come into the navigation: neither those that are there, nor those that the
    /// program has taken out, nor those that are `leaving`.
    fn choose(&mut self, mut rows: Vec<usize>, values: &[Vec<Value>], leaving: &[bool]) -> Vec<usize> {
        // Two without a key can be alike.
        let mut there: HashMap<&RowKey, usize> = HashMap::new();
        for key in &self.held.keys {
            *there.entry(key).or_default() += 1;
        }
        rows.retain(|&row| {
            let key = key_of(&values[row], 0, &self.held.columns);
            match there.get_mut(&key).filter(|left| **left > 0) {
                Some(left) => {
                    *left -= 1;
                    self.found.insert(key);
                    false
                }
                None => !self.taken.contains(&key) && leaving.get(row) != Some(&true),
            }
        });
        rows
    }
}

/// Reads the values of an entity.
pub(crate) trait Reader {
    fn read<E: EntityValues>(&mut self, entity: &E) -> Vec<Value>;
}

struct AsTheyAre;

impl Reader for AsTheyAre {
    fn read<E: EntityValues>(&mut self, entity: &E) -> Vec<Value> {
        entity.values()
    }
}

/// What the program has in one navigation of an entity.
#[derive(Debug)]
pub(crate) struct Held {
    pub(crate) position: usize,
    pub(crate) link: Link,
    pub(crate) memory: Memory,
    /// The columns that tell its entities apart: their key, or all when they have none.
    pub(crate) columns: Vec<usize>,
    /// The values in these, of each entity.
    pub(crate) keys: Vec<RowKey>,
    /// The values of the first one to which a foreign key refers, when the navigation has one entity.
    pub(crate) referred: Option<RowKey>,
    /// Whether the database has yet to generate the key of one of them.
    has_new: bool,
}

impl Held {
    pub(crate) fn of<E: EntityValues>(entity: &E, position: usize, reader: &mut impl Reader) -> Self {
        let mut holding = Holding { position, reader, held: None };
        entity.visit_related(&mut holding);
        holding.held.expect("the entity has the navigation")
    }

    /// Whether an entity with `values` has the foreign key.
    pub(crate) fn has_foreign_key(&self, values: &[Value]) -> bool {
        self.link.entity.iter().any(|&column| !is_empty(&values[column]))
    }

    /// The values by which the rows are found, for an entity with `values`. `None` when there is nothing to look
    /// up: the entity to which it refers is there, or it refers to none, or no row can refer to it yet. When
    /// another one is there than the foreign key says, `counts` tells whether that counts.
    pub(crate) fn key<E: EntityValues>(&self, values: &[Value], counts: impl FnOnce(&RowKey) -> bool) -> Option<RowKey> {
        let key = key_of(values, 0, self.link.entity);
        let is_wanted = match self.keys.first().filter(|_| self.link.single) {
            None if self.link.on_dependent => key.iter().all(|value| value.0 != Value::Null),
            None => !is_unnumbered::<E>(values),
            Some(there) => self.link.on_dependent && !self.has_new && self.referred.as_ref() != Some(&key) && counts(there),
        };
        is_wanted.then_some(key)
    }
}

struct Holding<'r, R> {
    position: usize,
    reader: &'r mut R,
    held: Option<Held>,
}

impl<R: Reader> RelatedVisitor for Holding<'_, R> {
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>) {
        if position != self.position {
            return;
        }
        let columns = if T::KEY.is_empty() { (0..T::COLUMNS.len()).collect() } else { T::KEY.to_vec() };
        let mut held = Held {
            position,
            link,
            memory,
            columns,
            keys: Vec::new(),
            referred: None,
            has_new: false,
        };
        for entity in entities {
            let values = self.reader.read(entity);
            // One that only fills a field without `Option` is as good as none.
            if !(link.required && is_blank(entity, &values)) {
                held.has_new |= is_unnumbered::<T>(&values);
                if link.single && held.keys.is_empty() {
                    held.referred = Some(key_of(&values, 0, link.related));
                }
                held.keys.push(key_of(&values, 0, &held.columns));
            }
        }
        self.held = Some(held);
    }
}

#[cfg(feature = "dbctx")]
mod bound {
    use super::{Lookup, NavigationEntry, fill, read, read_async, rows_between};
    use crate::query::include::Step;
    use crate::query::navigation::{Link, Loaded, Rows};
    use crate::query::{AsyncExecutor, DataSource, EntityValues, Executor, QueryError};

    /// Whether the table was `as_no_tracking`.
    fn has_no_tracking(step: &Step) -> bool {
        matches!(&step.rows, Rows::Query { model, .. } if model.no_tracking)
    }

    impl<E: EntityValues, T, S: DataSource> NavigationEntry<'_, E, T, S> {
        fn lookups(&self) -> Vec<Lookup> {
            if has_no_tracking(&self.step) {
                return self.untracked();
            }
            self.entities.iter().map(|entity| self.source.look_up(&**entity, self.step.navigation, self.is_whole)).collect()
        }

        /// Puts what was `loaded` into the entities, and lets the context know.
        fn put(self, loaded: Loaded, lookups: Vec<Lookup>) -> Result<(), QueryError>
        where
            T: EntityValues,
        {
            let leaving = match &self.step.rows {
                Rows::Query { link: link @ Link { between: Some(between), .. }, model } if !model.no_tracking => self.source.leaving_between(between, &rows_between(link, &loaded).unwrap_or_default()),
                Rows::Query { link, model } if !link.on_dependent && !model.no_tracking => self.source.leaving::<T>(&loaded.steps[1].rows, link.related),
                _ => Vec::new(),
            };
            fill(self.entities, &self.step, loaded, lookups, &leaving, |entity, lookup| self.source.track_loaded(entity, lookup))
        }

        /// Whether `load` has nothing to do, like `IsLoaded`: the context knows that a query has filled the
        /// list, or the entity to which the foreign key refers is there. Of a list that no context tracks,
        /// nobody knows that.
        ///
        /// ```ignore
        /// assert!(db.blog.entry(&mut blog).collection(|b| b.posts).is_loaded());
        /// ```
        pub fn is_loaded(&self) -> bool {
            self.lookups().iter().all(|lookup| lookup.key.is_none())
        }
    }

    impl<E: EntityValues, T: EntityValues, S> NavigationEntry<'_, E, T, S>
    where
        S: DataSource,
        S::Target: Executor,
    {
        /// Loads the related rows into the entity, like `Load()`. From then on, the navigation is as if the
        /// query of the entity had included it: the context tracks the entities in it, and
        /// [`update`](crate::query::Queryable::update) deletes those that you take out of the list.
        ///
        /// ```ignore
        /// db.blog.entry(&mut blog).collection(|b| b.posts).load()?;
        /// blog.posts.remove(0);
        /// db.blog.update(&blog);
        /// db.save_changes()?;         // DELETE FROM "posts" WHERE "id" = ?
        /// ```
        ///
        /// - What is in a list stays there, with your changes, and the others come after it. Those that you
        ///   have taken out of a list that was loaded do not come back.
        /// - It runs no query for what is loaded: a list that a query has filled, or an entity to which the
        ///   foreign key refers. As in Entity Framework, a list of a filtered `include` counts as loaded, and
        ///   one that was only loaded with an operator in the closure does not. To load a list once more,
        ///   assign `Vec::new()` first.
        /// - When only the foreign key has changed, the entity to which that refers takes the place of the
        ///   other one. Without a row, an `Option` becomes `None`, and for any other field, `load` fails with
        ///   [`QueryError::NoElements`]. An entity that you have put there yourself stays.
        /// - An entity that the context does not track, such as one of an `as_no_tracking` query, gets entities
        ///   that are not tracked either. What a new entity gets only gives its key, until `add` or `update`
        ///   was given the new one.
        /// - A clone from before does not get the list. So the context deletes nothing when another list takes
        ///   the place of the loaded one, with none of its entities in it: this may be the clone.
        /// - An entity that waits to be deleted, or to go to another list, does not come into this one. Otherwise,
        ///   it finds what is saved, like any query.
        pub fn load(self) -> Result<(), QueryError> {
            let lookups = self.lookups();
            let loaded = read(&self.step, &lookups, self.source.target())?;
            self.put(loaded, lookups)
        }
    }

    impl<E: EntityValues, T: EntityValues, S> NavigationEntry<'_, E, T, S>
    where
        S: DataSource,
        for<'a> &'a S::Target: AsyncExecutor,
    {
        /// Loads the related rows into the entity asynchronously, like `LoadAsync()`. It does what
        /// [`load`](Self::load) does. Cancelled, it changes nothing.
        ///
        /// ```ignore
        /// db.blog.entry(&mut blog).collection(|b| b.posts).load_async().await?;
        /// ```
        pub async fn load_async(self) -> Result<(), QueryError> {
            let lookups = self.lookups();
            let loaded = read_async(&self.step, &lookups, self.source.target()).await?;
            self.put(loaded, lookups)
        }
    }
}
