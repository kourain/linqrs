//! Queries bound to a database, like the `DbSet<T>` properties of an Entity Framework
//! `DbContext`, with the `dbctx` feature.

use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use super::entity::assert_key;
use super::graph::{untracked_add, untracked_update};
use super::row::read_rows;
use super::{Migration, TableSchema};
use super::{Added, Assignments, AsyncExecutor, Change, EntityValues, Executor, Expr, FromRow, KeyValue, Lookup, Ordered, QueryError, QueryModel, QuerySource, Queryable, RawSql, Scalar, Snapshot, SqlQuery, SqlRow, SqlRows, SqlValue, Unordered, Updated, Value};

/// A query over the whole table of `E` that runs on `S`, like `DbSet<E>`. It is a
/// [`Queryable`], so every operator applies to it, and operators take `&self`, so a table
/// kept in a field can be queried many times.
///
/// ```ignore
/// use linqrs::query::{Table, sqlx::SqlitePool};
///
/// struct AppDb {
///     user: Table<User, SqlitePool>,
///     order: Table<Order, SqlitePool>,
/// }
///
/// let db = AppDb { user: Table::from_source(pool.clone()), order: Table::from_source(pool) };
/// let user = query!(db.user.where_(|m| m.id == 1)).first_async().await?;
/// let adults = query!(db.user.where_(|m| m.age >= 18).order_by(|m| m.name)).to_list_async().await?;
/// ```
pub type Table<E, S> = Queryable<E, E, Unordered, S>;

/// A value a query can be bound to: it gives access to the connection or pool that runs
/// the query. `Clone` copies the handle, not the database, since every operator copies the
/// source into the query it returns.
///
/// It is implemented for references, `Rc` and `Arc`, such as `&rusqlite::Connection` or
/// `Rc<rusqlite::Connection>`, and for `sqlx::SqlitePool`, which is a shared handle itself.
pub trait DataSource: Clone {
    /// The connection or pool that runs queries: an [`Executor`], or a type whose shared
    /// reference is an [`AsyncExecutor`].
    type Target: ?Sized;

    /// The database for which migrations of a context on this source are written.
    #[doc(hidden)]
    const DATABASE: super::Database = super::Database::Sqlite;

    /// The connection or pool.
    ///
    /// ```ignore
    /// let connection = rusqlite::Connection::open_in_memory()?;
    /// let source = &connection;
    /// assert!(std::ptr::eq(source.target(), &connection));
    /// ```
    fn target(&self) -> &Self::Target;

    /// Records the values of entities a query loaded, for a source that tracks them like a
    /// `DbContext`: a `SharedConnection`. Other sources track nothing.
    #[doc(hidden)]
    fn track(&self, snapshots: Vec<Snapshot>) {
        let _ = snapshots;
    }

    /// What `load` has to look up for the navigation at `position` of `entity`, as far as the source knows what is
    /// loaded and what the program has changed since. `is_whole` tells whether it loads all rows.
    #[doc(hidden)]
    fn look_up<E: EntityValues>(&self, entity: &E, position: usize, is_whole: bool) -> Lookup {
        let _ = is_whole;
        Lookup::untracked(entity, position)
    }

    /// Which of the `rows` that `load` has read leave the entity to which they refer with the foreign key in `columns`,
    /// once the source writes what the program has changed: it deletes them, or they come to another one.
    #[doc(hidden)]
    fn leaving<T: EntityValues>(&self, rows: &[Vec<Value>], columns: &[usize]) -> Vec<bool> {
        let _ = columns;
        vec![false; rows.len()]
    }

    /// The same for the rows of a table between two entities, which leave the one with the navigation.
    #[doc(hidden)]
    fn leaving_between(&self, between: &super::many_to_many::Between, rows: &[Vec<Value>]) -> Vec<bool> {
        let _ = between;
        vec![false; rows.len()]
    }

    /// Records what `load` has put into the navigation of `entity` for this `lookup`.
    #[doc(hidden)]
    fn track_loaded<E: EntityValues>(&self, entity: &E, lookup: Lookup) {
        let _ = (entity, lookup);
    }
}

/// Records the entities of `rows` with `source`, unless the query is `as_no_tracking`.
pub(crate) fn track<'a, R: FromRow + 'a, S: DataSource>(model: &QueryModel, source: &S, rows: impl IntoIterator<Item = &'a R>) {
    if model.no_tracking {
        return;
    }
    let mut snapshots = Vec::new();
    for row in rows {
        row.snapshots(&mut snapshots);
    }
    if !snapshots.is_empty() {
        source.track(snapshots);
    }
}

impl<T: ?Sized> DataSource for &T {
    type Target = T;

    fn target(&self) -> &T {
        self
    }
}

impl<T: ?Sized> DataSource for Rc<T> {
    type Target = T;

    fn target(&self) -> &T {
        self
    }
}

impl<T: ?Sized> DataSource for Arc<T> {
    type Target = T;

    fn target(&self) -> &T {
        self
    }
}

#[cfg(feature = "_async")]
impl<DB: sqlx::Database> DataSource for sqlx::Pool<DB> {
    type Target = Self;

    const DATABASE: super::Database = super::Database::named(DB::NAME);

    fn target(&self) -> &Self {
        self
    }
}

// Blocking

impl<E, R, O, S> Queryable<E, R, O, S>
where
    E: QuerySource,
    R: FromRow,
    S: DataSource,
    S::Target: Executor,
{
    /// Runs the query on its source and returns its rows, like `ToList`. For one value, call
    /// [`Scalar::execute`] on an operator such as `first()` or `count()`.
    ///
    /// ```ignore
    /// let connection = rusqlite::Connection::open("app.db")?;
    /// let users: Table<User, &Connection> = Table::from_source(&connection);
    /// let adults = query!(users.where_(|u| u.age >= 18)).to_list()?;
    /// let first = query!(users.order_by(|u| u.id)).first().execute()?;
    /// ```
    pub fn to_list(&self) -> Result<Vec<R>, QueryError> {
        let rows = self.to_list_on(self.source().target())?;
        track(self.model(), self.source(), &rows);
        Ok(rows)
    }

    /// Runs the query on its source and calls `each` with every row as it is read, without
    /// holding all of them, like `foreach` over `AsEnumerable()`. On a `SharedConnection`,
    /// other queries on the connection wait until it ends, so do not run one in `each`.
    ///
    /// ```ignore
    /// query!(users.order_by(|u| u.id)).for_each(|user| println!("{}", user.name))?;
    /// ```
    pub fn for_each(&self, mut each: impl FnMut(R)) -> Result<(), QueryError> {
        self.for_each_on(self.source().target(), |row| {
            track(self.model(), self.source(), [&row]);
            each(row);
        })
    }
}

impl<T: FromRow, S> Scalar<T, S>
where
    S: DataSource,
    S::Target: Executor,
{
    /// Runs the query on its source and returns its value. It fails as
    /// [`execute_on`](Self::execute_on) does.
    ///
    /// ```ignore
    /// let count = query!(users.where_(|u| u.age >= 18)).count().execute()?;
    /// ```
    pub fn execute(&self) -> Result<T, QueryError> {
        let value = self.execute_on(self.source().target())?;
        track(self.model(), self.source(), [&value]);
        Ok(value)
    }
}

