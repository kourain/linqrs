//! Several queries run together, for `SharedConnection::batch`.

use super::row::read_rows;
use super::{Dialect, FromRow, QueryError, QuerySource, Queryable, Scalar, Snapshot, SqlQuery, Value};

/// A query that can run in a batch: a [`Queryable`], which returns its rows, or a
/// [`Scalar`], which returns its value, or a reference to either.
pub trait BatchItem {
    /// What the query returns: `Vec<R>` for a `Queryable`, `T` for a `Scalar<T>`.
    type Output;

    /// The query's SQL for `dialect`.
    ///
    /// ```ignore
    /// let sql = User::query().count().batch_sql(&Sqlite);
    /// ```
    fn batch_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery;

    /// Reads the rows the query returned, failing as running it alone would.
    ///
    /// ```ignore
    /// let count = User::query().count().batch_decode(vec![vec![Value::Int(5)]])?;
    /// ```
    fn batch_decode(&self, rows: Vec<Vec<Value>>) -> Result<Self::Output, QueryError>;

    /// Adds the snapshots of the entities in `output`, for a context that tracks them, unless
    /// the query is `as_no_tracking`.
    #[doc(hidden)]
    fn batch_snapshots(&self, output: &Self::Output, out: &mut Vec<Snapshot>) {
        let _ = (output, out);
    }
}

impl<T: FromRow, S> BatchItem for Scalar<T, S> {
    type Output = T;

    fn batch_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.to_sql(dialect)
    }

    fn batch_decode(&self, rows: Vec<Vec<Value>>) -> Result<T, QueryError> {
        self.decode(rows)
    }

    fn batch_snapshots(&self, output: &T, out: &mut Vec<Snapshot>) {
        if !self.model().no_tracking {
            output.snapshots(out);
        }
    }
}

impl<E: QuerySource, R: FromRow, O, S: Clone> BatchItem for Queryable<E, R, O, S> {
    type Output = Vec<R>;

    fn batch_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        self.to_sql(dialect)
    }

    fn batch_decode(&self, rows: Vec<Vec<Value>>) -> Result<Vec<R>, QueryError> {
        read_rows(rows)
    }

    fn batch_snapshots(&self, output: &Vec<R>, out: &mut Vec<Snapshot>) {
        if !self.model().no_tracking {
            output.iter().for_each(|row| row.snapshots(out));
        }
    }
}

impl<B: BatchItem + ?Sized> BatchItem for &B {
    type Output = B::Output;

    fn batch_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        (**self).batch_sql(dialect)
    }

    fn batch_decode(&self, rows: Vec<Vec<Value>>) -> Result<B::Output, QueryError> {
        (**self).batch_decode(rows)
    }

    fn batch_snapshots(&self, output: &B::Output, out: &mut Vec<Snapshot>) {
        (**self).batch_snapshots(output, out);
    }
}

/// Queries that run together: a tuple of up to eight [`BatchItem`]s, which returns a tuple of
/// their outputs, or a `Vec` of one kind, which returns a `Vec`.
pub trait Batch {
    /// The outputs of the queries, in their order.
    type Output;

    /// The SQL of every query, in order.
    ///
    /// ```ignore
    /// let queries = (User::query().count(), Order::query()).batch_queries(&Sqlite);
    /// assert_eq!(queries.len(), 2);
    /// ```
    fn batch_queries<D: Dialect + ?Sized>(&self, dialect: &D) -> Vec<SqlQuery>;

    /// Reads the rows of every query, in order.
    ///
    /// ```ignore
    /// let (count,) = (User::query().count(),).batch_decode(vec![vec![vec![Value::Int(5)]]])?;
    /// ```
    fn batch_decode(&self, results: Vec<Vec<Vec<Value>>>) -> Result<Self::Output, QueryError>;

    /// The snapshots of the entities in `output`, for a context that tracks them.
    #[doc(hidden)]
    fn batch_snapshots(&self, output: &Self::Output) -> Vec<Snapshot> {
        let _ = output;
        Vec::new()
    }
}

impl<B: BatchItem> Batch for Vec<B> {
    type Output = Vec<B::Output>;

    fn batch_queries<D: Dialect + ?Sized>(&self, dialect: &D) -> Vec<SqlQuery> {
        self.iter().map(|item| item.batch_sql(dialect)).collect()
    }

    fn batch_decode(&self, results: Vec<Vec<Vec<Value>>>) -> Result<Vec<B::Output>, QueryError> {
        self.iter().zip(results).map(|(item, rows)| item.batch_decode(rows)).collect()
    }

    fn batch_snapshots(&self, output: &Vec<B::Output>) -> Vec<Snapshot> {
        let mut snapshots = Vec::new();
        self.iter().zip(output).for_each(|(item, output)| item.batch_snapshots(output, &mut snapshots));
        snapshots
    }
}

macro_rules! impl_batch {
    ($($name:ident $index:tt),+) => {
        impl<$($name: BatchItem),+> Batch for ($($name,)+) {
            type Output = ($($name::Output,)+);

            fn batch_queries<D: Dialect + ?Sized>(&self, dialect: &D) -> Vec<SqlQuery> {
                vec![$(self.$index.batch_sql(dialect)),+]
            }

            fn batch_decode(&self, results: Vec<Vec<Vec<Value>>>) -> Result<Self::Output, QueryError> {
                let mut results = results.into_iter();
                Ok(($(self.$index.batch_decode(results.next().unwrap_or_default())?,)+))
            }

            fn batch_snapshots(&self, output: &Self::Output) -> Vec<Snapshot> {
                let mut snapshots = Vec::new();
                $(self.$index.batch_snapshots(&output.$index, &mut snapshots);)+
                snapshots
            }
        }
    };
}

impl_batch!(B0 0);
impl_batch!(B0 0, B1 1);
impl_batch!(B0 0, B1 1, B2 2);
impl_batch!(B0 0, B1 1, B2 2, B3 3);
impl_batch!(B0 0, B1 1, B2 2, B3 3, B4 4);
impl_batch!(B0 0, B1 1, B2 2, B3 3, B4 4, B5 5);
impl_batch!(B0 0, B1 1, B2 2, B3 3, B4 4, B5 5, B6 6);
impl_batch!(B0 0, B1 1, B2 2, B3 3, B4 4, B5 5, B6 6, B7 7);
