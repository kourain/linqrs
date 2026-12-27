//! Structs and enums in an entity whose fields are columns of its table, like the owned and complex types of
//! Entity Framework. An enum is what table-per-hierarchy inheritance is there: a column tells the variant, and
//! each variant has columns of its own.

use std::fmt;
use std::marker::PhantomData;

use super::navigation::{OneRelated, Through};
use super::{Column, Expr, IntoExpr, Node, QueryError, RowReader, SqlValue, Value};

/// A struct or enum for a field with `#[entity(owned)]`. `#[derive(Owned)]` implements it.
///
/// ```no_run
/// use linqrs::query::{Entity, Owned};
///
/// #[derive(Owned)]
/// struct Address { street: String, city: String }
///
/// #[derive(Entity)]
/// #[entity(table = "customers")]
/// struct Customer {
///     id: i64,
///     #[entity(owned)]
///     address: Address,
/// }
///
/// assert_eq!(Customer::COLUMNS, ["id", "address_street", "address_city"]);
/// ```
#[diagnostic::on_unimplemented(message = "`{Self}` is no struct or enum with columns of its own", note = "derive `Owned` for a field with `#[entity(owned)]`")]
pub trait Owned: Sized {
    /// Its columns, as a query closure uses them.
    type Columns;

    /// The names of the columns after that of the field. The one of an enum that tells the variant is empty.
    const COLUMNS: &'static [&'static str];

    #[doc(hidden)]
    const COLUMN_TYPES: &'static [(&'static str, bool)];

    #[doc(hidden)]
    const COLUMN_ZEROS: &'static [Option<&'static str>];

    #[doc(hidden)]
    const COLUMN_STORES: &'static [super::row::ColumnStore];

    /// The columns with their whole `names`. All can be `NULL` when it is in an `Option` or a variant.
    #[doc(hidden)]
    fn columns_at(names: &'static [&'static str], table: Option<u8>, nullable: bool) -> Self::Columns;

    #[doc(hidden)]
    fn write(&self, values: &mut Vec<Value>);

    #[doc(hidden)]
    fn read(row: &mut RowReader) -> Result<Self, QueryError>;

    /// What the column of an enum that tells the variant has.
    #[doc(hidden)]
    fn variant(&self) -> &'static str {
        ""
    }
}

/// The type of a field with `#[entity(owned)]`: a type that is [`Owned`], or an `Option` of it.
#[doc(hidden)]
pub trait OwnedField: Sized {
    type Owned: Owned;

    const OPTIONAL: bool;
    const WIDTH: usize = Self::Owned::COLUMNS.len();

    fn write_to(&self, values: &mut Vec<Value>);

    fn read_from(row: &mut RowReader) -> Result<Self, QueryError>;
}

impl<T: Owned> OwnedField for T {
    type Owned = T;

    const OPTIONAL: bool = false;

    fn write_to(&self, values: &mut Vec<Value>) {
        self.write(values);
    }

    fn read_from(row: &mut RowReader) -> Result<Self, QueryError> {
        T::read(row)
    }
}

/// The position of a column that is only `NULL` when there is no `T`.
const fn marker<T: Owned>() -> usize {
    let mut position = 0;
    while position < T::COLUMN_TYPES.len() {
        if !T::COLUMN_TYPES[position].1 {
            return position;
        }
        position += 1;
    }
    panic!("an `Option` of an owned type needs a field in it that is no `Option`, to tell `None` from a value without any")
}

impl<T: Owned> OwnedField for Option<T> {
    type Owned = T;

    const OPTIONAL: bool = true;

    fn write_to(&self, values: &mut Vec<Value>) {
        match self {
            Some(owned) => owned.write(values),
            None => values.extend(T::COLUMNS.iter().map(|_| Value::Null)),
        }
    }

    fn read_from(row: &mut RowReader) -> Result<Self, QueryError> {
        if row.remaining().get(const { marker::<T>() }) != Some(&Value::Null) {
            return T::read(row).map(Some);
        }
        take(row, T::COLUMNS.len())?;
        Ok(None)
    }
}

/// The next `count` values of `row`.
fn take(row: &mut RowReader, count: usize) -> Result<Vec<Value>, QueryError> {
    (0..count).map(|_| row.take()).collect()
}

/// The values of the variant with the columns from `first` on, of the `width` ones of an enum after its own.
pub fn variant_row(row: &mut RowReader, width: usize, first: usize, count: usize) -> Result<RowReader, QueryError> {
    let values = take(row, width)?;
    Ok(RowReader::new(values.into_iter().skip(first).take(count).collect()))
}

/// The error of a variant that the enum `T` does not have.
pub fn unknown_variant<T>(found: String) -> QueryError {
    QueryError::Conversion { column: 0, expected: std::any::type_name::<T>(), found: Value::Text(found) }
}

/// The columns of an [`Owned`] field, as a query closure receives them: `o.address.city` is one of them.
#[doc(hidden)]
pub struct OwnedColumns<T> {
    names: &'static [&'static str],
    table: Option<u8>,
    nullable: bool,
    _marker: PhantomData<fn() -> T>,
}