// Async

impl<T: FromRow, S> Scalar<T, S>
where
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    /// Runs the query on its source asynchronously and returns its value. It fails as
    /// [`execute_on`](Self::execute_on) does.
    ///
    /// ```ignore
    /// let count = query!(db.user.where_(|u| u.age >= 18)).count().execute_async().await?;
    /// ```
    pub fn execute_async(&self) -> impl Future<Output = Result<T, QueryError>> + use<T, S> {
        let query = self.to_sql(AsyncExecutor::dialect(&self.source().target()));
        // The future owns a copy of the query and its source, so that it borrows nothing and
        // can be spawned.
        let scalar = self.clone();
        async move {
            let rows = scalar.source().target().fetch(query).await?;
            let value = scalar.decode(rows)?;
            track(scalar.model(), scalar.source(), [&value]);
            Ok(value)
        }
    }
}

impl<E, R, O, S> Queryable<E, R, O, S>
where
    E: QuerySource,
    R: FromRow,
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    /// Runs the query on its source asynchronously and returns its rows, like `ToListAsync`.
    ///
    /// ```ignore
    /// let adults = query!(db.user.where_(|u| u.age >= 18).order_by(|u| u.name)).to_list_async().await?;
    /// ```
    pub fn to_list_async(&self) -> impl Future<Output = Result<Vec<R>, QueryError>> + use<E, R, O, S> {
        let query = self.to_sql(AsyncExecutor::dialect(&self.source().target()));
        let source = self.source().clone();
        let no_tracking = self.model().no_tracking;
        async move {
            let rows: Vec<R> = read_rows(source.target().fetch(query).await?)?;
            if !no_tracking {
                let mut snapshots = Vec::new();
                rows.iter().for_each(|row| row.snapshots(&mut snapshots));
                source.track(snapshots);
            }
            Ok(rows)
        }
    }

    /// The first row, like `FirstAsync`. No row is [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let user = query!(db.user.where_(|m| m.id == 1)).first_async().await?;
    /// ```
    pub fn first_async(&self) -> impl Future<Output = Result<R, QueryError>> + use<E, R, O, S> {
        self.first().execute_async()
    }

    /// The first row or `None`, like `FirstOrDefaultAsync`.
    ///
    /// ```ignore
    /// let user: Option<User> = query!(db.user.where_(|m| m.id == 9)).first_or_default_async().await?;
    /// ```
    pub fn first_or_default_async(&self) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, O, S> {
        self.first_or_default().execute_async()
    }

    /// The only row, like `SingleAsync`. No row is [`QueryError::NoElements`] and a second
    /// row is [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let user = query!(db.user.where_(|m| m.email == "eve@example.com")).single_async().await?;
    /// ```
    pub fn single_async(&self) -> impl Future<Output = Result<R, QueryError>> + use<E, R, O, S> {
        self.single().execute_async()
    }

    /// The only row or `None`, like `SingleOrDefaultAsync`. A second row is
    /// [`QueryError::MoreThanOneElement`].
    ///
    /// ```ignore
    /// let user = query!(db.user.where_(|m| m.id == 9)).single_or_default_async().await?;
    /// ```
    pub fn single_or_default_async(&self) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, O, S> {
        self.single_or_default().execute_async()
    }

    /// The row at `index`, like `ElementAtAsync`. A missing row is [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let third = query!(db.user.order_by(|m| m.id)).element_at_async(2).await?;
    /// ```
    pub fn element_at_async(&self, index: u64) -> impl Future<Output = Result<R, QueryError>> + use<E, R, O, S> {
        self.element_at(index).execute_async()
    }

    /// The row at `index` or `None`, like `ElementAtOrDefaultAsync`.
    ///
    /// ```ignore
    /// let tenth = query!(db.user.order_by(|m| m.id)).element_at_or_default_async(9).await?;
    /// ```
    pub fn element_at_or_default_async(&self, index: u64) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, O, S> {
        self.element_at_or_default(index).execute_async()
    }

    /// The row with the smallest key, or `None`, like `MinByAsync`.
    ///
    /// ```ignore
    /// let youngest = query!(db.user.min_by_async(|m| m.age)).await?;
    /// ```
    pub fn min_by_async<K, F>(&self, key_selector: F) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, O, S, K, F>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.min_by(key_selector).execute_async()
    }

    /// The row with the largest key, or `None`, like `MaxByAsync`.
    ///
    /// ```ignore
    /// let oldest = query!(db.user.max_by_async(|m| m.age)).await?;
    /// ```
    pub fn max_by_async<K, F>(&self, key_selector: F) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, O, S, K, F>
    where
        F: FnOnce(&E::Columns) -> Expr<K>,
    {
        self.max_by(key_selector).execute_async()
    }

    /// The number of rows, like `CountAsync`.
    ///
    /// ```ignore
    /// let adults = query!(db.user.where_(|m| m.age >= 18)).count_async().await?;
    /// ```
    pub fn count_async(&self) -> impl Future<Output = Result<usize, QueryError>> + use<E, R, O, S> {
        self.count().execute_async()
    }

    /// The number of rows as an `i64`, like `LongCountAsync`.
    ///
    /// ```ignore
    /// let rows = db.user.long_count_async().await?;
    /// ```
    pub fn long_count_async(&self) -> impl Future<Output = Result<i64, QueryError>> + use<E, R, O, S> {
        self.long_count().execute_async()
    }

    /// Whether any row exists, like `AnyAsync`.
    ///
    /// ```ignore
    /// let has_seniors = query!(db.user.where_(|m| m.age > 60)).any_async().await?;
    /// ```
    pub fn any_async(&self) -> impl Future<Output = Result<bool, QueryError>> + use<E, R, O, S> {
        self.any().execute_async()
    }

    /// Whether every row satisfies `predicate`, like `AllAsync`.
    ///
    /// ```ignore
    /// let all_adults = query!(db.user.all_async(|m| m.age >= 18)).await?;
    /// ```
    pub fn all_async<F>(&self, predicate: F) -> impl Future<Output = Result<bool, QueryError>> + use<E, R, O, S, F>
    where
        F: FnOnce(&E::Columns) -> Expr<bool>,
    {
        self.all(predicate).execute_async()
    }

    /// Whether the query's only column contains `value`, like `ContainsAsync`.
    ///
    /// ```ignore
    /// let taken = query!(db.user.select(|m| m.name)).contains_async("Eve").await?;
    /// ```
    pub fn contains_async<V>(&self, value: &V) -> impl Future<Output = Result<bool, QueryError>> + use<E, R, O, S, V>
    where
        V: SqlValue<R> + ?Sized,
    {
        self.contains(value).execute_async()
    }

    /// The sum of `selector`, zero when there are no rows, like `SumAsync`.
    ///
    /// ```ignore
    /// let total = query!(db.order.sum_async(|o| o.total)).await?;
    /// ```
    pub fn sum_async<T, F>(&self, selector: F) -> impl Future<Output = Result<T, QueryError>> + use<E, R, O, S, T, F>
    where
        T: Default + SqlValue<T> + FromRow,
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        self.sum(selector).execute_async()
    }

    /// The smallest value of `selector`, `None` when there are no rows, like `MinAsync`.
    ///
    /// ```ignore
    /// let youngest = query!(db.user.min_async(|m| m.age)).await?;
    /// ```
    pub fn min_async<T, F>(&self, selector: F) -> impl Future<Output = Result<Option<T>, QueryError>> + use<E, R, O, S, T, F>
    where
        T: FromRow,
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        self.min(selector).execute_async()
    }

    /// The largest value of `selector`, `None` when there are no rows, like `MaxAsync`.
    ///
    /// ```ignore
    /// let oldest = query!(db.user.max_async(|m| m.age)).await?;
    /// ```
    pub fn max_async<T, F>(&self, selector: F) -> impl Future<Output = Result<Option<T>, QueryError>> + use<E, R, O, S, T, F>
    where
        T: FromRow,
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        self.max(selector).execute_async()
    }

    /// The mean of `selector`, `None` when there are no rows, like `AverageAsync`.
    ///
    /// ```ignore
    /// let mean_age = query!(db.user.average_async(|m| m.age)).await?;
    /// ```
    pub fn average_async<T, F>(&self, selector: F) -> impl Future<Output = Result<Option<f64>, QueryError>> + use<E, R, O, S, T, F>
    where
        F: FnOnce(&E::Columns) -> Expr<T>,
    {
        self.average(selector).execute_async()
    }
}

