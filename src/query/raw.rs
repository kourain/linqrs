//! SQL written by hand, for what a query closure cannot express, like `FromSql`, `SqlQuery<T>` and
//! `ExecuteSql` in Entity Framework.

use std::borrow::Cow;
use std::marker::PhantomData;

use super::expr::{Column, IntoExpr, Node};
use super::required::Relations;
use super::{Entity, FromRow, FromValue, JoinOperand, QueryModel, QuerySource, Queryable, Required, Source, Unordered, Value};
#[cfg(feature = "sql")]
use super::{AsyncExecutor, Dialect, Executor, QueryError, SqlQuery};

/// SQL written by hand, made by the [`sql!`](macro@crate::sql) macro: its text and the values that
/// are bound to it as parameters.
///
/// [`from_sql`](Queryable::from_sql) on a table reads its entities with it, like `FromSql`.
/// [`query`](Self::query), and `sql_query` on a context, read other rows with it, like
/// `SqlQuery<T>`. `execute_on`, and `execute_sql` on a context, run it and return the number of
/// rows it changed, like `ExecuteSql`.
///
/// ```no_run
/// use linqrs::query::{Postgres, Value};
/// use linqrs::sql;
///
/// let name = "Eve";
/// let query = sql!("SELECT * FROM users WHERE name = {name} OR age > {}", 65).to_sql(&Postgres);
/// assert_eq!(query.sql, "SELECT * FROM users WHERE name = $1 OR age > $2");
/// assert_eq!(query.params, [Value::Text("Eve".into()), Value::Int(65)]);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct RawSql {
    /// No two texts follow each other.
    parts: Vec<SqlPart>,
}

/// A part of a [`RawSql`].
#[derive(Debug, Clone, PartialEq)]
pub enum SqlPart {
    /// SQL text, written as it is.
    Text(Cow<'static, str>),
    /// A value, bound as a parameter.
    Param(Value),
}

impl RawSql {
    /// SQL whose text is made at run time, like `FromSqlRaw`: put it into `sql!` for what cannot be
    /// a parameter, such as the name of a column or `DESC`.
    ///
    /// The database runs the text as it is, so nothing that a user typed may be in it: choose
    /// between texts of your own.
    ///
    /// ```no_run
    /// use linqrs::query::{RawSql, Sqlite};
    /// use linqrs::sql;
    ///
    /// let newest_first = true;
    /// let direction = RawSql::trusted(if newest_first { "DESC" } else { "ASC" });
    /// let sql = sql!("SELECT * FROM users WHERE age > {} ORDER BY id {direction}", 18);
    /// assert_eq!(sql.to_sql(&Sqlite).sql, "SELECT * FROM users WHERE age > ? ORDER BY id DESC");
    /// ```
    pub fn trusted(text: impl Into<Cow<'static, str>>) -> Self {
        Self { parts: vec![SqlPart::Text(text.into())] }
    }

    pub(crate) fn param(value: Value) -> Self {
        Self { parts: vec![SqlPart::Param(value)] }
    }

    /// `pieces` one after the other.
    pub(crate) fn concat(pieces: impl IntoIterator<Item = RawSql>) -> Self {
        let mut parts: Vec<SqlPart> = Vec::new();
        for part in pieces.into_iter().flat_map(|piece| piece.parts) {
            match (parts.last_mut(), part) {
                (Some(SqlPart::Text(text)), SqlPart::Text(more)) => text.to_mut().push_str(&more),
                (_, part) => parts.push(part),
            }
        }
        Self { parts }
    }

    /// The texts and values in their order.
    ///
    /// ```no_run
    /// use linqrs::query::{SqlPart, Value};
    /// use linqrs::sql;
    ///
    /// let sql = sql!("SELECT {}", 1);
    /// assert_eq!(sql.parts(), [SqlPart::Text("SELECT ".into()), SqlPart::Param(Value::Int(1))]);
    /// ```
    pub fn parts(&self) -> &[SqlPart] {
        &self.parts
    }

