//! Functions the macros expand to. Not a stable API.

use std::marker::PhantomData;

use super::entity::HISTORY_TABLE;
use super::expr::{BinaryOp, Function, LikeKind, Node};
use super::{Column, Entity, Expr, FromRow, FromValue, IntoExpr, Number, NumberType, QueryModel, Queryable, RawSql, RowReader, Scalar, SqlValue, Value};

pub use super::entity::first_temporary_key;
pub use super::many_to_many::{ManyToMany, links, links_mut};
#[cfg(feature = "dbctx")]
pub use super::many_to_many::table_between;
pub use super::owned::{Columns, Is, IsSome, Own, OwnedColumns, OwnedField, Part, Reach, bytes, check_names, count, names, size, stores, types, unknown_variant, variant_column, variant_row, zeros};
pub use super::table_name::{between, length_between};
pub use super::navigation::{FoundRows, ManyRelated, Memory, OneRelated, RelatedKeys, RelatedVisitor, RelatedVisitorMut, Through};
#[cfg(feature = "json")]
pub use super::json::{Elements, JsonColumn, JsonPart, JsonPlace, variant_of_name};
#[cfg(feature = "dbctx")]
pub use super::filters::{ContextFilters, TableFilters};
#[cfg(feature = "dbctx")]
pub use super::schema::context_tables;

/// Panics for the name of the history, which no entity can take. In a constant, as
/// `#[derive(Entity)]` calls it, that is a compile error. Names have no case in SQLite.
pub const fn check_table_name(name: &str) {
    assert!(
        !name.eq_ignore_ascii_case(HISTORY_TABLE),
        "this table name is reserved for the history of the migrations, which `applied_migrations` returns"
    );
}

/// The type of a field that can hold a key of type `K`: the same type, or an `Option` of it.
#[diagnostic::on_unimplemented(
    message = "a foreign key of type `{Self}` cannot hold the key `{K}`",
    label = "the key it refers to is `{K}`",
    note = "a foreign key has the type of the key that it refers to, or an `Option` of it; `foreign_key(...)` on the struct lists the fields for a key of several"
)]
pub trait RefersTo<K> {}

impl<K> RefersTo<K> for K {}

impl<K> RefersTo<K> for Option<K> {}

/// The fields of a foreign key to a key of several fields, as a tuple.
pub struct Fields<T>(PhantomData<T>);

macro_rules! impl_refers_to {
    ($($field:ident $key:ident),+) => {
        impl<$($field: RefersTo<$key>, $key),+> RefersTo<($($key,)+)> for Fields<($($field,)+)> {}
    };
}

impl_refers_to!(F0 K0, F1 K1);
impl_refers_to!(F0 K0, F1 K1, F2 K2);
impl_refers_to!(F0 K0, F1 K1, F2 K2, F3 K3);

/// Compiles when fields of type `F` can hold a key of type `K`, as `#[derive(Entity)]` checks each
/// foreign key.
pub const fn assert_refers_to<F: RefersTo<K>, K>() {}

/// Compiles when a field of type `F` can hold the value of the field `_field` of the other entity.
pub fn refers_to_field<F: RefersTo<K>, K>(_field: &K) {}

/// The positions of the columns of `E` whose fields have these names.
pub const fn positions<E: super::EntityValues, const COUNT: usize>(names: [&str; COUNT]) -> [usize; COUNT] {
    let mut positions = [0; COUNT];
    let mut index = 0;
    while index < COUNT {
        let mut position = 0;
        while position < E::FIELDS.len() && !super::navigation::is_same(E::FIELDS[position], names[index]) {
            position += 1;
        }
        assert!(position < E::FIELDS.len(), "`principal_key` names a field that the other entity does not have as a column");
        positions[index] = position;
        index += 1;
    }
    positions
}

/// Sets the field of a foreign key to `key`, when it fits the type of the field.
pub fn set_foreign_key<T: FromRow>(field: &mut T, key: Value) {
    if let Ok(key) = T::from_row(&mut RowReader::new(vec![key])) {
        *field = key;
    }
}

/// The constant of an entity with tables between it and others. Only a context creates tables.
#[cfg(feature = "dbctx")]
#[macro_export]
#[doc(hidden)]
macro_rules! __tables_between {
    ($($marker:ty),*) => {
        const TABLES_BETWEEN: &'static [fn() -> $crate::query::TableSchema] = &[$($crate::query::macro_support::table_between::<$marker>),*];
    };
}

#[cfg(not(feature = "dbctx"))]
#[macro_export]
#[doc(hidden)]
macro_rules! __tables_between {
    ($($marker:ty),*) => {};
}

pub use crate::__tables_between as tables_between;

/// The value of a field that stands for "not set", so that the database uses the default of its column, as
/// `default(T)` does in Entity Framework.
#[diagnostic::on_unimplemented(
    message = "no value of `{Self}` stands for \"not set\", which a column with a default needs",
    note = "say which one does with `sentinel = ...`, or make the field an `Option`"
)]
pub trait Unset: Sized {
    fn unset() -> Self;
}