impl<T: OwnedField> OwnedColumns<T> {
    /// Those from `first` on of the entity with these `names`.
    pub fn at(names: &'static [&'static str], first: usize, table: Option<u8>, nullable: bool) -> Self {
        OwnedColumns { names: &names[first..first + T::WIDTH], table, nullable: nullable || T::OPTIONAL, _marker: PhantomData }
    }

    fn columns(&self) -> <T::Owned as Owned>::Columns {
        T::Owned::columns_at(self.names, self.table, self.nullable)
    }
}

impl<T> Clone for OwnedColumns<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for OwnedColumns<T> {}

impl<T> fmt::Debug for OwnedColumns<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedColumns").field("names", &self.names).field("table", &self.table).finish()
    }
}

/// The columns of a variant with named fields.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Part<C>(pub C);

/// What a path in a query closure goes through before its last name: a navigation to one entity, as in
/// `p.blog.name`, an owned field, as in `o.address.city`, or a JSON document, as in `p.details.views`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no columns for a query closure to use",
    label = "this is no navigation to one entity, no owned field, and no `Json<T>` of a `T` that derives `JsonType`",
    note = "`p.blog.name` needs a field `blog` of type `Option<Blog>` or `Blog`; a `Vec<Post>` is a query of its rows, as in `b.posts.where_(|p| p.stars > 3).any()`",
    note = "`p.details.views` needs a field `details` of type `Json<Details>`, and `#[derive(JsonType)]` on `Details`"
)]
pub trait Reach {
    type Columns;

    fn reach<R: Through>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R;
}

impl<N: OneRelated> Reach for N {
    type Columns = <N::Entity as super::Entity>::Columns;

    fn reach<R: Through>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R {
        let (table, hop) = self.hop();
        take(&<N::Entity as super::Entity>::columns()).through(table, hop)
    }
}

impl<T: OwnedField> Reach for OwnedColumns<T> {
    type Columns = <T::Owned as Owned>::Columns;

    fn reach<R: Through>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R {
        take(&self.columns())
    }
}

impl<C> Reach for Part<C> {
    type Columns = C;

    fn reach<R: Through>(&self, take: impl FnOnce(&C) -> R) -> R {
        take(&self.0)
    }
}

/// What a path goes through before the column that `set` changes: only what belongs to the entity itself.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`set` changes a column of the entity itself",
    label = "this belongs to a related entity",
    note = "to change a column of a related entity, update the table of that one"
)]
pub trait Own {
    type Columns;

    fn own<R>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R;
}

impl<T: OwnedField> Own for OwnedColumns<T> {
    type Columns = <T::Owned as Owned>::Columns;

    fn own<R>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R {
        take(&self.columns())
    }
}

impl<C> Own for Part<C> {
    type Columns = C;

    fn own<R>(&self, take: impl FnOnce(&C) -> R) -> R {
        take(&self.0)
    }
}

/// What tells whether there is an owned value: `o.billing == None`.
#[doc(hidden)]
pub struct OwnedValue<T>(PhantomData<fn() -> T>);

impl<T: Owned> IntoExpr for OwnedColumns<Option<T>> {
    type Type = Option<OwnedValue<T>>;

    fn into_expr(self) -> Expr<Self::Type> {
        let name = self.names[const { marker::<T>() }];
        Expr::new(Node::Column { table: self.table, name, kind: super::ValueKind::Plain, store: super::StoreType::Unknown, nullable: true })
    }
}

/// What `matches!` compares with a value in a pattern: a column, or an enum by its variant.
#[doc(hidden)]
#[diagnostic::on_unimplemented(message = "a pattern with a `{V}` does not fit `{Self}` in a query")]
pub trait Is<V: ?Sized> {
    fn is(&self, value: &V) -> Expr<bool>;
}

impl<T, V: SqlValue<T> + ?Sized> Is<V> for Column<T> {
    fn is(&self, value: &V) -> Expr<bool> {
        super::macro_support::eq((*self).into_expr(), Expr::new(Node::Value(value.to_value())))
    }
}

impl<T: OwnedField> Is<T::Owned> for OwnedColumns<T> {
    fn is(&self, value: &T::Owned) -> Expr<bool> {
        variant_column(self.names, self.table, self.nullable).is(value.variant())
    }
}

/// The same for `Some(value)`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(message = "a pattern with `Some` of a `{V}` does not fit `{Self}` in a query")]
pub trait IsSome<V: ?Sized> {
    fn is_some(&self, value: &V) -> Expr<bool>;
}

impl<T, V: SqlValue<T> + ?Sized> IsSome<V> for Column<Option<T>> {
    fn is_some(&self, value: &V) -> Expr<bool> {
        super::macro_support::eq((*self).into_expr(), Expr::new(Node::Value(value.to_value())))
    }
}

impl<T: Owned> IsSome<T> for OwnedColumns<Option<T>> {
    fn is_some(&self, value: &T) -> Expr<bool> {
        self.is(value)
    }
}

