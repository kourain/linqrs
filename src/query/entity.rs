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

/// The values of an entity's columns and which of them form its key, for writing it with
/// `add`, `update` and `remove`. `#[derive(Entity)]` implements it.
pub trait EntityValues: Entity {
    /// The positions in [`COLUMNS`](Entity::COLUMNS) of the key columns: the field marked
    /// `#[entity(key)]`, or else the field named `id`. Empty when the entity has no key, and
    /// then it cannot be updated or removed.
    const KEY: &'static [usize];

    /// The positions of the columns that the database generates when the value is `0`: an
    /// integer key that is the only key, as in Entity Framework. `add` leaves them out of
    /// the `INSERT` when they are `0`.
    const GENERATED: &'static [usize];

    /// The value of every column, in the order of [`COLUMNS`](Entity::COLUMNS).
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::EntityValues;
    ///
    /// let user = User { id: 7, name: "Eve".into(), age: 25, email: None };
    /// assert_eq!(user.values(), [Value::Int(7), Value::Text("Eve".into()), Value::Int(25), Value::Null]);
    /// assert_eq!(User::KEY, [0]);
    /// ```
    fn values(&self) -> Vec<super::Value>;

    /// Sets the generated key to `key`, the value the database chose for it. It does nothing
    /// for an entity without a [`GENERATED`](Self::GENERATED) key, or when `key` does not fit
    /// the key's type.
    ///
    /// ```no_run
    /// # use linqrs::query;
    /// # use linqrs::query::{Entity, Value};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String, age: i32, email: Option<String> }
    /// use linqrs::query::EntityValues;
    ///
    /// let mut user = User { id: 0, name: "Eve".into(), age: 25, email: None };
    /// user.set_generated_key(6);
    /// assert_eq!(user.id, 6);
    /// ```
    fn set_generated_key(&mut self, key: i64) {
        let _ = key;
    }
}
