use super::Queryable;

/// A struct mapped to a table. Implement it with `#[derive(Entity)]`.
pub trait Entity: Sized {
    /// The column handles that query closures receive.
    type Columns;

    const TABLE: &'static str;
    const COLUMNS: &'static [&'static str];

    /// The column handles, qualified with the table's position in a join, or unqualified
    /// for `None`.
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
    /// let columns = User::columns_in(Some(1));
    /// assert_eq!((columns.name.name(), columns.name.table()), ("name", Some(1)));
    /// ```
    fn columns_in(table: Option<u8>) -> Self::Columns;

    /// The unqualified column handles.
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
    /// let columns = User::columns();
    /// assert_eq!((columns.age.name(), columns.age.table()), ("age", None));
    /// ```
    fn columns() -> Self::Columns {
        Self::columns_in(None)
    }

    /// Starts a query over the entity's table.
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
    /// let sql = User::query().to_sql(&Postgres);
    /// assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users""#);
    /// ```
    fn query() -> Queryable<Self> {
        Queryable::new()
    }
}

/// What a query reads: one entity, or a tuple of them after a join. Query closures receive
/// its [`Columns`](QuerySource::Columns): the entity's column handles, or a tuple of them
/// such as `|(u, o)| u.id == o.user_id`.
pub trait QuerySource {
    type Columns;

    /// The number of tables, which is also the position of the next table joined.
    const TABLES: u8;

    /// The column handles. In a join, the tables take the positions from `first` on.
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
    /// use linqrs::query::QuerySource;
    ///
    /// let (users, orders) = <(User, Order)>::columns_at(None);
    /// assert_eq!((users.id.table(), orders.id.table()), (Some(0), Some(1)));
    /// ```
    fn columns_at(first: Option<u8>) -> Self::Columns;
}

impl<E: Entity> QuerySource for E {
    type Columns = E::Columns;

    const TABLES: u8 = 1;

    fn columns_at(first: Option<u8>) -> Self::Columns {
        E::columns_in(first)
    }
}

impl<A: QuerySource, B: QuerySource> QuerySource for (A, B) {
    type Columns = (A::Columns, B::Columns);

    const TABLES: u8 = A::TABLES + B::TABLES;

    fn columns_at(first: Option<u8>) -> Self::Columns {
        let first = first.unwrap_or(0);
        (A::columns_at(Some(first)), B::columns_at(Some(first + A::TABLES)))
    }
}