/// The column of an enum that tells the variant.
pub fn variant_column(names: &'static [&'static str], table: Option<u8>, nullable: bool) -> Column<String> {
    Column::new(names[0]).in_table(table).or_missing(nullable)
}

// The columns of an entity with owned fields are put together when the program is compiled.

/// Columns whose names all start with that of a field.
#[doc(hidden)]
pub struct Columns {
    /// Empty for the columns that belong to no field but themselves.
    pub prefix: &'static str,
    pub names: &'static [&'static str],
    pub types: &'static [(&'static str, bool)],
    pub zeros: &'static [Option<&'static str>],
    pub stores: &'static [super::row::ColumnStore],
    /// Whether all of them can be `NULL`.
    pub optional: bool,
}

pub const fn count(lists: &[Columns]) -> usize {
    let (mut count, mut list) = (0, 0);
    while list < lists.len() {
        count += lists[list].names.len();
        list += 1;
    }
    count
}

/// The length of the name `name` after `prefix`, with a `_` between two that are not empty.
const fn length(prefix: &str, name: &str) -> usize {
    prefix.len() + name.len() + (!prefix.is_empty() && !name.is_empty()) as usize
}

/// The length of all names.
pub const fn size(lists: &[Columns]) -> usize {
    let (mut size, mut list) = (0, 0);
    while list < lists.len() {
        let Columns { prefix, names, .. } = &lists[list];
        let mut name = 0;
        while name < names.len() {
            size += length(prefix, names[name]);
            name += 1;
        }
        list += 1;
    }
    size
}

/// All names, one after the other.
pub const fn bytes<const SIZE: usize>(lists: &[Columns]) -> [u8; SIZE] {
    const fn add<const SIZE: usize>(mut bytes: [u8; SIZE], mut end: usize, text: &str) -> ([u8; SIZE], usize) {
        let text = text.as_bytes();
        let mut index = 0;
        while index < text.len() {
            bytes[end] = text[index];
            end += 1;
            index += 1;
        }
        (bytes, end)
    }

    let mut all = ([0; SIZE], 0);
    let mut list = 0;
    while list < lists.len() {
        let Columns { prefix, names, .. } = &lists[list];
        let mut name = 0;
        while name < names.len() {
            all = add(all.0, all.1, prefix);
            if !prefix.is_empty() && !names[name].is_empty() {
                all = add(all.0, all.1, "_");
            }
            all = add(all.0, all.1, names[name]);
            name += 1;
        }
        list += 1;
    }
    all.0
}

/// The names in `bytes`, which has them one after the other.
pub const fn names<const COUNT: usize>(lists: &[Columns], bytes: &'static [u8]) -> [&'static str; COUNT] {
    let mut all = [""; COUNT];
    let (mut rest, mut count, mut list) = (bytes, 0, 0);
    while list < lists.len() {
        let Columns { prefix, names, .. } = &lists[list];
        let mut name = 0;
        while name < names.len() {
            let (first, others) = rest.split_at(length(prefix, names[name]));
            all[count] = match std::str::from_utf8(first) {
                Ok(text) => text,
                Err(_) => panic!("names are text"),
            };
            rest = others;
            count += 1;
            name += 1;
        }
        list += 1;
    }
    all
}

pub const fn types<const COUNT: usize>(lists: &[Columns]) -> [(&'static str, bool); COUNT] {
    let mut all = [("", true); COUNT];
    let (mut count, mut list) = (0, 0);
    while list < lists.len() {
        let mut index = 0;
        while index < lists[list].types.len() {
            let (sql_type, nullable) = lists[list].types[index];
            all[count] = (sql_type, nullable || lists[list].optional);
            count += 1;
            index += 1;
        }
        list += 1;
    }
    all
}

pub const fn stores<const COUNT: usize>(lists: &[Columns]) -> [super::row::ColumnStore; COUNT] {
    let mut all = [(super::StoreType::Unknown, false); COUNT];
    let (mut count, mut list) = (0, 0);
    while list < lists.len() {
        let mut index = 0;
        while index < lists[list].stores.len() {
            all[count] = lists[list].stores[index];
            count += 1;
            index += 1;
        }
        list += 1;
    }
    all
}

pub const fn zeros<const COUNT: usize>(lists: &[Columns]) -> [Option<&'static str>; COUNT] {
    let mut all = [None; COUNT];
    let (mut count, mut list) = (0, 0);
    while list < lists.len() {
        let mut index = 0;
        while index < lists[list].zeros.len() {
            all[count] = lists[list].zeros[index];
            count += 1;
            index += 1;
        }
        list += 1;
    }
    all
}

/// Fails to compile when two columns have the same name, which has no case in SQLite.
pub const fn check_names(names: &[&str]) {
    let mut one = 0;
    while one < names.len() {
        let mut other = one + 1;
        while other < names.len() {
            assert!(!names[one].eq_ignore_ascii_case(names[other]), "two fields of the entity have a column of the same name: give one of them another with `column = \"...\"`");
            other += 1;
        }
        one += 1;
    }
}