impl<E, R, S> Queryable<E, R, Ordered, S>
where
    E: QuerySource,
    R: FromRow,
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    /// The last row in the query's order, like `LastAsync`. No row is
    /// [`QueryError::NoElements`].
    ///
    /// ```ignore
    /// let oldest = query!(db.user.order_by(|m| m.age)).last_async().await?;
    /// ```
    pub fn last_async(&self) -> impl Future<Output = Result<R, QueryError>> + use<E, R, S> {
        self.last().execute_async()
    }

    /// The last row in the query's order or `None`, like `LastOrDefaultAsync`.
    ///
    /// ```ignore
    /// let newest = query!(db.user.order_by(|m| m.id)).last_or_default_async().await?;
    /// ```
    pub fn last_or_default_async(&self) -> impl Future<Output = Result<Option<R>, QueryError>> + use<E, R, S> {
        self.last_or_default().execute_async()
    }
}

// Changes

/// A source that queues changes for `save_changes`, such as a
/// [`SharedConnection`](super::SharedConnection).
pub trait ChangeQueue: DataSource {
    /// Queues `change` for the next `save_changes`.
    ///
    /// ```ignore
    /// conn.queue(Change::insert(&user));
    /// ```
    fn queue(&self, change: Change);

    /// Queues an insert of `entity` and of the entities in its navigations, or of the new ones among
    /// them for a source that tracks its entities.
    #[doc(hidden)]
    fn queue_insert<E: EntityValues>(&self, entity: &E) -> Added<E> {
        let (added, changes) = untracked_add(entity);
        changes.into_iter().for_each(|change| self.queue(change));
        added
    }

    /// Queues an update of the row of `entity` and of those of the entities that its navigations hold:
    /// every column, or only those that changed for a source that tracks its entities. The entities
    /// without a key are added.
    #[doc(hidden)]
    fn queue_update<E: EntityValues>(&self, entity: &E) -> Updated<E> {
        let (updated, changes) = untracked_update(entity);
        changes.into_iter().for_each(|change| self.queue(change));
        updated
    }

    /// Queues a delete of the row of `entity`.
    #[doc(hidden)]
    fn queue_remove<E: EntityValues>(&self, entity: &E) {
        self.queue(Change::delete(entity));
    }

    /// Drops the queued changes of the row of `entity` and what is known of it, for a source that
    /// tracks its entities.
    #[doc(hidden)]
    fn forget<E: EntityValues>(&self, entity: &E) {
        let _ = entity;
    }
}

