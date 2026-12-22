use std::future::Future;

use super::row::read_rows;
use super::{Assignments, Dialect, EntityValues, FromRow, QueryError, QuerySource, Queryable, Scalar, SqlQuery, Value, sql};

/// A database connection that runs a query and returns its rows, blocking until it is
/// done. The `db-sqlite` feature implements it for `rusqlite::Connection` and
/// `rusqlite::Transaction`; implement it to run queries on another database.
pub trait Executor {
    /// The SQL dialect of the database.
    type Dialect: Dialect + ?Sized;

    /// The dialect that queries are rendered in.
    ///
    /// ```ignore
    /// let connection = rusqlite::Connection::open_in_memory()?;
    /// assert_eq!(connection.dialect().placeholder(1), "?");
    /// ```
    fn dialect(&self) -> &Self::Dialect;

    /// Runs `query` and returns every row as its column values, in order.
    ///
    /// ```ignore
    /// let rows = connection.fetch(&User::query().to_sql(&Sqlite))?;
    /// ```
    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError>;

    /// Runs `query`, an `UPDATE`, `DELETE` or other statement without rows, and returns the
    /// number of rows it changed, like `ExecuteNonQuery`.
    ///
    /// ```ignore
    /// let changed = connection.execute_non_query(&query!(User::query().where_(|u| u.age < 18)).to_delete_sql(&Sqlite))?;
    /// ```
    fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError>;
}

/// A database connection that runs a query asynchronously. The `db-sqlite-async` feature
/// implements it for `&sqlx::SqlitePool` and `&mut sqlx::SqliteConnection`; pass a
/// transaction as `&mut *transaction`.
pub trait AsyncExecutor: Sized {
    /// The SQL dialect of the database.
    type Dialect: Dialect + ?Sized;

    /// The dialect that queries are rendered in.
    ///
    /// ```ignore
    /// let pool = sqlx::SqlitePool::connect("sqlite::memory:").await?;
    /// assert_eq!((&pool).dialect().placeholder(1), "?");
    /// ```
    fn dialect(&self) -> &Self::Dialect;

    /// Runs `query` and returns every row as its column values, in order.
    ///
    /// ```ignore
    /// let rows = (&pool).fetch(User::query().to_sql(&Sqlite)).await?;
    /// ```
    fn fetch(self, query: SqlQuery) -> impl Future<Output = Result<Vec<Vec<Value>>, QueryError>> + Send;

    /// Runs `query`, an `UPDATE`, `DELETE` or other statement without rows, and returns the
    /// number of rows it changed, like `ExecuteNonQueryAsync`.
    ///
    /// ```ignore
    /// let changed = (&pool).execute_non_query(query!(User::query().where_(|u| u.age < 18)).to_delete_sql(&Sqlite)).await?;
    /// ```
    fn execute_non_query(self, query: SqlQuery) -> impl Future<Output = Result<u64, QueryError>> + Send;
}

impl<E: QuerySource, R: FromRow, O, S: Clone> Queryable<E, R, O, S> {
    /// Runs the query on `executor` and returns its rows, like `ToList`. A query bound to a
    /// source with the `dbctx` feature runs with `to_list()` instead.
    ///
    /// ```ignore
    /// let connection = rusqlite::Connection::open("app.db")?;
    /// let adults: Vec<User> = query!(User::query().where_(|u| u.age >= 18).order_by(|u| u.name)).to_list_on(&connection)?;
    /// let names: Vec<(i64, String)> = query!(User::query().select(|u| (u.id, u.name))).to_list_on(&connection)?;
    /// ```
    pub fn to_list_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<Vec<R>, QueryError> {
        let query = self.to_sql(executor.dialect());
        read_rows(executor.fetch(&query)?)
    }

    /// Runs the query on `executor` asynchronously and returns its rows, like `ToListAsync`.
    ///
    /// ```ignore
    /// let mut connection = sqlx::SqliteConnection::connect("sqlite:app.db").await?;
    /// let adults: Vec<User> = query!(User::query().where_(|u| u.age >= 18)).to_list_on_async(&mut connection).await?;
    /// ```
    pub async fn to_list_on_async<X: AsyncExecutor>(&self, executor: X) -> Result<Vec<R>, QueryError> {
        let query = self.to_sql(executor.dialect());
        read_rows(executor.fetch(query).await?)
    }
}

impl<T: FromRow, S> Scalar<T, S> {
    /// Runs the query on `executor` and returns its value, like calling `First`, `Count` or
    /// `Sum` on an `IQueryable`. `first`, `single`, `last` and `element_at` fail with
    /// [`QueryError::NoElements`] when there is no row, and `single` and `single_or_default`
    /// with [`QueryError::MoreThanOneElement`] when there are two.
    ///
    /// ```ignore
    /// let count: usize = query!(User::query().where_(|u| u.age >= 18)).count().execute_on(&connection)?;
    /// let eve: Option<User> = query!(User::query().where_(|u| u.name == "Eve")).first_or_default().execute_on(&connection)?;
    /// ```
    pub fn execute_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<T, QueryError> {
        let query = self.to_sql(executor.dialect());
        self.decode(executor.fetch(&query)?)
    }

    /// Runs the query on `executor` asynchronously and returns its value, like `FirstAsync`
    /// or `CountAsync`. It fails as [`execute_on`](Self::execute_on) does.
    ///
    /// ```ignore
    /// let total: f64 = query!(Order::query().sum(|o| o.total)).execute_on_async(&pool).await?;
    /// ```
    pub async fn execute_on_async<X: AsyncExecutor>(&self, executor: X) -> Result<T, QueryError> {
        let query = self.to_sql(executor.dialect());
        self.decode(executor.fetch(query).await?)
    }
}

