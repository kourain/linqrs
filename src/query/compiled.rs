//! Queries that are translated once, like those of `EF.CompileQuery`.

use std::marker::PhantomData;

use super::mark::{Mark, Use};
use super::stored_times::parse_interval;
use super::{DataSource, DbContext, Dialect, Entity, Executor, FromRow, FromValue, QueryError, Queryable, RowReader, SqlQuery, SqlValue, Sqlite, Value};

/// A value of type `T` that a [`CompiledQuery`] gets when it runs. A query closure uses it like a value of
/// that type.
#[derive(Debug)]
pub struct Param<T> {
    index: usize,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Param<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Param<T> {}

/// What stands for a parameter until the query runs: no text of a program has it.
impl<T: FromValue> SqlValue<T> for Param<T> {
    fn to_value(&self) -> Value {
        Mark::new(self.index, T::STORE).to_value()
    }
}

/// The parameters of a [`CompiledQuery`]: a tuple of up to six values.
pub trait Params {
    /// The same tuple of [`Param`]s.
    type Marks;

    #[doc(hidden)]
    fn marks() -> Self::Marks;

    #[doc(hidden)]
    fn into_values(self) -> Vec<Value>;
}

macro_rules! impl_params {
    ($($name:ident $index:tt),*) => {
        impl<$($name: SqlValue<$name>),*> Params for ($($name,)*) {
            type Marks = ($(Param<$name>,)*);

            fn marks() -> Self::Marks {
                ($(Param::<$name> { index: $index, _marker: PhantomData },)*)
            }

            fn into_values(self) -> Vec<Value> {
                vec![$(self.$index.to_value()),*]
            }
        }
    };
}

impl Params for () {
    type Marks = ();

    fn marks() {}

    fn into_values(self) -> Vec<Value> {
        Vec::new()
    }
}

impl_params!(A 0);
impl_params!(A 0, B 1);
impl_params!(A 0, B 1, C 2);
impl_params!(A 0, B 1, C 2, D 3);
impl_params!(A 0, B 1, C 2, D 3, E 4);
impl_params!(A 0, B 1, C 2, D 3, E 4, F 5);

/// A query whose SQL is made once and not for each run, like `EF.CompileQuery`. It saves a few microseconds for
/// each run, so it is for small queries that run very often: a query closure is read by the compiler already, and
/// the database keeps the statements that it has prepared, without this too.
///
/// ```ignore
/// static OLDER_THAN: LazyLock<CompiledQuery<(i32,), User>> =
///     LazyLock::new(|| CompiledQuery::new(|(age,): (Param<i32>,)| query!(User::query().where_(|u| u.age > age).order_by(|u| u.id))));
///
/// let users = OLDER_THAN.to_list(&db, (18,))?;
/// ```
#[derive(Debug, Clone)]
pub struct CompiledQuery<P, R> {
    sql: String,
    /// The value of each placeholder, or the index of its parameter.
    values: Vec<Result<Value, Mark>>,
    is_tracking: bool,
    _marker: PhantomData<fn(P) -> R>,
}

impl<P: Params, R: FromRow> CompiledQuery<P, R> {
    /// Translates the query that `build` makes of the parameters.
    ///
    /// The query starts from [`Entity::query`], as in `User::query()`, so it has none of the query filters of a
    /// context. A parameter is no `Option`, since a comparison with `NULL` is another one in SQL: write one query
    /// for each case.
    ///
    /// # Panics
    ///
    /// Panics when a parameter is a part of a pattern, such as that of `like`, which is made of its value.
    ///
    /// ```ignore
    /// let by_name = CompiledQuery::<(String,), User>::new(|(name,)| query!(User::query().where_(|u| u.name == name)));
    /// ```
    #[track_caller]
    pub fn new<E: Entity, O>(build: impl FnOnce(P::Marks) -> Queryable<E, R, O>) -> Self {
        Self::on(&Sqlite, build)
    }

