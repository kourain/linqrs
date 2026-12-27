//! Columns that hold a JSON document, like a complex type with `ToJson()` or a list of values in Entity Framework.

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::expr::{Function, JsonFunction, Node};
use super::expr::{Assignment, SetColumn};
use super::joins::Hop;
use super::macro_support::{self, Contains, FoundRows, Is, IsSome, Length, ManyRelated, Own, Parameter, PartOf, Reach, Through};
use super::{Column, Expr, FromRow, FromValue, IntoExpr, QueryModel, QuerySource, Queryable, Source, SqlValue, StoreType, Value, ValueKind};

/// A document in one column: a struct, a list or anything else that `serde` reads and writes. It is `jsonb` on PostgreSQL,
/// `json` on MySQL and a text on SQLite.
///
/// ```ignore
/// #[derive(Entity)]
/// #[entity(table = "posts")]
/// struct Post {
///     id: i64,
///     tags: Json<Vec<String>>,
///     details: Json<Details>,
/// }
///
/// let posts = query!(db.post.where_(|p| p.tags.contains("rust") && p.tags.len() > 2)).to_list()?;
/// let read = query!(db.post.where_(|p| functions::json_value::<i32, _>(p.details, "$.views") > Some(100))).to_list()?;
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Json<T>(pub T);

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Json(value)
    }
}

/// The text of a document, with the names of a map in their order, so that the same map is always the same text.
///
/// # Panics
///
/// When `serde_json` cannot write the value, such as a map whose keys are no texts.
fn text_of<T: Serialize + ?Sized>(value: &T) -> String {
    let document = serde_json::to_value(value).unwrap_or_else(|error| panic!("a value cannot be written as JSON: {error}"));
    document.to_string()
}

impl<T: Serialize> SqlValue<Json<T>> for Json<T> {
    fn to_value(&self) -> Value {
        Value::Text(text_of(&self.0))
    }
}

impl<T: DeserializeOwned> FromValue for Json<T> {
    const SQL_TYPE: &'static str = "TEXT";

    const STORE: StoreType = StoreType::Json;

    fn from_value(value: Value) -> Result<Self, Value> {
        match value {
            Value::Text(text) => serde_json::from_str(&text).map(Json).map_err(|_| Value::Text(text)),
            other => Err(other),
        }
    }
}

fn call(function: JsonFunction, store: StoreType, args: Vec<Node>) -> Node {
    Node::Function(Function::Json(function, store), args)
}

/// `p.tags.contains("rust")`.
impl<U> Contains for Json<Vec<U>> {
    fn contains(list: Node, element: Node) -> Node {
        call(JsonFunction::Contains, StoreType::Bool, vec![list, element])
    }

    fn empty() -> Value {
        Value::Text("[]".to_owned())
    }
}

/// An element as a document of its own.
impl<U, V: SqlValue<U> + Serialize + ?Sized> PartOf<Json<Vec<U>>> for V {
    fn part(&self) -> Expr<Json<Vec<U>>> {
        Expr::new(Node::Value(Value::Text(text_of(self))))
    }
}

impl<U> Length for Json<Vec<U>> {
    fn length(list: Node) -> Node {
        call(JsonFunction::Length, StoreType::Int32, vec![list])
    }
}

/// The value at `path` in a document, like `b.Details.Views` of a complex type with `ToJson()` or `JSON_VALUE`. It is `None`
/// where the document has none, or `null`. The path is a literal, such as `"$.author.name"` or `"$.tags[0]"`.
///
/// ```ignore
/// use linqrs::query::functions;
///
/// let popular = query!(db.post.where_(|p| functions::json_value::<i32, _>(p.details, "$.views") > Some(100)).select(|p| functions::json_value::<String, _>(p.details, "$.author.name"))).to_list()?;
/// ```
///
/// # Panics
///
/// When the path is no literal text, or has a `'` or `\`.
pub fn json_value<T: FromValue, D>(document: Expr<Json<D>>, path: Expr<String>) -> Expr<Option<T>> {
    let path = path.into_node();
    assert!(
        matches!(&path, Node::Value(Value::Text(path)) if path.starts_with('$') && !path.contains(['\'', '\\', '\0'])),
        "the path of json_value is a literal such as \"$.author.name\", without `'` and `\\`"
    );
    macro_support::call(Function::Json(JsonFunction::Value, T::STORE), vec![document.into_node(), path])
}