    /// A query of the rows that this SQL returns, like `Database.SqlQuery<T>`. `T` is a value such
    /// as `i64` or `Option<String>`, a tuple of up to eight values, or a struct with
    /// `#[derive(Entity)]`. A struct is read by the names of its columns, the others by their
    /// position, so their columns need no names.
    ///
    /// Operators apply to the rows: a closure receives the value itself, a tuple such as
    /// `|(name, count)|`, or the columns of the struct. The SQL is then a subquery, as it always is for
    /// a struct, so it must be a `SELECT`. Without operators, values and tuples are read from the SQL as
    /// it is, so it may be `INSERT ... RETURNING`, also with `first` or `single`.
    ///
    /// On a context, `sql_query` returns the same query bound to it.
    ///
    /// ```no_run
    /// use linqrs::query::Sqlite;
    /// use linqrs::{query, sql};
    ///
    /// let ages = sql!("SELECT age FROM users WHERE id > {}", 7).query::<i32>();
    /// assert_eq!(ages.to_sql(&Sqlite).sql, "SELECT age FROM users WHERE id > ?");
    /// let adults = query!(ages.where_(|age| age >= 18));
    /// assert_eq!(
    ///     adults.to_sql(&Sqlite).sql,
    ///     r#"SELECT "j0"."value" FROM (WITH j0(value) AS (SELECT age FROM users WHERE id > ?) SELECT * FROM j0) AS "j0" WHERE "j0"."value" >= ?"#
    /// );
    /// ```
    pub fn query<T: SqlRow>(self) -> Queryable<SqlRows<T>, T> {
        Queryable::from_parts(self.into_rows::<T>(), ())
    }

    pub(crate) fn into_rows<T: SqlRow>(self) -> QueryModel {
        let projection = T::projection();
        let named = projection.is_none();
        let mut model = QueryModel::new(Source::Sql {
            sql: self,
            columns: T::COLUMN_NAMES,
            named,
            alias: None,
        });
        model.projection = projection;
        // A struct may have the name and the key of a table, but its rows are not those of one.
        model.no_tracking = named;
        model.relations = vec![Relations::new(T::REQUIRED)];
        model
    }

    /// The first word, in upper case, or `(`.
    fn first_word(&self) -> String {
        match self.parts.first() {
            Some(SqlPart::Text(text)) => first_word(text),
            _ => String::new(),
        }
    }

    /// Whether the SQL is a query, which can be a part of a larger one.
    pub(crate) fn is_query(&self) -> bool {
        matches!(self.first_word().as_str(), "SELECT" | "WITH" | "VALUES" | "TABLE" | "(")
    }

    /// The SQL as a subquery, without the semicolon at its end. `names` are the ones to give to its
    /// columns by their position, which a common table expression does on every database.
    #[cfg(any(feature = "sql", feature = "sea-query"))]
    pub(crate) fn subquery(&self, position: u8, names: Option<&[&str]>) -> Self {
        assert!(
            self.is_query(),
            "SQL that starts with `{}` cannot be part of a larger query, as only a `SELECT` can: read its rows as values or tuples, with `to_list`, `first` or `single` of `sql_query`",
            self.first_word()
        );
        let mut sql = self.clone();
        if let Some(SqlPart::Text(text)) = sql.parts.last_mut() {
            let end = significant(text).end;
            if end < text.len() {
                text.to_mut().truncate(end);
            }
        }
        let Some(names) = names else {
            return sql;
        };
        let start = format!("WITH j{position}({}) AS (", names.join(", "));
        Self::concat([Self::trusted(start), sql, Self::trusted(format!(") SELECT * FROM j{position}"))])
    }
}

/// The part of `text` that is neither a space, a comment nor a semicolon around the SQL.
fn significant(text: &str) -> std::ops::Range<usize> {
    let (mut start, mut end, mut at) = (text.len(), 0, 0);
    while let Some(first) = text[at..].chars().next() {
        let rest = &text[at..];
        // The length of what starts with `open`, up to and with `close`.
        let through = |open: usize, close: &str| rest[open..].find(close).map_or(rest.len(), |found| open + found + close.len());
        let (length, is_sql) = match first {
            '-' if rest.starts_with("--") => (through(2, "\n"), false),
            '/' if rest.starts_with("/*") => (through(2, "*/"), false),
            '\'' => (through(1, "'"), true),
            '"' => (through(1, "\""), true),
            '`' => (through(1, "`"), true),
            _ => (first.len_utf8(), first != ';' && !first.is_whitespace()),
        };
        if is_sql {
            start = start.min(at);
            end = at + length;
        }
        at += length;
    }
    start.min(end)..end
}

/// The first word of the SQL `text`, in upper case, or `(`.
fn first_word(text: &str) -> String {
    let text = &text[significant(text)];
    let length = text.find(|ch: char| !ch.is_ascii_alphabetic()).unwrap_or(text.len());
    if text.starts_with('(') { "(".to_owned() } else { text[..length].to_ascii_uppercase() }
}

#[cfg(feature = "sql")]
impl RawSql {
    /// The SQL for `dialect`, with the placeholders of its parameters.
    ///
    /// ```no_run
    /// use linqrs::query::{MySql, Postgres};
    /// use linqrs::sql;
    ///
    /// let sql = sql!("DELETE FROM users WHERE id = {}", 7);
    /// assert_eq!(sql.to_sql(&Postgres).sql, "DELETE FROM users WHERE id = $1");
    /// assert_eq!(sql.to_sql(&MySql).sql, "DELETE FROM users WHERE id = ?");
    /// ```
    pub fn to_sql<D: Dialect + ?Sized>(&self, dialect: &D) -> SqlQuery {
        super::sql::raw(dialect, self)
    }