impl<E, S> Queryable<E, E, Unordered, S>
where
    E: EntityValues,
    S: ChangeQueue,
{
    /// Queues an insert of `entity` for `save_changes`, like `DbSet.Add`. A generated key
    /// that is `0` is left out, so that the database chooses it, and the returned [`Added`]
    /// receives that key once `save_changes` commits. Its [`temporary_key`](Added::temporary_key)
    /// stands for it until then, for the foreign keys of other entities.
    ///
    /// As in Entity Framework, this adds the entities in its navigations too, and those in theirs.
    /// The foreign keys get the keys of the entities in the navigations, whatever they were before.
    /// An entity that the context knows is not added again: one that a query loaded, that is saved,
    /// or that waits to be saved. When the new entity refers to it, it only gives its key. In a list
    /// of the new entity, it refers to that one from then on, and is updated as by
    /// [`update`](Self::update).
    ///
    /// An entity that has the temporary key of one that waits to be added is the same one, so it
    /// takes its place, with all that was added with it.
    ///
    /// ```ignore
    /// let mut blog = Blog { id: 0, name: "Rust".into(), posts: vec![first, second] };
    /// let added = db.blog.add(&blog);         // the blog and its posts
    /// conn.save_changes_async().await?;
    /// added.assign_key(&mut blog);
    /// assert_eq!(blog.posts[0].blog_id, blog.id);
    /// ```
    pub fn add(&self, entity: &E) -> Added<E> {
        self.source().queue_insert(entity)
    }

    /// Queues an insert of every entity, like `DbSet.AddRange`, and returns their [`Added`]
    /// in order. It does what [`add`](Self::add) does for each.
    ///
    /// ```ignore
    /// let added = db.user.add_range(&new_users);
    /// ```
    pub fn add_range<'a>(&self, entities: impl IntoIterator<Item = &'a E>) -> Vec<Added<E>>
    where
        E: 'a,
    {
        entities.into_iter().map(|entity| self.add(entity)).collect()
    }

    /// Queues an update of the row with `entity`'s key, like `DbSet.Update` and the change
    /// tracker together. When the context tracks the entity, because a query loaded it or a
    /// save wrote it, only the columns that changed are written, the row is found by the key
    /// and concurrency tokens it was loaded with, and nothing is queued when nothing changed.
    /// Otherwise, as for a query with `as_no_tracking`, every column is written. It does not
    /// compile for an entity without a key. `save_changes` fails with
    /// [`QueryError::RowNotFound`] when no row has the key, or when a concurrency token or the
    /// row version changed meanwhile. The returned [`Updated`] receives the new row version.
    ///
    /// ```ignore
    /// let mut user = db.user.find(7).execute()?.unwrap();
    /// user.age += 1;
    /// db.user.update(&user);              // UPDATE "users" SET "age" = ? WHERE "id" = ?
    /// db.save_changes()?;
    /// ```
    ///
    /// Like `SaveChanges` with a tracked graph, it goes through the navigations of `entity`. It
    /// adds the new entities there, and updates those that the program has changed since the context
    /// last saw `entity`: when a query returned it, or `add` or `update` was given it. A copy that is
    /// older than a change of another one takes nothing back.
    ///
    /// ```ignore
    /// let mut blog = query!(db.blog.include(|b| b.posts)).first().execute()?;
    /// blog.posts.remove(1);
    /// blog.posts[0].title = "Changed".into();
    /// blog.posts.push(Post { id: 0, blog_id: 0, title: "New".into() });
    /// let updated = db.blog.update(&blog); // UPDATE "posts", INSERT INTO "posts", DELETE FROM "posts"
    /// db.save_changes()?;
    /// updated.assign_key(&mut blog);       // the id of the new post
    /// ```
    ///
    /// - An entity in a list or an `Option` that did not hold it before refers to `entity` from now
    ///   on. Beside a navigation such as `post.author`, the side that has changed counts: the
    ///   navigation, or the foreign key alone.
    /// - An entity that another one refers to, and that comes from elsewhere, only gives its key:
    ///   call `update` for its own changes.
    /// - An entity that is no longer in a list is deleted, or its foreign key becomes `NULL` when that
    ///   is an `Option`, unless another list has it by the save. The list must be one that a query
    ///   loaded with `include`, or that the context added with `entity`. An empty `Vec` without
    ///   memory, such as `Vec::new()`, and a `None` delete nothing: they may only not have been loaded.
    ///   Nothing can become of an entity whose key cannot be `NULL` and has `on_delete = Restrict` or
    ///   `NoAction`, so `save_changes` fails with [`QueryError::Severed`].
    /// - Called again before the save, it takes the place of the new entities that the last call
    ///   added. After the save, those need their keys, or `save_changes` fails with
    ///   [`QueryError::KeyNotAssigned`]: call [`assign_key`](Updated::assign_key).
    pub fn update(&self, entity: &E) -> Updated<E> {
        self.source().queue_update(entity)
    }

    /// Queues an update of every entity, like `DbSet.UpdateRange`, and returns their
    /// [`Updated`] in order.
    ///
    /// ```ignore
    /// db.user.update_range(&changed_users);
    /// ```
    pub fn update_range<'a>(&self, entities: impl IntoIterator<Item = &'a E>) -> Vec<Updated<E>>
    where
        E: 'a,
    {
        entities.into_iter().map(|entity| self.update(entity)).collect()
    }

    /// Queues a delete of the row with `entity`'s key, like `DbSet.Remove`. When the context
    /// tracks the entity, the row is found by the key and concurrency tokens it was loaded with.
    /// It does not compile for an entity without a key. `save_changes` fails with
    /// [`QueryError::RowNotFound`] when no row has the key, or when a concurrency token or the
    /// row version changed meanwhile.
    ///
    /// The new entities in its navigations are not added, unless another one refers to them, and
    /// neither is an entity that waits to be added with them.
    ///
    /// ```ignore
    /// db.user.remove(&user);
    /// ```
    pub fn remove(&self, entity: &E) {
        self.source().queue_remove(entity);
    }

    /// Queues a delete of every entity, like `DbSet.RemoveRange`.
    ///
    /// ```ignore
    /// db.user.remove_range(&old_users);
    /// ```
    pub fn remove_range<'a>(&self, entities: impl IntoIterator<Item = &'a E>)
    where
        E: 'a,
    {
        for entity in entities {
            self.remove(entity);
        }
    }

    /// Stops tracking `entity` and drops its changes that wait for `save_changes`, like
    /// `Entry(entity).State = EntityState.Detached`. The other entities keep theirs, except the new
    /// ones in its navigations to which no other one refers. `discard_changes` drops all.
    /// The entity is found by its key, or by its [`temporary_key`](Added::temporary_key) when the
    /// database has yet to generate that. It does not compile for an entity without a key.
    ///
    /// ```ignore
    /// db.user.update(&user);
    /// db.user.detach(&user);
    /// assert!(!db.source().has_changes());
    /// ```
    pub fn detach(&self, entity: &E) {
        const { assert_key::<E>() };
        self.source().forget(entity);
    }
}

impl<E, S> Queryable<E, E, Unordered, S>
where
    E: EntityValues + FromRow,
    S: BlockingContext,
{
    /// Loads `entity` again, like `Entry(entity).Reload()`, and returns whether its row exists.
    /// The entity becomes what the database has, and its changes that wait for `save_changes` are
    /// dropped. When the row does not exist, the entity stays as it is and the context stops
    /// tracking it, unless it waits to be added. An entity that was not tracked is tracked from
    /// now on. It does not compile for an entity without a key.
    ///
    /// ```ignore
    /// db.document.update(&document);
    /// if let Err(QueryError::RowNotFound { .. }) = db.save_changes() {
    ///     // Another user changed the document: start again from what it is now.
    ///     db.document.reload(&mut document)?;
    ///     document.title += " (final)";
    ///     db.document.update(&document);
    ///     db.save_changes()?;
    /// }
    /// ```
    pub fn reload(&self, entity: &mut E) -> Result<bool, QueryError> {
        const { assert_key::<E>() };
        self.source().reload_blocking(entity)
    }
}

impl<E, S> Queryable<E, E, Unordered, S>
where
    E: EntityValues + FromRow,
    S: AsyncContext,
{
    /// Loads `entity` again asynchronously, like `Entry(entity).ReloadAsync()`, and returns whether
    /// its row exists. It does what [`reload`](Self::reload) does. Cancelled, it changes nothing.
    ///
    /// ```ignore
    /// if !db.user.reload_async(&mut user).await? {
    ///     println!("{} is gone", user.name);
    /// }
    /// ```
    pub fn reload_async(&self, entity: &mut E) -> impl Future<Output = Result<bool, QueryError>> {
        const { assert_key::<E>() };
        self.source().reload_async(entity)
    }
}

// Bulk updates and deletes

impl<E, O, S> Queryable<E, E, O, S>
where
    E: EntityValues,
    S: DataSource,
    S::Target: Executor,
{
    /// Deletes the rows the query selects at once, without loading them, and returns how
    /// many it deleted, like `ExecuteDelete`. It runs at once, not at `save_changes`.
    ///
    /// ```ignore
    /// let deleted = query!(users.where_(|u| u.age < 18)).execute_delete()?;
    /// ```
    pub fn execute_delete(&self) -> Result<usize, QueryError> {
        self.execute_delete_on(self.source().target())
    }

    /// Sets columns of the rows the query selects at once, like `ExecuteUpdate`. It runs at
    /// once, not at `save_changes`.
    ///
    /// ```ignore
    /// let changed = query!(users.where_(|u| u.id == 2).execute_update(|u| u.age.set(u.age + 1)))?;
    /// ```
    pub fn execute_update<A, F>(&self, setters: F) -> Result<usize, QueryError>
    where
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        self.execute_update_on(self.source().target(), setters)
    }
}

impl<E, O, S> Queryable<E, E, O, S>
where
    E: EntityValues,
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    /// Deletes the rows the query selects asynchronously, like `ExecuteDeleteAsync`.
    ///
    /// ```ignore
    /// let deleted = query!(db.user.where_(|u| u.age < 18)).execute_delete_async().await?;
    /// ```
    pub fn execute_delete_async(&self) -> impl Future<Output = Result<usize, QueryError>> + use<E, O, S> {
        let query = self.to_delete_sql(AsyncExecutor::dialect(&self.source().target()));
        run_non_query(self.source().clone(), query)
    }

    /// Sets columns of the rows the query selects asynchronously, like
    /// `ExecuteUpdateAsync`.
    ///
    /// ```ignore
    /// let changed = query!(db.user.where_(|u| u.age >= 18).execute_update_async(|u| (u.age.set(u.age + 1), u.email.set(None)))).await?;
    /// ```
    pub fn execute_update_async<A, F>(&self, setters: F) -> impl Future<Output = Result<usize, QueryError>> + use<E, O, S, A, F>
    where
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        let query = self.update_query(AsyncExecutor::dialect(&self.source().target()), setters);
        let source = self.source().clone();
        async move { run_non_query(source, query?).await }
    }
}