#[diagnostic::do_not_recommend]
impl<T: Default> Unset for T {
    fn unset() -> Self {
        T::default()
    }
}

/// The value of a column of type `T` that `#[entity(default = ...)]` or `sentinel = ...` gives.
pub fn given_value<T, V: SqlValue<T> + ?Sized>(value: &V) -> Value {
    value.to_value()
}

/// The `value` that the database made, as a field of type `T` has it: a flag instead of a number.
pub fn read_made<T: FromRow + SqlValue<T>>(value: Value) -> Result<Value, super::QueryError> {
    T::from_row(&mut RowReader::new(vec![value])).map(|value| value.to_value())
}

/// What the column of an enum holds that is stored as its number, one of `numbers`: an `int`, as in Entity Framework,
/// unless one is too large for it.
pub const fn enum_store(numbers: &[i128]) -> super::StoreType {
    let mut index = 0;
    while index < numbers.len() {
        if numbers[index] < i32::MIN as i128 || numbers[index] > i32::MAX as i128 {
            return super::StoreType::Int64;
        }
        index += 1;
    }
    super::StoreType::Int32
}

/// Panics for the number of an enum's variant that an integer column cannot hold. In a constant,
/// as `#[derive(DbEnum)]` calls it, that is a compile error.
pub const fn check_variant_number(number: i128) {
    assert!(number >= i64::MIN as i128 && number <= i64::MAX as i128, "the number of this variant does not fit a column, which holds 64 bits with a sign");
}

/// The position in `numbers` of the variant that `value` is the number of.
pub fn variant_of_number(value: &Value, numbers: &[i128]) -> Option<usize> {
    let Value::Int(number) = value else {
        return None;
    };
    numbers.iter().position(|found| *found == i128::from(*number))
}

/// The position in `names` of the variant that `value` is the name of, read as Entity Framework
/// reads the enum of a `HasConversion<string>()`: also in other letter case, or as the number that
/// the column held before it held names. An empty text is `0`: its migration that adds a required
/// column gives the rows of the table one.
pub fn variant_of_text(value: &Value, numbers: &[i128], names: &[&str]) -> Option<usize> {
    let Value::Text(text) = value else {
        return variant_of_number(value, numbers);
    };
    let trimmed = text.trim();
    if let Some(position) = names.iter().position(|name| name == text || *name == trimmed) {
        return Some(position);
    }
    let lower = trimmed.to_lowercase();
    names.iter().position(|name| name.to_lowercase() == lower).or_else(|| {
        let number = if trimmed.is_empty() { 0 } else { trimmed.parse().ok()? };
        numbers.iter().position(|found| *found == number)
    })
}

/// What `{}` in `sql!` takes: a value, which becomes a parameter, or other SQL, which becomes a part
/// of the text with its own parameters. `M` keeps the two apart.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is neither a value nor SQL that `sql!` can take",
    note = "SQL has no parameter for a list: filter with `list.contains(&u.id)` in `where_`, also after `from_sql`"
)]
pub trait SqlArgument<M> {
    fn sql(&self) -> RawSql;
}

impl<T, V: SqlValue<T> + ?Sized> SqlArgument<T> for V {
    fn sql(&self) -> RawSql {
        RawSql::param(self.to_value())
    }
}

pub struct Spliced;

impl SqlArgument<Spliced> for RawSql {
    fn sql(&self) -> RawSql {
        self.clone()
    }
}

impl SqlArgument<Spliced> for &RawSql {
    fn sql(&self) -> RawSql {
        (*self).clone()
    }
}

pub fn sql<const N: usize>(pieces: [RawSql; N]) -> RawSql {
    RawSql::concat(pieces)
}

pub fn sql_text(text: &'static str) -> RawSql {
    RawSql::trusted(text)
}

pub fn sql_argument<M, V: SqlArgument<M> + ?Sized>(argument: &V) -> RawSql {
    argument.sql()
}

/// A parameter of a query closure that is a column itself, as for the values of `sql_query`.
#[diagnostic::on_unimplemented(message = "a query closure cannot use the whole entity; name a column such as `u.name`", label = "this is every column of a row, not a value")]
pub trait Parameter {
    type Type;

    fn column(&self) -> Expr<Self::Type>;
}

impl<T> Parameter for Column<T> {
    type Type = T;

    fn column(&self) -> Expr<T> {
        self.into_expr()
    }
}

pub fn parameter<P: Parameter>(parameter: &P) -> Expr<P::Type> {
    parameter.column()
}

fn boxed<T>(expr: Expr<T>) -> Box<Node> {
    Box::new(expr.into_node())
}

fn binary<T, R>(op: BinaryOp, left: Expr<T>, right: Expr<T>) -> Expr<R> {
    Expr::new(Node::Binary(op, boxed(left), boxed(right)))
}