    /// Runs the SQL on `executor` and returns the number of rows it changed, like `ExecuteSql`. It
    /// may be several statements, and rows that they return are ignored. On a context, call
    /// `execute_sql`.
    ///
    /// ```ignore
    /// let connection = rusqlite::Connection::open("app.db")?;
    /// let deleted = sql!("DELETE FROM users WHERE id = {}", 7).execute_on(&connection)?;
    /// ```
    pub fn execute_on<X: Executor + ?Sized>(&self, executor: &X) -> Result<usize, QueryError> {
        executor.execute_non_query(&self.to_sql(executor.dialect())).map(super::execute::rows)
    }

    /// Runs the SQL on `executor` asynchronously, like `ExecuteSqlAsync`, and returns the number of
    /// rows it changed. On a context, call `execute_sql_async`.
    ///
    /// ```ignore
    /// let deleted = sql!("DELETE FROM users WHERE id = {}", 7).execute_on_async(&pool).await?;
    /// ```
    pub fn execute_on_async<X: AsyncExecutor>(&self, executor: X) -> impl Future<Output = Result<usize, QueryError>> + use<X> {
        let query = self.to_sql(executor.dialect());
        async move { executor.execute_non_query(query).await.map(super::execute::rows) }
    }
}

impl<E: Entity, S: Clone> Queryable<E, E, Unordered, S> {
    /// Reads the entities that `sql` returns instead of the whole table, like `FromSql`. The SQL
    /// returns every column of the entity by its name, in any order. The entities are tracked as
    /// those of the table are, and every operator applies to them, also `include` and
    /// `execute_update`, as do the query filters of the table.
    ///
    /// The SQL is a subquery, so it must be a `SELECT`. Its `ORDER BY` says which rows a `LIMIT` in
    /// it keeps; for the order of the result, call `order_by`.
    ///
    /// # Panics
    ///
    /// Panics when it is not the first operator on the table. Rendering or running the query panics
    /// when the SQL is not a `SELECT`: read the rows of `UPDATE ... RETURNING` as tuples with
    /// `sql_query`.
    ///
    /// ```no_run
    /// # use linqrs::query::{Entity, Sqlite};
    /// # #[derive(Entity)]
    /// # #[entity(table = "users")]
    /// # struct User { id: i64, name: String }
    /// use linqrs::{query, sql};
    ///
    /// let name = "%eve%";
    /// let users = query!(User::query().from_sql(sql!("SELECT * FROM users WHERE name LIKE {name}")).order_by(|u| u.id));
    /// assert_eq!(
    ///     users.to_sql(&Sqlite).sql,
    ///     r#"SELECT "j0"."id", "j0"."name" FROM (SELECT * FROM users WHERE name LIKE ?) AS "j0" ORDER BY "j0"."id""#
    /// );
    /// ```
    #[track_caller]
    pub fn from_sql(&self, sql: RawSql) -> Self {
        let table = self.model();
        assert!(
            table.is_table(),
            "`from_sql` starts a query: call it on the table, before `where_`, `take` and the other operators"
        );
        let mut model = QueryModel::new(Source::Sql {
            sql,
            columns: E::COLUMNS,
            named: true,
            alias: None,
        });
        model.no_tracking = table.no_tracking;
        model.filter = table.filter.clone();
        model.query_filters = table.query_filters.clone();
        model.relations = table.relations.clone();
        Queryable::from_parts(model, self.source().clone())
    }
}

/// The rows of type `T` that SQL written by hand returns, as what a query reads: `sql_query`
/// returns a `Queryable<SqlRows<T>, T>`.
pub struct SqlRows<T>(PhantomData<fn() -> T>);

impl<T: SqlRow> QuerySource for SqlRows<T> {
    type Columns = T::Columns;