/// A struct or enum inside of a document, so that a query closure goes into it: `p.details.author.name`, like the
/// properties of a complex type with `ToJson()`. `#[derive(JsonType)]` implements it.
///
/// ```no_run
/// use linqrs::query::{Entity, Json, JsonType, Queryable, Sqlite};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize, JsonType)]
/// struct Details { views: i32, author: Author }
///
/// #[derive(Serialize, Deserialize, JsonType)]
/// #[serde(rename_all = "camelCase")]
/// struct Author { full_name: String }
///
/// #[derive(Entity)]
/// #[entity(table = "posts")]
/// struct Post { id: i64, details: Json<Details> }
///
/// let sql = linqrs::query!(Post::query().where_(|p| p.details.author.full_name == "Ann")).to_sql(&Sqlite);
/// assert!(sql.sql.contains(r#"JSON_EXTRACT("details", '$.author.fullName') = ?"#));
/// ```
#[diagnostic::on_unimplemented(message = "a query closure does not know the fields of `{Self}`", note = "derive `JsonType` for a struct in a JSON document")]
pub trait JsonType: Sized {
    /// Its fields, as a query closure uses them.
    type Fields;

    #[doc(hidden)]
    fn fields(place: &JsonPlace) -> Self::Fields;
}

impl<T: JsonType> JsonType for Option<T> {
    type Fields = T::Fields;

    fn fields(place: &JsonPlace) -> T::Fields {
        T::fields(place)
    }
}

impl<T: JsonType> JsonType for Box<T> {
    type Fields = T::Fields;

    fn fields(place: &JsonPlace) -> T::Fields {
        T::fields(place)
    }
}

/// What a document has for a field of this type, as a value in a query.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a query cannot use a `{Self}` inside of a JSON document",
    note = "derive `JsonType` for a struct or an enum of your own, or name the type yourself with `functions::json_value::<T, _>(p.details, \"$.path\")`"
)]
pub trait JsonPart {
    type Type: FromRow;

    /// What the closure of a query receives for an element of a list: the fields of a struct, or the value.
    type Element;

    fn element(place: &JsonPlace) -> Self::Element;
}

/// For what has no fields.
macro_rules! element_is_a_value {
    () => {
        type Element = JsonColumn<Self>;

        fn element(place: &JsonPlace) -> JsonColumn<Self> {
            place.flattened()
        }
    };
}

macro_rules! impl_json_part {
    ($($type:ty),+) => {
        $(impl JsonPart for $type {
            type Type = $type;

            element_is_a_value!();
        })+
    };
}

impl_json_part!(bool, i8, i16, i32, i64, u8, u16, u32, f32, f64, String);
#[cfg(feature = "uuid")]
impl_json_part!(uuid::Uuid);
#[cfg(feature = "rust_decimal")]
impl_json_part!(rust_decimal::Decimal);

impl<T: JsonPart> JsonPart for Option<T>
where
    Option<T::Type>: FromRow,
{
    type Type = Option<T::Type>;

    element_is_a_value!();
}

impl<T: JsonPart> JsonPart for Box<T> {
    type Type = T::Type;
    type Element = T::Element;

    fn element(place: &JsonPlace) -> T::Element {
        T::element(place)
    }
}

impl<T: DeserializeOwned> JsonPart for Vec<T> {
    type Type = Json<Vec<T>>;

    element_is_a_value!();
}

impl JsonPart for serde_json::Value {
    type Type = Json<serde_json::Value>;

    element_is_a_value!();
}

impl<K, V, S> JsonPart for std::collections::HashMap<K, V, S>
where
    std::collections::HashMap<K, V, S>: DeserializeOwned,
{
    type Type = Json<std::collections::HashMap<K, V, S>>;

    element_is_a_value!();
}

impl<K, V> JsonPart for std::collections::BTreeMap<K, V>
where
    std::collections::BTreeMap<K, V>: DeserializeOwned,
{
    type Type = Json<std::collections::BTreeMap<K, V>>;

    element_is_a_value!();
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Field(&'static str),
    Element(usize),
}

/// How deep a path in a closure goes into a document.
const DEEPEST: usize = 12;

/// A place in the document of a column.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct JsonPlace {
    name: &'static str,
    table: Option<u8>,
    nullable: bool,
    steps: [Step; DEEPEST],
    count: usize,
    /// Whether the document is an element of a list, which may be a value of its own.
    is_element: bool,
}