/// What a query closure can use beside its columns: a value, which becomes a parameter, or a query of
/// one value, which becomes a subquery. `M` keeps the two apart.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a value for a column of type `{T}`",
    note = "an enum is one with `#[derive(DbEnum)]`, and a type of your own when it implements `SqlValue`",
    note = "a set of flags is compared with a set: `BitFlags::from(flag)`",
    note = "a query in a closure returns one value, not a row: `db.post.select(|p| p.title).first_or_default()`"
)]
pub trait Operand<T, M> {
    fn operand(&self) -> Expr<T>;
}

pub struct Captured;

#[diagnostic::do_not_recommend]
impl<T, V: SqlValue<T> + ?Sized> Operand<T, Captured> for V {
    fn operand(&self) -> Expr<T> {
        Expr::new(Node::Value(self.to_value()))
    }
}

pub struct Subquery;

#[diagnostic::do_not_recommend]
impl<R: OneValue, S> Operand<R::Type, Subquery> for Scalar<R, S> {
    fn operand(&self) -> Expr<R::Type> {
        Expr::new(self.to_node())
    }
}

#[diagnostic::do_not_recommend]
impl<R: OneValue, S> Operand<R::Type, Subquery> for &Scalar<R, S> {
    fn operand(&self) -> Expr<R::Type> {
        (**self).operand()
    }
}

/// What a query can return as a subquery. `NULL` stands for a missing row and for a missing value: SQL
/// does not tell them apart, nor does C#.
pub trait OneValue {
    type Type;
}

impl<T: FromValue> OneValue for T {
    type Type = T;
}

impl<T: FromValue> OneValue for Option<T> {
    type Type = Self;
}

impl<T: FromValue> OneValue for Option<Option<T>> {
    type Type = Option<T>;
}

pub fn value<T, M, V: Operand<T, M> + ?Sized>(value: &V) -> Expr<T> {
    value.operand()
}

/// An expression of the closure around the one that uses it.
pub fn outer<T>(expr: Expr<T>) -> Expr<T> {
    Expr::new(Node::Outer(boxed(expr)))
}

/// What `take` chooses of the entity that a navigation such as `p.blog` leads to, or of an owned field such as
/// `o.address`.
pub fn navigate<N: Reach, R: Through>(place: &N, take: impl FnOnce(&N::Columns) -> R) -> R {
    place.reach(take)
}

/// `p.tags[0]`, an element of a list in a document.
#[cfg(feature = "json")]
pub fn element<L: Elements>(list: &L, index: usize) -> JsonColumn<L::Element> {
    list.element(index)
}

/// The same for the column that `set` changes, which is one of the entity itself.
pub fn own<N: Own, R>(place: &N, take: impl FnOnce(&N::Columns) -> R) -> R {
    place.own(take)
}

/// Whether the column or the enum in `place` is `value`, for a pattern in `matches!`.
pub fn is<V: ?Sized>(place: &impl Is<V>, value: &V) -> Expr<bool> {
    place.is(value)
}

/// The same for `Some(value)`.
pub fn is_some_of<V: ?Sized>(place: &impl IsSome<V>, value: &V) -> Expr<bool> {
    place.is_some(value)
}

/// How to find the entities of a navigation such as `b.posts`.
pub fn related<N: ManyRelated>(navigation: &N) -> N::Rows {
    navigation.rows()
}

/// The query of these entities, `depth` closures inside of the one whose parameter has them.
pub fn related_rows<K: FoundRows>(rows: K, depth: usize) -> Queryable<K::Row> {
    rows.into_query(depth)
}

pub fn null<T>() -> Expr<Option<T>> {
    Expr::new(Node::Value(Value::Null))
}

/// `Some(value)`: the value where a nullable one is expected, which SQL does not distinguish.
pub fn some<T>(value: Expr<T>) -> Expr<Option<T>> {
    Expr::new(value.into_node())
}

pub fn eq<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Eq, left, right)
}

pub fn ne<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Ne, left, right)
}

pub fn lt<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Lt, left, right)
}

pub fn le<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Le, left, right)
}

pub fn gt<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Gt, left, right)
}

pub fn ge<T>(left: Expr<T>, right: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Ge, left, right)
}

pub fn and(left: Expr<bool>, right: Expr<bool>) -> Expr<bool> {
    binary(BinaryOp::And, left, right)
}

pub fn or(left: Expr<bool>, right: Expr<bool>) -> Expr<bool> {
    binary(BinaryOp::Or, left, right)
}

pub fn not(operand: Expr<bool>) -> Expr<bool> {
    Expr::new(Node::Not(boxed(operand)))
}

/// What `+` takes in a query: numbers, which it adds, and texts, which it joins. SQL has an operator
/// for each, and the one for numbers takes a text such as `Eve` for `0`.
#[diagnostic::on_unimplemented(
    message = "`+` adds numbers and joins texts in a query, but `{Self}` is neither",
    note = "a type of your own that wraps a number implements `linqrs::query::Number`"
)]
pub trait Plus {
    fn plus(left: Node, right: Node) -> Node;
}