    const TABLES: u8 = 1;

    fn columns_at(first: Option<u8>) -> T::Columns {
        T::row_columns(first)
    }
}

#[diagnostic::do_not_recommend]
impl<T: SqlRow, O, S> JoinOperand<SqlRows<T>, T> for Queryable<SqlRows<T>, T, O, S> {}

#[diagnostic::do_not_recommend]
impl<T: SqlRow, O, S> JoinOperand<SqlRows<T>, T> for &Queryable<SqlRows<T>, T, O, S> {}

/// What a row of SQL written by hand is read as: a value of one column, such as `i64` or
/// `Option<String>`, a tuple of up to eight of them, or a struct, for which `#[derive(Entity)]`
/// implements it.
#[diagnostic::on_unimplemented(
    message = "the rows of SQL cannot be read as `{Self}`",
    note = "read a value, a tuple of values, or a struct with `#[derive(Entity)]`"
)]
pub trait SqlRow: FromRow {
    /// What query closures receive: a [`Column`], a tuple of them, or the columns of the struct.
    type Columns;

    /// The names that a query uses for the columns.
    const COLUMN_NAMES: &'static [&'static str];

    /// The entities in the struct that its rows are joined with.
    #[doc(hidden)]
    const REQUIRED: &'static [Required] = &[];

    /// The columns, of the rows at position `table` of a join, or unqualified for `None`.
    fn row_columns(table: Option<u8>) -> Self::Columns;

    /// The columns in their order when the row is read by position, `None` when it is read by the
    /// names of its columns.
    #[doc(hidden)]
    fn projection() -> Option<Vec<Node>> {
        None
    }
}

fn node<T: FromRow>(name: &'static str) -> Node {
    Column::<T>::new(name).into_expr().into_node()
}

macro_rules! impl_value {
    ($($row:ty),+) => {
        $(
            impl<T: FromValue> SqlRow for $row {
                type Columns = Column<Self>;

                const COLUMN_NAMES: &'static [&'static str] = &["value"];

                fn row_columns(table: Option<u8>) -> Column<Self> {
                    Column::new("value").in_table(table)
                }

                fn projection() -> Option<Vec<Node>> {
                    Some(vec![node::<Self>("value")])
                }
            }
        )+
    };
}

impl_value!(T, Option<T>);

macro_rules! impl_tuple {
    ($($name:ident $column:literal),+) => {
        // Only a value has a `Column` of its own type.
        impl<$($name: SqlRow<Columns = Column<$name>>),+> SqlRow for ($($name,)+) {
            type Columns = ($(Column<$name>,)+);

            const COLUMN_NAMES: &'static [&'static str] = &[$($column),+];

            fn row_columns(table: Option<u8>) -> Self::Columns {
                ($(Column::new($column).in_table(table),)+)
            }

            fn projection() -> Option<Vec<Node>> {
                Some(vec![$(node::<$name>($column)),+])
            }
        }
    };
}

impl_tuple!(A "c0");
impl_tuple!(A "c0", B "c1");
impl_tuple!(A "c0", B "c1", C "c2");
impl_tuple!(A "c0", B "c1", C "c2", D "c3");
impl_tuple!(A "c0", B "c1", C "c2", D "c3", E "c4");
impl_tuple!(A "c0", B "c1", C "c2", D "c3", E "c4", F "c5");
impl_tuple!(A "c0", B "c1", C "c2", D "c3", E "c4", F "c5", G "c6");
impl_tuple!(A "c0", B "c1", C "c2", D "c3", E "c4", F "c5", G "c6", H "c7");