/// Runs `query` on an owned source, so that the future borrows nothing.
pub(crate) async fn run_non_query<S>(source: S, query: SqlQuery) -> Result<usize, QueryError>
where
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    source.target().execute_non_query(query).await.map(super::execute::rows)
}

// Finding by key

impl<E, O, S> Queryable<E, E, O, S>
where
    E: EntityValues + FromRow,
    S: DataSource,
    for<'a> &'a S::Target: AsyncExecutor,
{
    /// The entity with `key`, or `None`, like `DbSet.FindAsync`. On a blocking source, run
    /// `find(key).execute()`.
    ///
    /// ```ignore
    /// let eve: Option<User> = db.user.find_async(5).await?;
    /// let theme = db.setting.find_async("theme").await?;
    /// ```
    pub fn find_async<K: KeyValue<E::Key>>(&self, key: K) -> impl Future<Output = Result<Option<E>, QueryError>> + use<E, O, S, K> {
        self.find(key).execute_async()
    }
}

// Contexts

/// What a context sets up when it is made, like the `OnModelCreating` that an Entity Framework
/// `DbContext` overrides: the query filters of its tables. The `new` of `#[derive(DbContext)]`
/// calls it for a context that implements it.
///
/// The filters keep the values they were given with, such as the tenant. Call it again after a value
/// changed: a filter takes the place of the one with its name.
///
/// A context with a type parameter implements it for every type, as in
/// `impl<S: DataSource> OnModelCreating for AppDb<S>`. Its `new` is the same for all of them, so it
/// does not call an implementation for one type only.
///
/// ```ignore
/// use linqrs::query::{DbContext, OnModelCreating, Table};
///
/// #[derive(DbContext)]
/// struct AppDb {
///     post: Table<Post, SqlitePool>,
///     comment: Table<Comment, SqlitePool>,
///     #[db_context(parameter)]
///     tenant: i64,
/// }
///
/// impl OnModelCreating for AppDb {
///     fn on_model_creating(&mut self) {
///         query!(self.post.has_query_filter("Tenant", |p| p.tenant_id == self.tenant));
///         query!(self.comment.has_query_filter("SoftDeletion", |c| !c.is_deleted));
///     }
/// }
///
/// let db = AppDb::new(pool, 7);
/// let posts = db.post.to_list_async().await?;                             // WHERE "tenant_id" = ?
/// let all = db.post.ignore_query_filters().to_list_async().await?;
/// ```
pub trait OnModelCreating {
    /// Sets up the tables of the context.
    fn on_model_creating(&mut self);
}

/// A database context: a struct of [`Table`]s on one source, like an Entity Framework
/// `DbContext` with its `DbSet` properties. `#[derive(DbContext)]` implements it, with a
/// `new(source)` that binds every table to the source.
///
/// On a [`SharedConnection`](super::SharedConnection), the context saves and starts
/// transactions itself, as `db.SaveChangesAsync()` and `db.Database.BeginTransactionAsync()`
/// do:
///
/// ```ignore
/// use linqrs::query::{DbContext, SharedConnection, Table};
///
/// #[derive(DbContext)]
/// struct AppDb {
///     user: Table<User, SharedConnection<SqliteConnection>>,
///     order: Table<Order, SharedConnection<SqliteConnection>>,
/// }
///
/// let db = AppDb::new(SharedConnection::acquire(&pool).await?);
/// db.user.add(&user);
/// db.save_changes_async().await?;
/// ```
pub trait DbContext {
    /// The source every table runs on.
    type Source: DataSource;

    /// The source every table runs on.
    ///
    /// ```ignore
    /// let pending = db.source().pending_changes();
    /// ```
    fn source(&self) -> &Self::Source;

    /// The tables that `ensure_created` creates, each after those that its foreign keys refer to.
    /// `#[derive(DbContext)]` lists the one of each `Table` field and those that their foreign keys
    /// reach, which belong to the model of Entity Framework too.
    ///
    /// ```ignore
    /// let names: Vec<&str> = AppDb::tables().iter().map(TableSchema::name).collect();
    /// ```
    fn tables() -> Vec<TableSchema>
    where
        Self: Sized,
    {
        Vec::new()
    }