impl JsonPlace {
    fn of<T>(column: &Column<T>) -> Self {
        JsonPlace {
            name: column.name(),
            table: column.table(),
            nullable: column.is_nullable(),
            steps: [Step::Element(0); DEEPEST],
            count: 0,
            is_element: false,
        }
    }

    /// The value there, which is a `T`.
    fn value<T: JsonPart>(&self) -> Node {
        if self.is_element && self.count == 0 {
            return call(JsonFunction::Element, T::Type::STORE, vec![self.document()]);
        }
        call(JsonFunction::Value, T::Type::STORE, vec![self.document(), self.path()])
    }

    /// The field that has this name in the document.
    pub fn field<T>(&self, name: &'static str) -> JsonColumn<T> {
        self.step(Step::Field(name))
    }

    /// The fields of a flattened struct, which are beside those of the one around it.
    pub fn flattened<T>(&self) -> JsonColumn<T> {
        JsonColumn { place: *self, _type: PhantomData }
    }

    fn step<T>(&self, step: Step) -> JsonColumn<T> {
        assert!(self.count < DEEPEST, "a path in a query closure goes at most {DEEPEST} steps into a JSON document");
        let mut place = *self;
        place.steps[place.count] = step;
        place.count += 1;
        JsonColumn { place, _type: PhantomData }
    }

    fn document(&self) -> Node {
        Node::Column { table: self.table, name: self.name, kind: ValueKind::Plain, store: StoreType::Json, nullable: self.nullable }
    }

    fn path(&self) -> Node {
        let mut path = "$".to_owned();
        for step in &self.steps[..self.count] {
            match step {
                Step::Field(name) => push_name(&mut path, name),
                Step::Element(index) => path.push_str(&format!("[{index}]")),
            }
        }
        Node::Value(Value::Text(path))
    }
}

/// Adds the field `name` to a path.
fn push_name(path: &mut String, name: &str) {
    let is_plain = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_') && name.chars().all(|letter| letter.is_ascii_alphanumeric() || letter == '_');
    path.push_str(&if is_plain { format!(".{name}") } else { format!(".\"{name}\"") });
}

/// The most values that an update sets in one document.
#[cfg(feature = "sql")]
const MOST_PARTS: usize = 16;

/// What an update sets in the document `before` to make it `after`: paths, each with the document that belongs there. When
/// many values have changed, it sets the objects around them. Nothing when the document as a whole is another one.
///
/// The fields of an object must be the same ones before and after. A list that has changed is set as a whole: when another
/// writer has added or removed an element, its positions are no longer those that the program knows.
#[cfg(feature = "sql")]
pub(crate) fn changed_parts(before: &str, after: &str) -> Vec<(String, Value)> {
    use serde_json::Value as Document;

    /// Whether every object is one that is set as a whole, or adds its changed fields to `parts`.
    fn compare(before: &Document, after: &Document, path: &str, depth: usize, parts: &mut Vec<(String, Value)>) -> bool {
        // The names of a map may come from anywhere, and become a part of the statement.
        let is_name = |name: &String| !name.is_empty() && name.chars().all(|letter| letter.is_alphanumeric() || matches!(letter, '_' | '-' | ' '));
        let (Document::Object(old), Document::Object(new)) = (before, after) else {
            return false;
        };
        if depth == 0 || !old.keys().eq(new.keys()) {
            return false;
        }
        let changed: Vec<_> = old.iter().zip(new.values()).filter(|((_, old), new)| old != new).collect();
        if !changed.iter().all(|((name, _), _)| is_name(name)) {
            return false;
        }
        for ((name, old), new) in changed {
            let mut path = path.to_owned();
            push_name(&mut path, name);
            if !compare(old, new, &path, depth - 1, parts) {
                parts.push((path, Value::Text(new.to_string())));
            }
        }
        true
    }

    let (Ok(before), Ok(after)) = (serde_json::from_str::<Document>(before), serde_json::from_str::<Document>(after)) else {
        return Vec::new();
    };
    for depth in (1..=DEEPEST).rev() {
        let mut parts = Vec::new();
        if !compare(&before, &after, "$", depth, &mut parts) {
            break;
        }
        if parts.len() <= MOST_PARTS {
            return parts;
        }
    }
    Vec::new()
}

#[cfg(all(test, feature = "sql"))]
mod tests {
    use super::*;