impl<T: Number> Plus for T {
    fn plus(left: Node, right: Node) -> Node {
        Node::Binary(BinaryOp::Add, Box::new(left), Box::new(right))
    }
}

impl Plus for String {
    fn plus(left: Node, right: Node) -> Node {
        let texts = [left, right].into_iter().flat_map(|node| match node {
            Node::Function(Function::Concat, texts) => texts,
            node => vec![node],
        });
        Node::Function(Function::Concat, texts.collect())
    }
}

impl<T: Plus> Plus for Option<T> {
    fn plus(left: Node, right: Node) -> Node {
        T::plus(left, right)
    }
}

/// What `+` takes on its right after a `Self`: the same type, or a duration after a date.
#[diagnostic::on_unimplemented(
    message = "a query cannot add `{R}` to `{Self}`",
    note = "`+` adds numbers, joins texts, and adds a `time::Duration` to a date or time of the crate `time`",
    note = "a type of your own that wraps a number implements `linqrs::query::Number`",
    note = "calculate with an `Option` of a date after `unwrap`, as in `p.sent_at.unwrap() + Duration::days(7)`, which is `NULL` without a value"
)]
pub trait PlusWith<R> {
    type Output;

    fn plus(left: Node, right: Node) -> Node;
}

impl<T: Plus> PlusWith<T> for T {
    type Output = T;

    fn plus(left: Node, right: Node) -> Node {
        <T as Plus>::plus(left, right)
    }
}

pub fn add<L: PlusWith<R>, R>(left: Expr<L>, right: Expr<R>) -> Expr<L::Output> {
    Expr::new(L::plus(left.into_node(), right.into_node()))
}

/// The same when only the right side tells the type, as in `"Dr. " + u.name`.
pub fn add_to<T: Plus>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    Expr::new(<T as Plus>::plus(left.into_node(), right.into_node()))
}

/// What the other operators of numbers and their functions take. SQL would take a text for a number
/// there too.
#[diagnostic::on_unimplemented(
    message = "a query calculates with numbers, and `{Self}` is none",
    note = "a type of your own that wraps a number implements `linqrs::query::Number`"
)]
pub trait Arithmetic {}

impl<T: Number> Arithmetic for T {}

impl<T: Number> Arithmetic for Option<T> {}

/// What `-` takes on its right after a `Self`: the same type, or a duration after a date.
#[diagnostic::on_unimplemented(
    message = "a query cannot subtract `{R}` from `{Self}`",
    note = "`-` subtracts numbers, and a `time::Duration` or another date or time from one of the crate `time`",
    note = "a type of your own that wraps a number implements `linqrs::query::Number`",
    note = "calculate with an `Option` of a date after `unwrap`, as in `p.ended.unwrap() - p.started`, which is `NULL` without a value"
)]
pub trait MinusWith<R> {
    type Output;

    fn minus(left: Node, right: Node) -> Node;
}

impl<T: Arithmetic> MinusWith<T> for T {
    type Output = T;

    fn minus(left: Node, right: Node) -> Node {
        Node::Binary(BinaryOp::Sub, Box::new(left), Box::new(right))
    }
}

pub fn sub<L: MinusWith<R>, R>(left: Expr<L>, right: Expr<R>) -> Expr<L::Output> {
    Expr::new(L::minus(left.into_node(), right.into_node()))
}

/// The same when only the right side tells the type, as in `now - p.created_at`.
pub fn sub_from<T: MinusWith<T>>(left: Expr<T>, right: Expr<T>) -> Expr<T::Output> {
    sub(left, right)
}

pub fn mul<T: Arithmetic>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Mul, left, right)
}

pub fn div<T: Arithmetic>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Div, left, right)
}

pub fn rem<T: Arithmetic>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::Rem, left, right)
}

pub fn neg<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    Expr::new(Node::Neg(boxed(operand)))
}

pub(crate) fn like(target: Expr<String>, pattern: Expr<String>, kind: LikeKind) -> Expr<bool> {
    Expr::new(Node::Like {
        target: boxed(target),
        pattern: boxed(pattern),
        kind,
    })
}

pub fn starts_with(target: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    like(target, pattern, LikeKind::StartsWith)
}

pub fn ends_with(target: Expr<String>, pattern: Expr<String>) -> Expr<bool> {
    like(target, pattern, LikeKind::EndsWith)
}

/// What `contains` and `is_empty` ask of a text or of a set of flags.
#[diagnostic::on_unimplemented(
    message = "`contains` and `is_empty` ask about a text, a set of flags or a list in a JSON document, not about `{Self}`",
    note = "a list in a column is a `Json<Vec<T>>`, with the feature `json`",
    note = "a set of flags is `BitFlags` of the crate `enumflags2`, with the feature `enumflags2`"
)]
pub trait Contains: Sized {
    fn contains(target: Node, part: Node) -> Node;