    /// The tables that migrations leave alone, like `ExcludeFromMigrations()`: those that
    /// `#[db_context(exclude_from_migrations("audit"))]` on the context names. Name one that SQL of
    /// your own creates and that no entity has, too, since `add_migration` would drop it.
    ///
    /// ```ignore
    /// assert_eq!(AppDb::excluded_from_migrations(), ["audit"]);
    /// ```
    fn excluded_from_migrations() -> &'static [&'static str]
    where
        Self: Sized,
    {
        &[]
    }

    /// Whether the entities have changed since the last of `migrations`, like
    /// `Database.HasPendingModelChanges()`. It asks no database of yours: it runs the migrations in
    /// a new one in memory and compares its tables with those of the entities. A test with it finds
    /// a migration that was forgotten.
    ///
    /// It compares tables, columns with their types and `NULL`, keys, foreign keys and indexes. What
    /// an entity cannot say, such as a trigger, a `CHECK` or a default, is no change.
    ///
    /// ```ignore
    /// #[test]
    /// fn the_migrations_make_the_model() {
    ///     assert!(!AppDb::has_pending_model_changes(MIGRATIONS).unwrap());
    /// }
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn has_pending_model_changes(migrations: &[Migration]) -> Result<bool, QueryError>
    where
        Self: Sized,
    {
        Ok(!model::<Self>().pending(migrations)?.is_empty())
    }

    /// Writes a migration for what has changed in the entities since those in `folder`, like
    /// `dotnet ef migrations add`, and returns its path: an SQL file named after the time and the
    /// migration, such as `20240301120000_add_stars.sql`, to read, change and commit.
    /// [`migrations!`](macro@crate::migrations) puts the files of the folder into the program.
    /// `cargo linqrs migrations add` calls it.
    ///
    /// It guesses nothing that could lose data. A column that is gone while another one is new, a
    /// table or column that would be deleted, and a new column whose type has no value for the rows
    /// that exist are a [`QueryError::MigrationNotAdded`], which says what to tell the
    /// [`NewMigration`](super::NewMigration). The script has run on an empty database when it is
    /// written, but not on your rows.
    ///
    /// ```ignore
    /// AppDb::add_migration("migrations", "add_stars")?;
    /// AppDb::add_migration("migrations", NewMigration::new("shorter").rename("blogs.title", "name"))?;
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn add_migration(folder: impl AsRef<std::path::Path>, migration: impl Into<super::NewMigration>) -> Result<std::path::PathBuf, QueryError>
    where
        Self: Sized,
    {
        model::<Self>().add(folder.as_ref(), &migration.into(), false).map(|(path, _)| path)
    }

    /// Answers `cargo linqrs`, which starts the program to learn its entities, as `dotnet ef` does.
    /// Call it first in `main`: it returns at once when the program was started in another way, and
    /// ends the program after the answer. `folder` is the one of the migrations, beside
    /// `Cargo.toml`, and `open` makes the context for the commands that read the database.
    ///
    /// ```ignore
    /// fn main() -> Result<(), QueryError> {
    ///     let open = || Ok::<_, QueryError>(AppDb::new(SharedConnection::open("app.db")?));
    ///     AppDb::cargo_linqrs("migrations", open);
    ///     let db = open()?;
    /// #   Ok(())
    /// }
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn cargo_linqrs<E: std::fmt::Display>(folder: impl AsRef<std::path::Path>, open: impl FnOnce() -> Result<Self, E>)
    where
        Self: Sized,
        Self::Source: BlockingContext,
    {
        use super::scaffold::{Command, finish, read_migrations, updated};
        let folder = folder.as_ref();
        let Some(command) = Command::requested(std::any::type_name::<Self>()) else {
            return;
        };
        let text = |error: QueryError| error.to_string();
        finish(command.and_then(|command| match command {
            Command::Update { target, accepts_changes } => {
                let migrations = read_migrations(folder).map_err(text)?;
                let context = open().map_err(|error| error.to_string())?;
                let accepted = if accepts_changes { context.accept_changed_migrations(&migrations).map_err(text)? } else { Vec::new() };
                let ran = target.as_ref().map_or_else(|| context.migrate(&migrations), |target| context.migrate_to(&migrations, target)).map_err(text)?;
                updated(&migrations, &accepted, &ran, target.as_deref())
            }
            command => {
                let applied = command.reads_history().then(|| open().map_err(|error| error.to_string()).and_then(|context| context.applied_migrations().map_err(text)));
                command.answer(&model::<Self>(), folder, applied)
            }
        }))
    }

    /// The SQL that applies `migrations` and records them in the history, for a database that the program does not reach,
    /// like `IMigrator.GenerateScript()` and `dotnet ef migrations script`. It begins after the migration `from`, or at the
    /// first one without it, and ends with the migration `to`, or with the last one. When `to` comes before `from`, it takes
    /// the migrations between them back. The database has to be at `from`; see
    /// [`idempotent_migrations_script`](Self::idempotent_migrations_script) for others.
    ///
    /// ```ignore
    /// std::fs::write("release.sql", AppDb::migrations_script(MIGRATIONS, Some("20260301120000_add_stars"), None)?)?;
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn migrations_script(migrations: &[Migration], from: Option<&str>, to: Option<&str>) -> Result<String, QueryError>
    where
        Self: Sized,
    {
        Ok(super::scaffold::script(&super::scaffold::between(migrations, from, to)?, <Self::Source as DataSource>::DATABASE))
    }

    /// The same for databases of which it is not known which migrations they have, like `dotnet ef migrations script
    /// --idempotent`: each migration looks into the history first, so that the script can run again. SQLite has no SQL for
    /// that, as in Entity Framework, and it is an error there.
    ///
    /// ```ignore
    /// std::fs::write("release.sql", AppDb::idempotent_migrations_script(MIGRATIONS, None, None)?)?;
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn idempotent_migrations_script(migrations: &[Migration], from: Option<&str>, to: Option<&str>) -> Result<String, QueryError>
    where
        Self: Sized,
    {
        super::scaffold::idempotent_script(&super::scaffold::between(migrations, from, to)?, <Self::Source as DataSource>::DATABASE)
    }

    /// Answers `cargo linqrs` like [`cargo_linqrs`](Self::cargo_linqrs), for an async context.
    ///
    /// ```ignore
    /// #[tokio::main]
    /// async fn main() -> Result<(), QueryError> {
    ///     let open = async || Ok::<_, QueryError>(AppDb::new(SharedConnection::connect("sqlite:app.db").await?));
    ///     AppDb::cargo_linqrs_async("migrations", open).await;
    ///     let db = open().await?;
    /// #   Ok(())
    /// }
    /// ```
    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    fn cargo_linqrs_async<E: std::fmt::Display>(folder: impl AsRef<std::path::Path>, open: impl AsyncFnOnce() -> Result<Self, E>) -> impl Future<Output = ()>
    where
        Self: Sized,
        Self::Source: AsyncContext,
    {
        use super::scaffold::{Command, finish, read_migrations, updated};
        async move {
            let folder = folder.as_ref();
            let Some(command) = Command::requested(std::any::type_name::<Self>()) else {
                return;
            };
            let text = |error: QueryError| error.to_string();
            let answer = async {
                match command? {
                    Command::Update { target, accepts_changes } => {
                        let migrations = read_migrations(folder).map_err(text)?;
                        let context = open().await.map_err(|error| error.to_string())?;
                        let accepted = if accepts_changes { context.accept_changed_migrations_async(&migrations).await.map_err(text)? } else { Vec::new() };
                        let ran = match &target {
                            Some(target) => context.migrate_to_async(&migrations, target).await,
                            None => context.migrate_async(&migrations).await,
                        };
                        updated(&migrations, &accepted, &ran.map_err(text)?, target.as_deref())
                    }
                    command => {
                        let applied = if command.reads_history() {
                            Some(match open().await {
                                Ok(context) => context.applied_migrations_async().await.map_err(text),
                                Err(error) => Err(error.to_string()),
                            })
                        } else {
                            None
                        };
                        command.answer(&model::<Self>(), folder, applied)
                    }
                }
            };
            finish(answer.await)
        }
    }

    /// Creates the [`tables`](Self::tables) of the context that do not exist with their indexes and
    /// foreign keys, all or none, like `Database.EnsureCreated()`, and returns whether it created
    /// one. A table that exists stays as it is, also without the indexes that its entity declares.
    /// Use it for tests and prototypes; a database that changes over time needs `migrate`.
    ///
    /// Before the first table of a database, it turns on write-ahead logging, as Entity Framework
    /// does in a database that it creates, so that a writer and the readers do not wait for each
    /// other. It does not when a transaction is open, or when the connection uses a journal that
    /// is not SQLite's default: run `PRAGMA journal_mode = TRUNCATE` before, for a database on a
    /// network drive, where write-ahead logging does not work.
    ///
    /// ```ignore
    /// db.ensure_created()?;
    /// ```
    fn ensure_created(&self) -> Result<bool, QueryError>
    where
        Self: Sized,
        <Self::Source as DataSource>::Target: Executor,
    {
        let created = self.source().target().create_tables(&Self::tables())?;
        self.run_seeding()?;
        Ok(created)
    }

    /// Calls the function that `#[db_context(use_seeding(...))]` names.
    #[doc(hidden)]
    fn run_seeding(&self) -> Result<(), QueryError> {
        Ok(())
    }

    /// Calls the function that `#[db_context(use_async_seeding(...))]` names.
    #[doc(hidden)]
    fn run_async_seeding(&self) -> impl Future<Output = Result<(), QueryError>> {
        std::future::ready(Ok(()))
    }

    /// Empties the database, as `Database.EnsureDeleted()` deletes it: drops every table and
    /// view in one transaction, also those that the context does not have, and returns whether
    /// there was one. The history of the migrations goes too, so `migrate` starts again from the
    /// first one. The file stays, since the connection keeps it open.
    ///
    /// To drop only the tables of the context, run [`TableSchema::drop_sql`] for each of
    /// [`tables`](Self::tables), from the last one to the first.
    ///
    /// ```ignore
    /// db.ensure_deleted()?;
    /// db.migrate(MIGRATIONS)?;
    /// ```
    fn ensure_deleted(&self) -> Result<bool, QueryError>
    where
        Self: Sized,
        <Self::Source as DataSource>::Target: BlockingDatabase,
    {
        self.source().target().delete_blocking(&super::schema::schemas_of(&Self::tables()))
    }

    /// Creates the tables of the context that do not exist, asynchronously, like
    /// `Database.EnsureCreatedAsync()`, and does all that [`ensure_created`](Self::ensure_created)
    /// does. Cancelled, it creates nothing, or everything when it was committing.
    ///
    /// ```ignore
    /// db.ensure_created_async().await?;
    /// ```
    fn ensure_created_async(&self) -> impl Future<Output = Result<bool, QueryError>>
    where
        Self: Sized,
        for<'a> &'a <Self::Source as DataSource>::Target: AsyncExecutor,
    {
        async {
            let created = self.source().target().create_tables(Self::tables()).await?;
            self.run_async_seeding().await?;
            Ok(created)
        }
    }

    /// Empties the database asynchronously, like `Database.EnsureDeletedAsync()`. It drops what
    /// [`ensure_deleted`](Self::ensure_deleted) drops. Cancelled, it drops nothing, or
    /// everything when it was committing.
    ///
    /// ```ignore
    /// db.ensure_deleted_async().await?;
    /// db.migrate_async(MIGRATIONS).await?;
    /// ```
    fn ensure_deleted_async(&self) -> impl Future<Output = Result<bool, QueryError>>
    where
        Self: Sized,
        <Self::Source as DataSource>::Target: AsyncDatabase,
    {
        async { self.source().target().delete_async(&super::schema::schemas_of(&Self::tables())).await }
    }

    /// Applies the migrations that were not applied yet, like `Database.Migrate()`. See
    /// `SharedConnection::migrate`. It can run again: each migration is applied once, by its id, and one whose SQL was changed
    /// after that is a [`QueryError::MigrationsChanged`].
    ///
    /// ```ignore
    /// db.migrate(MIGRATIONS)?;
    /// ```
    fn migrate(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError>
    where
        Self::Source: BlockingContext,
    {
        let ran = self.source().migrate_blocking(migrations)?;
        self.run_seeding()?;
        Ok(ran)
    }

    /// Takes the database forward or back to the migration named `target`, like `Migrator.Migrate("AddStars")`. See
    /// `SharedConnection::migrate_to`.
    ///
    /// ```ignore
    /// db.migrate_to(MIGRATIONS, "add_stars")?;
    /// ```
    fn migrate_to(&self, migrations: &[Migration], target: &str) -> Result<Vec<&'static str>, QueryError>
    where
        Self::Source: BlockingContext,
    {
        self.source().migrate_to_blocking(migrations, target)
    }

    /// Records that the database is right although the SQL of applied migrations was changed since, and returns their ids.
    /// Without it, [`migrate`](Self::migrate) refuses them with [`QueryError::MigrationsChanged`]. It runs none of them.
    ///
    /// ```ignore
    /// let accepted = db.accept_changed_migrations(MIGRATIONS)?;
    /// ```
    fn accept_changed_migrations(&self, migrations: &[Migration]) -> Result<Vec<&'static str>, QueryError>
    where
        Self::Source: BlockingContext,
    {
        self.source().accept_blocking(migrations)
    }

    /// The same, asynchronously. See [`accept_changed_migrations`](Self::accept_changed_migrations).
    ///
    /// ```ignore
    /// let accepted = db.accept_changed_migrations_async(MIGRATIONS).await?;
    /// ```
    fn accept_changed_migrations_async(&self, migrations: &[Migration]) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        self.source().accept_async(migrations)
    }

    /// The ids of the applied migrations, like `GetAppliedMigrations()`.
    ///
    /// ```ignore
    /// let applied = db.applied_migrations()?;
    /// ```
    fn applied_migrations(&self) -> Result<Vec<String>, QueryError>
    where
        Self::Source: BlockingContext,
    {
        self.source().applied_blocking()
    }

    /// Applies the migrations that were not applied yet, like `Database.MigrateAsync()`. See
    /// `SharedConnection::migrate_async`. It can run again: each migration is applied once, by its id, and one whose SQL was
    /// changed after that is a [`QueryError::MigrationsChanged`].
    ///
    /// ```ignore
    /// db.migrate_async(MIGRATIONS).await?;
    /// ```
    fn migrate_async(&self, migrations: &[Migration]) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        async {
            let ran = self.source().migrate_async(migrations).await?;
            self.run_async_seeding().await?;
            Ok(ran)
        }
    }

    /// Takes the database forward or back to the migration named `target`, like `Migrator.MigrateAsync("AddStars")`. See
    /// `SharedConnection::migrate_to_async`.
    ///
    /// ```ignore
    /// db.migrate_to_async(MIGRATIONS, "add_stars").await?;
    /// ```
    fn migrate_to_async(&self, migrations: &[Migration], target: &str) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        self.source().migrate_to_async(migrations, target)
    }

    /// The ids of the applied migrations, like `GetAppliedMigrationsAsync()`.
    ///
    /// ```ignore
    /// let applied = db.applied_migrations_async().await?;
    /// ```
    fn applied_migrations_async(&self) -> impl Future<Output = Result<Vec<String>, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        self.source().applied_async()
    }

    /// A query of the rows that SQL written by hand returns, like `Database.SqlQuery<T>`, for what a
    /// query closure cannot express. `T` is a value such as `i64` or `Option<String>`, a tuple of
    /// values, or a struct with `#[derive(Entity)]`: see [`RawSql::query`]. The rows are not tracked,
    /// nor are entities that are joined with a struct; for the rows of a table, which are, call
    /// [`from_sql`](Queryable::from_sql) on it.
    ///
    /// ```ignore
    /// let ages: Vec<i32> = db.sql_query(sql!("SELECT age FROM users WHERE id > {}", 7)).to_list()?;
    /// let running = "SELECT id, sum(total) OVER (ORDER BY id) FROM orders";
    /// let totals = db.sql_query::<(i64, f64)>(RawSql::trusted(running));
    /// let over_budget = query!(totals.where_(|(_, total)| total > 100.0).order_by(|(id, _)| id)).first_or_default_async().await?;
    /// ```
    fn sql_query<T: SqlRow>(&self, sql: RawSql) -> Queryable<SqlRows<T>, T, Unordered, Self::Source> {
        sql.query().with_source(self.source().clone())
    }

    /// Runs SQL written by hand and returns the number of rows it changed, like
    /// `Database.ExecuteSql`. It runs at once, in the transaction that is open: it does not wait for
    /// `save_changes`, and the entities that were loaded before keep their values.
    ///
    /// It may be several statements. Rows that they return are ignored, and those that a trigger or a
    /// foreign key changes are not counted.
    ///
    /// ```ignore
    /// let archived = db.execute_sql(sql!("INSERT INTO archive SELECT * FROM orders WHERE total < {}", 5))?;
    /// ```
    fn execute_sql(&self, sql: RawSql) -> Result<usize, QueryError>
    where
        <Self::Source as DataSource>::Target: Executor,
    {
        sql.execute_on(self.source().target())
    }

    /// Runs SQL written by hand asynchronously, like `Database.ExecuteSqlAsync`, and returns the
    /// number of rows it changed, as [`execute_sql`](Self::execute_sql) does.
    ///
    /// ```ignore
    /// let archived = db.execute_sql_async(sql!("INSERT INTO archive SELECT * FROM orders WHERE total < {}", 5)).await?;
    /// ```
    fn execute_sql_async(&self, sql: RawSql) -> impl Future<Output = Result<usize, QueryError>>
    where
        for<'a> &'a <Self::Source as DataSource>::Target: AsyncExecutor,
    {
        let query = sql.to_sql(AsyncExecutor::dialect(&self.source().target()));
        run_non_query(self.source().clone(), query)
    }

    /// Writes the pending changes of every table, like `SaveChanges`. See
    /// `SharedConnection::save_changes`.
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// db.save_changes()?;
    /// ```
    fn save_changes(&self) -> Result<usize, QueryError>
    where
        Self::Source: BlockingContext,
    {
        self.source().save_blocking()
    }

    /// Starts a transaction that covers every table, like `Database.BeginTransaction()`.
    ///
    /// ```ignore
    /// let transaction = db.begin_transaction()?;
    /// ```
    fn begin_transaction(&self) -> Result<<Self::Source as BlockingContext>::Transaction, QueryError>
    where
        Self::Source: BlockingContext,
    {
        self.source().begin_blocking()
    }

    /// Writes the pending changes of every table asynchronously, like `SaveChangesAsync`.
    /// See `SharedConnection::save_changes_async`.
    ///
    /// ```ignore
    /// db.user.add(&user);
    /// db.save_changes_async().await?;
    /// ```
    fn save_changes_async(&self) -> impl Future<Output = Result<usize, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        self.source().save_async()
    }

    /// Starts a transaction that covers every table, like
    /// `Database.BeginTransactionAsync()`.
    ///
    /// ```ignore
    /// let transaction = db.begin_transaction_async().await?;
    /// ```
    fn begin_transaction_async(&self) -> impl Future<Output = Result<<Self::Source as AsyncContext>::Transaction, QueryError>>
    where
        Self::Source: AsyncContext,
    {
        self.source().begin_async()
    }
}