    #[test]
    fn an_update_sets_what_has_changed() {
        let parts = |before: serde_json::Value, after: serde_json::Value| -> Vec<String> {
            let parts = changed_parts(&before.to_string(), &after.to_string());
            parts.into_iter().map(|(path, value)| if let Value::Text(value) = value { format!("{path} {value}") } else { path }).collect()
        };
        let before = serde_json::json!({"a": 1, "b": {"c d": "x", "e": {"f": null}}, "list": [{"x": 1}, 2], "it's": 1, "map": {"p": 1}});
        let with = |change: fn(&mut serde_json::Value)| {
            let mut after = before.clone();
            change(&mut after);
            parts(before.clone(), after)
        };
        assert_eq!(with(|after| after["a"] = 2.5.into()), ["$.a 2.5"]);
        assert_eq!(with(|after| (after["b"]["c d"], after["b"]["e"]["f"]) = ("é\"".into(), true.into())), [r#"$.b."c d" "é\"""#, "$.b.e.f true"]);
        assert_eq!(with(|after| after["b"]["e"] = serde_json::Value::Null), ["$.b.e null"]);
        // A list, and an object with other fields.
        assert_eq!(with(|after| after["list"][0]["x"] = 5.into()), [r#"$.list [{"x":5},2]"#]);
        assert_eq!(with(|after| after["map"]["q"] = 2.into()), [r#"$.map {"p":1,"q":2}"#]);
        // The document as a whole.
        assert!(with(|after| after["more"] = 1.into()).is_empty());
        assert!(with(|after| after["it's"] = 2.into()).is_empty());
        assert!(parts(serde_json::json!([1]), serde_json::json!([2])).is_empty());
        // Many changes in one object, and in all of the document.
        let wide = |number: i32| (0..40).map(|field| (format!("f{field}"), serde_json::Value::from(number))).collect::<serde_json::Map<_, _>>();
        assert_eq!(parts(serde_json::json!({"in": wide(1), "a": 1}), serde_json::json!({"in": wide(2), "a": 2})).len(), 2);
        assert!(parts(wide(1).into(), wide(2).into()).is_empty());
    }
}

/// A value inside of a document, as a query closure uses it: `p.details.views`.
#[doc(hidden)]
pub struct JsonColumn<T> {
    place: JsonPlace,
    _type: PhantomData<fn() -> T>,
}

impl<T> Clone for JsonColumn<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for JsonColumn<T> {}

impl<T> fmt::Debug for JsonColumn<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonColumn").field("name", &self.place.name).field("path", &self.place.path()).finish()
    }
}

impl<T: JsonPart> IntoExpr for JsonColumn<T> {
    type Type = T::Type;

    fn into_expr(self) -> Expr<T::Type> {
        Expr::new(self.place.value::<T>())
    }
}

/// The parameter of a closure that is an element of a list: `p.tags.where_(|tag| tag.starts_with("r"))`.
impl<T: JsonPart> Parameter for JsonColumn<T> {
    type Type = T::Type;

    fn column(&self) -> Expr<T::Type> {
        self.into_expr()
    }
}

impl<T: JsonPart> JsonColumn<T> {
    /// Sets the value in the document, and leaves the rest of that as it is, like `SetProperty` with a property of a
    /// complex type.
    pub fn set(self, value: Expr<T::Type>) -> Assignment {
        let value = call(JsonFunction::Set, T::Type::STORE, vec![self.place.document(), self.place.path(), value.into_node()]);
        Assignment::new(self.place.name, StoreType::Json, value)
    }
}

impl<T: JsonPart<Type = V>, V> SetColumn<V> for JsonColumn<T> {
    fn assign(self, value: Expr<V>) -> Assignment {
        self.set(value)
    }
}

impl<T: JsonPart, V: SqlValue<T::Type> + ?Sized> Is<V> for JsonColumn<T> {
    fn is(&self, value: &V) -> Expr<bool> {
        macro_support::eq((*self).into_expr(), Expr::new(Node::Value(value.to_value())))
    }
}

impl<T: JsonPart, V: SqlValue<T::Type> + ?Sized> IsSome<V> for JsonColumn<Option<T>>
where
    Option<T>: JsonPart,
{
    fn is_some(&self, value: &V) -> Expr<bool> {
        macro_support::eq((*self).into_expr(), Expr::new(Node::Value(value.to_value())))
    }
}

/// What a closure goes into: a column with a document, or a part of one.
macro_rules! impl_reach {
    ($(<$name:ident> $column:ty: $place:expr;)+) => {
        $(impl<$name: JsonType> Reach for $column {
            type Columns = $name::Fields;

            fn reach<R: Through>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R {
                take(&$name::fields(&$place(self)))
            }
        }

        impl<$name: JsonType> Own for $column {
            type Columns = $name::Fields;

            fn own<R>(&self, take: impl FnOnce(&Self::Columns) -> R) -> R {
                take(&$name::fields(&$place(self)))
            }
        })+
    };
}

impl_reach! {
    <T> Column<Json<T>>: JsonPlace::of;
    <T> Column<Option<Json<T>>>: JsonPlace::of;
    <T> JsonColumn<T>: |column: &JsonColumn<T>| column.place;
}

/// A list in a document, whose elements a closure takes by their position: `p.tags[0]`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(message = "a query cannot take an element of `{Self}` by its position", note = "`p.tags[0]` needs a `Json<Vec<T>>`, or a `Vec<T>` in a document")]
pub trait Elements {
    type Element;

    fn element(&self, index: usize) -> JsonColumn<Self::Element>;
}

macro_rules! impl_elements {
    ($($column:ty: $place:expr;)+) => {
        $(impl<T> Elements for $column {
            type Element = T;

            fn element(&self, index: usize) -> JsonColumn<T> {
                $place(self).step(Step::Element(index))
            }
        })+
    };
}

impl_elements! {
    Column<Json<Vec<T>>>: JsonPlace::of;
    Column<Option<Json<Vec<T>>>>: JsonPlace::of;
    JsonColumn<Vec<T>>: |column: &JsonColumn<Vec<T>>| column.place;
    JsonColumn<Option<Vec<T>>>: |column: &JsonColumn<Option<Vec<T>>>| column.place;
}

/// The elements of a list in a document as the rows of a query, whose closures receive the fields of a struct, or the value
/// itself.
#[doc(hidden)]
pub struct Element<T>(PhantomData<fn() -> T>);

impl<T: JsonPart> QuerySource for Element<T> {
    type Columns = T::Element;

    const TABLES: u8 = 1;

    fn columns_at(first: Option<u8>) -> T::Element {
        T::element(&JsonPlace {
            name: "value",
            table: first,
            nullable: true,
            steps: [Step::Element(0); DEEPEST],
            count: 0,
            is_element: true,
        })
    }
}

/// How a closure finds the elements of a list: `p.items.any()`.
#[doc(hidden)]
pub struct ElementRows<T> {
    list: Node,
    _type: PhantomData<fn() -> T>,
}

impl<T> Through for ElementRows<T> {
    fn through(self, table: Option<u8>, hop: Hop) -> Self {
        ElementRows { list: self.list.through(table, hop), ..self }
    }
}

impl<T: JsonPart> FoundRows for ElementRows<T> {
    type Row = Element<T>;

    fn into_query(self, depth: usize) -> Queryable<Element<T>> {
        let list = (0..=depth).fold(self.list, |list, _| Node::Outer(Box::new(list)));
        Queryable::from_parts(QueryModel::new(Source::Elements { list: Box::new(list), alias: None }), ())
    }
}

macro_rules! impl_elements_as_rows {
    ($($column:ty: $list:expr;)+) => {
        $(impl<T: JsonPart> ManyRelated for $column {
            type Rows = ElementRows<T>;

            fn rows(&self) -> ElementRows<T> {
                ElementRows { list: $list(self), _type: PhantomData }
            }
        })+
    };
}

impl_elements_as_rows! {
    Column<Json<Vec<T>>>: |column: &Column<Json<Vec<T>>>| column.into_expr().into_node();
    Column<Option<Json<Vec<T>>>>: |column: &Column<Option<Json<Vec<T>>>>| column.into_expr().into_node();
    JsonColumn<Vec<T>>: |column: &JsonColumn<Vec<T>>| list_at(&column.place);
    JsonColumn<Option<Vec<T>>>: |column: &JsonColumn<Option<Vec<T>>>| list_at(&column.place);
}

fn list_at(place: &JsonPlace) -> Node {
    place.value::<serde_json::Value>()
}

/// The variant of an enum with these `names` in a document.
#[doc(hidden)]
pub fn variant_of_name(value: &Value, names: &[&str]) -> Option<usize> {
    match value {
        Value::Text(text) => names.iter().position(|name| name == text),
        _ => None,
    }
}