    /// The same for another database, such as `&Postgres`.
    ///
    /// ```ignore
    /// let by_name = CompiledQuery::<(String,), User>::on(&Postgres, |(name,)| query!(User::query().where_(|u| u.name == name)));
    /// ```
    #[track_caller]
    pub fn on<E: Entity, O, D: Dialect + ?Sized>(dialect: &D, build: impl FnOnce(P::Marks) -> Queryable<E, R, O>) -> Self {
        let query = build(P::marks());
        let is_tracking = !query.model().no_tracking;
        let SqlQuery { sql, params } = query.to_sql(dialect);
        let mark = |value: Value| {
            assert!(!Mark::is_within(&value), "a parameter of a compiled query is a whole value, and no part of a pattern");
            Mark::of(&value).map_or(Ok(value), Err)
        };
        CompiledQuery { sql, values: params.into_iter().map(mark).collect(), is_tracking, _marker: PhantomData }
    }

    fn command<D: Dialect + ?Sized>(&self, dialect: &D, params: P) -> SqlQuery {
        let given = params.into_values();
        let value = |value: &Result<Value, Mark>| {
            value.clone().unwrap_or_else(|mark| match (mark.used, &given[mark.index]) {
                (Use::Beside(store), value) => dialect.parameter(value.clone(), store),
                (Use::Microseconds, Value::Text(text)) => parse_interval(text).map_or(Value::Null, Value::Int),
                (Use::Microseconds, value) => value.clone(),
            })
        };
        SqlQuery { sql: self.sql.clone(), params: self.values.iter().map(value).collect() }
    }

    fn read<S: DataSource>(&self, source: &S, rows: Vec<Vec<Value>>) -> Result<Vec<R>, QueryError> {
        let read: Vec<R> = rows.into_iter().map(|row| R::from_row(&mut RowReader::new(row))).collect::<Result<_, _>>()?;
        if self.is_tracking {
            let mut snapshots = Vec::new();
            read.iter().for_each(|row| row.snapshots(&mut snapshots));
            source.track(snapshots);
        }
        Ok(read)
    }

    /// Runs the query in the context `db` with `params`, and returns its rows. The context tracks the entities.
    ///
    /// ```ignore
    /// let users = by_name.to_list(&db, ("Eve".to_owned(),))?;
    /// ```
    pub fn to_list<C: DbContext>(&self, db: &C, params: P) -> Result<Vec<R>, QueryError>
    where
        <C::Source as DataSource>::Target: Executor,
    {
        let executor = db.source().target();
        let rows = executor.fetch(&self.command(executor.dialect(), params))?;
        self.read(db.source(), rows)
    }

    /// The first row, or `None` when there is none. It reads all rows of the query, so end that with `take(1)`
    /// when there may be many.
    ///
    /// ```ignore
    /// let eve = by_name.first_or_default(&db, ("Eve".to_owned(),))?;
    /// ```
    pub fn first_or_default<C: DbContext>(&self, db: &C, params: P) -> Result<Option<R>, QueryError>
    where
        <C::Source as DataSource>::Target: Executor,
    {
        Ok(self.to_list(db, params)?.into_iter().next())
    }

    /// Runs the query asynchronously, like [`to_list`](Self::to_list), as `EF.CompileAsyncQuery` does.
    ///
    /// ```ignore
    /// let users = by_name.to_list_async(&db, ("Eve".to_owned(),)).await?;
    /// ```
    pub async fn to_list_async<C: DbContext>(&self, db: &C, params: P) -> Result<Vec<R>, QueryError>
    where
        for<'a> &'a <C::Source as DataSource>::Target: super::AsyncExecutor,
    {
        let executor = db.source().target();
        let command = self.command(super::AsyncExecutor::dialect(&executor), params);
        let rows = super::AsyncExecutor::fetch(executor, command).await?;
        self.read(db.source(), rows)
    }

    /// The first row, or `None`, like [`first_or_default`](Self::first_or_default).
    ///
    /// ```ignore
    /// let eve = by_name.first_or_default_async(&db, ("Eve".to_owned(),)).await?;
    /// ```
    pub async fn first_or_default_async<C: DbContext>(&self, db: &C, params: P) -> Result<Option<R>, QueryError>
    where
        for<'a> &'a <C::Source as DataSource>::Target: super::AsyncExecutor,
    {
        Ok(self.to_list_async(db, params).await?.into_iter().next())
    }
}