/// A database that `ensure_deleted` can empty, blocking: a connection of `rusqlite`.
#[doc(hidden)]
pub trait BlockingDatabase {
    fn delete_blocking(&self, schemas: &[String]) -> Result<bool, QueryError>;
}

/// What migrations of the context `C` are to make.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
fn model<C: DbContext>() -> super::scaffold::Model {
    super::scaffold::Model { tables: C::tables(), excluded: C::excluded_from_migrations(), database: <C::Source as DataSource>::DATABASE }
}

/// A database that `ensure_deleted_async` can empty: a pool or a `SharedConnection` of `sqlx`.
#[doc(hidden)]
pub trait AsyncDatabase {
    fn delete_async(&self, schemas: &[String]) -> impl Future<Output = Result<bool, QueryError>>;
}

/// A source that saves, loads an entity again and starts transactions, blocking: a
/// `SharedConnection` of `rusqlite`.
#[doc(hidden)]
pub trait BlockingContext {
    type Transaction;

    fn save_blocking(&self) -> Result<usize, QueryError>;

    fn begin_blocking(&self) -> Result<Self::Transaction, QueryError>;

    fn reload_blocking<E: EntityValues + FromRow>(&self, entity: &mut E) -> Result<bool, QueryError>;

    fn migrate_blocking(&self, migrations: &[super::Migration]) -> Result<Vec<&'static str>, QueryError>;