    /// The value without anything in it.
    fn empty() -> Value;
}

impl Contains for String {
    fn contains(target: Node, part: Node) -> Node {
        Node::Like {
            target: Box::new(target),
            pattern: Box::new(part),
            kind: LikeKind::Contains,
        }
    }

    fn empty() -> Value {
        Value::Text(String::new())
    }
}

pub fn contains<T: Contains>(target: Expr<T>, part: Expr<T>) -> Expr<bool> {
    Expr::new(T::contains(target.into_node(), part.into_node()))
}

pub fn is_empty<T: Contains>(operand: Expr<T>) -> Expr<bool> {
    binary(BinaryOp::Eq, operand, Expr::new(Node::Value(T::empty())))
}

/// What a closure writes beside a `T` in `contains`, `intersects`, `&` and `|`: a value of `T`,
/// or one flag for a set of flags, as the methods and operators of `BitFlags` take both.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a value that a query can use beside a `{T}`")]
pub trait PartOf<T> {
    fn part(&self) -> Expr<T>;
}

impl<V: SqlValue<String> + ?Sized> PartOf<String> for V {
    fn part(&self) -> Expr<String> {
        value(self)
    }
}

pub fn part<T, V: PartOf<T> + ?Sized>(value: &V) -> Expr<T> {
    value.part()
}

/// Types whose bits `&` and `|` combine: the integers, and the sets of flags of `enumflags2`.
#[diagnostic::on_unimplemented(
    message = "`&` and `|` combine integers and sets of flags in a query, not `{Self}`",
    note = "conditions are combined with `&&` and `||`"
)]
pub trait Bits {}

macro_rules! impl_bits {
    ($($ty:ty),*) => {
        $(
            impl Bits for $ty {}

            impl<V: SqlValue<$ty> + ?Sized> PartOf<$ty> for V {
                fn part(&self) -> Expr<$ty> {
                    value(self)
                }
            }
        )*
    };
}

impl_bits!(i8, i16, i32, i64, u8, u16, u32, u64, usize);

pub fn bit_and<T: Bits>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::BitAnd, left, right)
}

pub fn bit_or<T: Bits>(left: Expr<T>, right: Expr<T>) -> Expr<T> {
    binary(BinaryOp::BitOr, left, right)
}

#[cfg(feature = "enumflags2")]
pub use super::flags::intersects;

pub(crate) fn call<T>(function: Function, args: Vec<Node>) -> Expr<T> {
    Expr::new(Node::Function(function, args))
}

pub fn to_lowercase(operand: Expr<String>) -> Expr<String> {
    call(Function::Lower, vec![operand.into_node()])
}

pub fn to_uppercase(operand: Expr<String>) -> Expr<String> {
    call(Function::Upper, vec![operand.into_node()])
}

/// What has a length: a text, and a list in a JSON document.
#[diagnostic::on_unimplemented(message = "a query cannot ask for the length of `{Self}`", note = "a text and a `Json<Vec<T>>` have one")]
pub trait Length {
    fn length(operand: Node) -> Node;
}

impl Length for String {
    fn length(operand: Node) -> Node {
        Node::Function(Function::Length, vec![operand])
    }
}

pub fn len<T: Length>(operand: Expr<T>) -> Expr<usize> {
    Expr::new(T::length(operand.into_node()))
}

pub fn trim(operand: Expr<String>) -> Expr<String> {
    call(Function::Trim, vec![operand.into_node()])
}

pub fn trim_start(operand: Expr<String>) -> Expr<String> {
    call(Function::TrimStart, vec![operand.into_node()])
}

pub fn trim_end(operand: Expr<String>) -> Expr<String> {
    call(Function::TrimEnd, vec![operand.into_node()])
}

pub fn replace(operand: Expr<String>, from: Expr<String>, to: Expr<String>) -> Expr<String> {
    call(Function::Replace, vec![operand.into_node(), from.into_node(), to.into_node()])
}

pub fn abs<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    call(Function::Abs, vec![operand.into_node()])
}

pub fn round<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    call(Function::Round, vec![operand.into_node()])
}

pub fn floor<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    call(Function::Floor, vec![operand.into_node()])
}

pub fn ceil<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    call(Function::Ceiling, vec![operand.into_node()])
}

pub fn sqrt<T: Arithmetic>(operand: Expr<T>) -> Expr<T> {
    call(Function::Sqrt, vec![operand.into_node()])
}

/// What `exp`, `ln` and the trigonometric functions take.
#[diagnostic::on_unimplemented(message = "this function is one of an `f64`, not of `{Self}`", note = "convert the number first, as in `(u.age as f64).ln()`")]
pub trait Floating {}

impl Floating for f64 {}
impl Floating for Option<f64> {}