impl<E: EntityValues, O, S: Clone> Queryable<E, E, O, S> {
    fn key() -> Vec<&'static str> {
        E::KEY.iter().map(|&position| E::COLUMNS[position]).collect()
    }

    /// The `DELETE` that [`execute_delete_on`](Self::execute_delete_on) runs, like
    /// `ToQueryString` for `ExecuteDelete`.
    ///
    /// # Panics
    ///
    /// Panics when the query has `skip`, `take` or `distinct` and the entity has no key, since
    /// the rows are then found by their key.
    ///
    /// ```ignore
    /// let sql = query!(User::query().where_(|u| u.age < 18)).to_delete_sql(&Sqlite);
    /// assert_eq!(sql.sql, r#"DELETE FROM "users" WHERE "age" < ?"#);
    /// let sql = query!(User::query().order_by(|u| u.age).take(2)).to_delete_sql(&Sqlite);
    /// assert_eq!(sql.sql, r#"DELETE FROM "users" WHERE "id" IN (SELECT "id" FROM "users" ORDER BY "age" LIMIT 2)"#);
    /// ```
    pub fn to_delete_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        sql::delete(dialect, E::TABLE, &Self::key(), self.model())
    }

    /// The `UPDATE` that [`execute_update_on`](Self::execute_update_on) runs, like
    /// `ToQueryString` for `ExecuteUpdate`. It panics as
    /// [`to_delete_sql`](Self::to_delete_sql) does, and when `setters` sets nothing, for which
    /// `execute_update` returns [`QueryError::NothingToUpdate`] instead.
    ///
    /// ```ignore
    /// let sql = query!(User::query().where_(|u| u.id == 2).to_update_sql(&Sqlite, |u| u.age.set(u.age + 1)));
    /// assert_eq!(sql.sql, r#"UPDATE "users" SET "age" = "age" + ? WHERE "id" = ?"#);
    /// ```
    pub fn to_update_sql<D, A, F>(&self, dialect: &D, setters: F) -> SqlQuery
    where
        D: Dialect + ?Sized,
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        self.update_query(dialect, setters).expect("execute_update needs at least one `set`")
    }

    /// The `UPDATE`, or [`QueryError::NothingToUpdate`] when `setters` sets nothing, which
    /// setters written with `if` can do at run time.
    pub(crate) fn update_query<D, A, F>(&self, dialect: &D, setters: F) -> Result<SqlQuery, QueryError>
    where
        D: Dialect + ?Sized,
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        let assignments = setters(&E::columns()).into_assignments();
        if assignments.is_empty() {
            return Err(QueryError::NothingToUpdate);
        }
        Ok(sql::update(dialect, E::TABLE, &Self::key(), self.model(), &assignments))
    }

    /// Deletes the rows the query selects on `executor` at once, without loading them, and
    /// returns how many it deleted, like `ExecuteDelete`.
    ///
    /// ```ignore
    /// let deleted = query!(User::query().where_(|u| u.age < 18)).execute_delete_on(&connection)?;
    /// ```
    pub fn execute_delete_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<usize, QueryError> {
        let query = self.to_delete_sql(executor.dialect());
        executor.execute_non_query(&query).map(rows)
    }

    /// Deletes the rows the query selects on `executor` asynchronously, like
    /// `ExecuteDeleteAsync`.
    ///
    /// ```ignore
    /// let deleted = query!(User::query().where_(|u| u.age < 18)).execute_delete_on_async(&pool).await?;
    /// ```
    pub fn execute_delete_on_async<X: AsyncExecutor>(&self, executor: X) -> impl Future<Output = Result<usize, QueryError>> + use<E, O, S, X> {
        let query = self.to_delete_sql(executor.dialect());
        async move { executor.execute_non_query(query).await.map(rows) }
    }

    /// Sets columns of the rows the query selects on `executor` at once, without loading
    /// them, and returns how many it changed, like `ExecuteUpdate`. `setters` returns one
    /// `column.set(value)` or a tuple of them; the values may use the row's columns.
    ///
    /// ```ignore
    /// let changed = query!(User::query().where_(|u| u.age >= 18).execute_update_on(&connection, |u| (u.age.set(u.age + 1), u.email.set(None))))?;
    /// ```
    pub fn execute_update_on<X, A, F>(&self, executor: &X, setters: F) -> Result<usize, QueryError>
    where
        X: Executor + ?Sized,
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        let query = self.update_query(executor.dialect(), setters)?;
        executor.execute_non_query(&query).map(rows)
    }

    /// Sets columns of the rows the query selects on `executor` asynchronously, like
    /// `ExecuteUpdateAsync`.
    ///
    /// ```ignore
    /// let changed = query!(User::query().where_(|u| u.id == 2).execute_update_on_async(&pool, |u| u.age.set(26))).await?;
    /// ```
    pub fn execute_update_on_async<X, A, F>(&self, executor: X, setters: F) -> impl Future<Output = Result<usize, QueryError>> + use<E, O, S, X, A, F>
    where
        X: AsyncExecutor,
        A: Assignments,
        F: FnOnce(&E::Columns) -> A,
    {
        let query = self.update_query(executor.dialect(), setters);
        async move { executor.execute_non_query(query?).await.map(rows) }
    }
}

/// A row count from the database, which fits `usize` on every supported platform.
pub(crate) fn rows(count: u64) -> usize {
    usize::try_from(count).unwrap_or(usize::MAX)
}