    fn migrate_to_blocking(&self, migrations: &[super::Migration], target: &str) -> Result<Vec<&'static str>, QueryError>;

    fn accept_blocking(&self, migrations: &[super::Migration]) -> Result<Vec<&'static str>, QueryError>;

    fn applied_blocking(&self) -> Result<Vec<String>, QueryError>;
}

/// A source that saves, loads an entity again and starts transactions asynchronously: a
/// `SharedConnection` of `sqlx`.
#[doc(hidden)]
pub trait AsyncContext {
    type Transaction;

    fn save_async(&self) -> impl Future<Output = Result<usize, QueryError>>;

    fn begin_async(&self) -> impl Future<Output = Result<Self::Transaction, QueryError>>;

    fn reload_async<E: EntityValues + FromRow>(&self, entity: &mut E) -> impl Future<Output = Result<bool, QueryError>>;

    fn migrate_async(&self, migrations: &[super::Migration]) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>;

    fn migrate_to_async(&self, migrations: &[super::Migration], target: &str) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>;

    fn accept_async(&self, migrations: &[super::Migration]) -> impl Future<Output = Result<Vec<&'static str>, QueryError>>;

    fn applied_async(&self) -> impl Future<Output = Result<Vec<String>, QueryError>>;
}

// Streaming

#[cfg(feature = "_async")]
impl<E, R, O, S> Queryable<E, R, O, S>
where
    E: QuerySource,
    R: FromRow + Send,
    S: DataSource + Send,
    S::Target: Sync,
    for<'a> &'a S::Target: super::AsyncStreamExecutor,
{
    /// Runs the query on its source and returns its rows as a stream, read one at a time as it
    /// is polled, like `AsAsyncEnumerable()`. The stream owns a copy of the source, so it
    /// borrows nothing. On a `SharedConnection`, other queries on the connection wait until the
    /// stream ends or is dropped, so do not run one while reading it.
    ///
    /// ```ignore
    /// use futures::StreamExt;
    ///
    /// let mut users = std::pin::pin!(query!(db.user.order_by(|u| u.id)).as_stream());
    /// while let Some(user) = users.next().await {
    ///     println!("{}", user?.name);
    /// }
    /// ```
    pub fn as_stream(&self) -> impl futures_core::Stream<Item = Result<R, QueryError>> + Send + use<E, R, O, S> {
        use super::AsyncStreamExecutor as _;

        let query = self.to_sql(AsyncExecutor::dialect(&self.source().target()));
        let source = self.source().clone();
        let no_tracking = self.model().no_tracking;
        async_stream::try_stream! {
            let mut rows = std::pin::pin!(source.target().fetch_stream(query));
            while let Some(values) = super::execute::next_item(rows.as_mut()).await {
                let row = R::from_row(&mut super::RowReader::new(values?))?;
                if !no_tracking {
                    let mut snapshots = Vec::new();
                    row.snapshots(&mut snapshots);
                    source.track(snapshots);
                }
                yield row;
            }
        }
    }
}