/// What `signum` takes: the numbers whose sign is 0 for a 0, as in SQL. That of an `f64` is 1 or -1 in Rust.
#[diagnostic::on_unimplemented(message = "a query has no `signum` for `{Self}`", note = "it is for integers with a sign and for decimals: compare an `f64` with 0")]
pub trait Signed {}

macro_rules! impl_signed {
    ($($ty:ty),+) => { $(impl Signed for $ty {} impl Signed for Option<$ty> {})+ };
}

impl_signed!(i8, i16, i32, i64);
#[cfg(feature = "rust_decimal")]
impl_signed!(rust_decimal::Decimal);

/// What `min` and `max` compare: a missing value would be the smallest one in Rust, and make the result missing in SQL.
#[diagnostic::on_unimplemented(message = "a query has no `min` and `max` of two `{Self}`", note = "they are for numbers, dates and times that are no `Option`")]
pub trait Ranked {}

impl<T: Number> Ranked for T {}

macro_rules! functions {
    ($($name:ident($($more:ident),*) of $bound:ident = $function:ident;)+) => {
        $(
            pub fn $name<T: $bound>(operand: Expr<T> $(, $more: Expr<T>)*) -> Expr<T> {
                call(Function::$function, vec![operand.into_node() $(, $more.into_node())*])
            }
        )+
    };
}

functions! {
    trunc() of Arithmetic = Truncate;
    signum() of Signed = Sign;
    exp() of Floating = Exp;
    ln() of Floating = Ln;
    log10() of Floating = Log10;
    sin() of Floating = Sin;
    cos() of Floating = Cos;
    tan() of Floating = Tan;
    asin() of Floating = Asin;
    acos() of Floating = Acos;
    atan() of Floating = Atan;
    atan2(other) of Floating = Atan2;
    least(other) of Ranked = Least;
    greatest(other) of Ranked = Greatest;
}

/// `text.find(part)`, counted in characters.
pub fn find(operand: Expr<String>, part: Expr<String>) -> Expr<Option<usize>> {
    call(Function::Find, vec![operand.into_node(), part.into_node()])
}

pub fn powi<T: Arithmetic>(base: Expr<T>, exponent: Expr<i32>) -> Expr<T> {
    call(Function::Power, vec![base.into_node(), exponent.into_node()])
}

pub fn powf<T: Arithmetic>(base: Expr<T>, exponent: Expr<T>) -> Expr<T> {
    call(Function::Power, vec![base.into_node(), exponent.into_node()])
}

#[cfg(feature = "time")]
pub use dates::*;

/// The methods of the types of the crate `time`.
#[cfg(feature = "time")]
mod dates {
    use time::{Date, Duration, Month, OffsetDateTime, PlainDateTime, Time, UtcDateTime, Weekday};

    use super::{AsNumber, MinusWith, Plus, PlusWith, Ranked, call};
    use crate::query::expr::{DateMath, DatePart, DurationUnit, Function, Node};
    use crate::query::{Expr, FromValue, NumberType, StoreType};

    /// Types with a date, whose year, month and days a query can take.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` has no date that a query can take apart",
        note = "`year`, `month`, `day`, `ordinal` and `weekday` are of a `Date`, `PlainDateTime`, `UtcDateTime` or `OffsetDateTime` of the crate `time`",
        note = "take a part of an `Option` after `unwrap`, as in `p.sent_at.unwrap().year()`, which is `NULL` without a value"
    )]
    pub trait HasDate: FromValue {}

    /// Types with a time, whose hour and smaller parts a query can take.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` has no time that a query can take apart",
        note = "`hour`, `minute`, `second` and the parts of a second are of a `Time`, `PlainDateTime`, `UtcDateTime` or `OffsetDateTime` of the crate `time`",
        note = "take a part of an `Option` after `unwrap`, as in `p.sent_at.unwrap().hour()`, which is `NULL` without a value"
    )]
    pub trait HasTime {}

    /// Types with both, which `date` and `time` separate.
    #[diagnostic::on_unimplemented(
        message = "`{Self}` is not a date and time that a query can take apart",
        note = "`date` and `time` are of a `PlainDateTime`, `UtcDateTime` or `OffsetDateTime` of the crate `time`",
        note = "take a part of an `Option` after `unwrap`, as in `p.sent_at.unwrap().date()`, which is `NULL` without a value"
    )]
    pub trait HasBoth {}

    macro_rules! impl_parts {
        ($has:ident: $($ty:ty),+) => { $(impl $has for $ty {})+ };
    }

    impl_parts!(Ranked: Date, Time, PlainDateTime, UtcDateTime, OffsetDateTime, Duration);
    impl_parts!(HasDate: Date, PlainDateTime, UtcDateTime, OffsetDateTime);
    impl_parts!(HasTime: Time, PlainDateTime, UtcDateTime, OffsetDateTime);
    impl_parts!(HasBoth: PlainDateTime, UtcDateTime, OffsetDateTime);

    macro_rules! parts {
        ($($name:ident($has:ident) -> $ty:ty = $part:ident;)+) => {
            $(
                pub fn $name<T: $has>(operand: Expr<T>) -> Expr<$ty> {
                    call(Function::DatePart(DatePart::$part), vec![operand.into_node()])
                }
            )+
        };
    }

    parts! {
        year(HasDate) -> i32 = Year;
        month(HasDate) -> Month = Month;
        day(HasDate) -> u8 = Day;
        ordinal(HasDate) -> u16 = Ordinal;
        weekday(HasDate) -> Weekday = Weekday;
        hour(HasTime) -> u8 = Hour;
        minute(HasTime) -> u8 = Minute;
        second(HasTime) -> u8 = Second;
        millisecond(HasTime) -> u16 = Millisecond;
        microsecond(HasTime) -> u32 = Microsecond;
        nanosecond(HasTime) -> u32 = Nanosecond;
        date(HasBoth) -> Date = Date;
        time(HasBoth) -> Time = Time;
    }

    fn math<T: FromValue>(math: DateMath, left: Node, right: Node) -> Node {
        Node::Function(Function::DateMath(math, T::STORE), vec![left, right])
    }

    macro_rules! impl_math {
        ($($ty:ty),+) => {
            $(
                impl PlusWith<Duration> for $ty {
                    type Output = $ty;

                    fn plus(left: Node, right: Node) -> Node {
                        math::<$ty>(DateMath::After, left, right)
                    }
                }

                impl MinusWith<Duration> for $ty {
                    type Output = $ty;

                    fn minus(left: Node, right: Node) -> Node {
                        math::<$ty>(DateMath::Before, left, right)
                    }
                }

                impl MinusWith<$ty> for $ty {
                    type Output = Duration;

                    fn minus(left: Node, right: Node) -> Node {
                        math::<$ty>(DateMath::Between, left, right)
                    }
                }
            )+
        };
    }

    impl_math!(Date, Time, PlainDateTime, UtcDateTime, OffsetDateTime);

    impl Plus for Duration {
        fn plus(left: Node, right: Node) -> Node {
            math::<Duration>(DateMath::AddDurations, left, right)
        }
    }

    impl MinusWith<Duration> for Duration {
        type Output = Duration;

        fn minus(left: Node, right: Node) -> Node {
            math::<Duration>(DateMath::SubtractDurations, left, right)
        }
    }

    /// What `Duration::days` and its like take: an integer column of any size.
    #[diagnostic::on_unimplemented(message = "a query makes a `Duration` of an integer, and `{Self}` is none")]
    pub trait Integer {}

    macro_rules! impl_integer {
        ($($ty:ty),+) => { $(impl Integer for $ty {})+ };
    }

    impl_integer!(i8, i16, i32, i64, u8, u16, u32);

    macro_rules! units {
        ($($of:ident $whole:ident $unit:ident;)+) => {
            $(
                /// `Duration` of a number of units that a column has.
                pub fn $of<T: Integer>(number: Expr<T>) -> Expr<Duration> {
                    call(Function::DateMath(DateMath::Of(DurationUnit::$unit), StoreType::Duration), vec![number.into_node()])
                }

                pub fn $whole(operand: Expr<Duration>) -> Expr<i64> {
                    call(Function::DateMath(DateMath::Whole(DurationUnit::$unit), StoreType::Duration), vec![operand.into_node()])
                }
            )+
        };
    }

    units! {
        duration_weeks whole_weeks Week;
        duration_days whole_days Day;
        duration_hours whole_hours Hour;
        duration_minutes whole_minutes Minute;
        duration_seconds whole_seconds Second;
    }

    pub fn duration_milliseconds<T: Integer>(number: Expr<T>) -> Expr<Duration> {
        call(Function::DateMath(DateMath::Of(DurationUnit::Millisecond), StoreType::Duration), vec![number.into_node()])
    }

    pub fn duration_microseconds<T: Integer>(number: Expr<T>) -> Expr<Duration> {
        call(Function::DateMath(DateMath::Of(DurationUnit::Microsecond), StoreType::Duration), vec![number.into_node()])
    }

    pub fn as_seconds_f64(operand: Expr<Duration>) -> Expr<f64> {
        call(Function::DateMath(DateMath::Seconds, StoreType::Duration), vec![operand.into_node()])
    }

    /// `p.created_at.month() as i32`.
    impl AsNumber for Month {
        const TYPE: NumberType = NumberType::Integer;
    }
}

/// What `as` converts: a number, or an enum that is stored as one.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a number that a query can convert",
    note = "convert an `Option` after `unwrap_or`, as in `u.age.unwrap_or(0) as f64`",
    note = "an enum that derives `DbEnum` is a number, unless `#[db_enum(text)]` stores its name"
)]
pub trait AsNumber {
    const TYPE: NumberType;
}

impl<T: Number> AsNumber for T {
    const TYPE: NumberType = <T as Number>::TYPE;
}

/// `operand as T`.
pub fn cast<F: AsNumber, T: Number>(operand: Expr<F>) -> Expr<T> {
    Expr::new(Node::Cast {
        operand: boxed(operand),
        from: F::TYPE,
        to: <T as Number>::TYPE,
    })
}

/// What `T::from` converts: a number, or a month of the crate `time`. For an enum, `From` can do anything.
#[diagnostic::on_unimplemented(message = "`{Self}` is not a number that a query can convert with `from`", note = "an enum that is stored as a number is converted with `as`")]
pub trait Lossless: AsNumber {}

impl<T: Number> Lossless for T {}

#[cfg(feature = "time")]
impl Lossless for time::Month {}

/// `T::from(operand)`, for the types that Rust converts without loss.
pub fn from<F: Lossless, T: Number + From<F>>(operand: Expr<F>) -> Expr<T> {
    cast(operand)
}

/// The value of an `Option`, like `.Value` in Entity Framework: `NULL` stays `NULL`.
pub fn unwrap<T>(operand: Expr<Option<T>>) -> Expr<T> {
    Expr::new(operand.into_node())
}

pub fn unwrap_or<T>(operand: Expr<Option<T>>, fallback: Expr<T>) -> Expr<T> {
    Expr::new(Node::Coalesce(boxed(operand), boxed(fallback)))
}

/// `if condition { then } else { otherwise }`. An `else if` chain becomes one `CASE`.
pub fn case<T>(condition: Expr<bool>, then: Expr<T>, otherwise: Expr<T>) -> Expr<T> {
    let mut branches = vec![(condition.into_node(), then.into_node())];
    let otherwise = match otherwise.into_node() {
        Node::Case { branches: nested, otherwise } => {
            branches.extend(nested);
            otherwise
        }
        node => Box::new(node),
    };
    Expr::new(Node::Case { branches, otherwise })
}

pub fn is_none<T>(operand: Expr<Option<T>>) -> Expr<bool> {
    Expr::new(Node::IsNull {
        target: boxed(operand),
        negated: false,
    })
}

pub fn is_some<T>(operand: Expr<Option<T>>) -> Expr<bool> {
    Expr::new(Node::IsNull {
        target: boxed(operand),
        negated: true,
    })
}

/// What `contains` looks among: the values of a list, or the rows of a query. `M` keeps the two apart.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no values of type `{T}`",
    note = "a query has them when it selects one column of that type: `db.post.select(|p| p.blog_id).contains(&b.id)`",
    note = "values that can be missing are compared with `Some`: `contains(&Some(b.id))`"
)]
pub trait Candidates<T, M> {
    fn among(self, target: Node) -> Node;
}

#[diagnostic::do_not_recommend]
impl<'a, T, V, I> Candidates<T, V> for I
where
    V: SqlValue<T> + 'a,
    I: IntoIterator<Item = &'a V>,
{
    fn among(self, target: Node) -> Node {
        Node::In {
            target: Box::new(target),
            values: self.into_iter().map(SqlValue::to_value).collect(),
        }
    }
}

/// The rows of a query of one column.
pub struct Rows<R> {
    model: QueryModel,
    _type: PhantomData<fn() -> R>,
}

#[diagnostic::do_not_recommend]
impl<R> Candidates<R, Subquery> for Rows<R> {
    fn among(self, target: Node) -> Node {
        Node::InQuery {
            target: Box::new(target),
            query: Box::new(self.model),
        }
    }
}

/// Gives a query the method that the expansion of `contains` calls on a list.
pub trait IterRows {
    type Rows;

    fn iter(&self) -> Self::Rows;
}

impl<E, R, O, S> IterRows for Queryable<E, R, O, S> {
    type Rows = Rows<R>;

    fn iter(&self) -> Rows<R> {
        let mut model = self.model_ref().clone();
        if !model.is_paged() {
            model.ordering.clear();
        }
        Rows { model, _type: PhantomData }
    }
}

pub fn is_in<T, M, C: Candidates<T, M>>(target: Expr<T>, candidates: C) -> Expr<bool> {
    Expr::new(candidates.among(target.into_node()))
}

/// Whether `row`, of an outer join, has no `E`, or not every entity that an `E` needs.
pub fn is_missing<E: Entity>(row: &[Value]) -> bool {
    super::required::is_missing(row, E::COLUMNS.len(), E::REQUIRED)
}

/// Calls `on_model_creating` of a context that implements it: a method of the type itself comes
/// before the one of `NoModel`, which does nothing, but only where its bound holds.
#[cfg(feature = "dbctx")]
pub struct Model<'c, C>(pub &'c mut C);

#[cfg(feature = "dbctx")]
impl<C: super::OnModelCreating> Model<'_, C> {
    pub fn create(self) {
        self.0.on_model_creating();
    }
}

#[cfg(feature = "dbctx")]
pub trait NoModel: Sized {
    fn create(self) {}
}

#[cfg(feature = "dbctx")]
impl<C> NoModel for Model<'_, C> {}
