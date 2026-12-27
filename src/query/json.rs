//! Columns that hold a JSON document, like a complex type with `ToJson()` or a list of values in Entity Framework.

use std::ops::{Deref, DerefMut};

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::expr::{Function, JsonFunction, Node};
use super::macro_support::{self, Contains, Length, PartOf};
use super::{Expr, FromValue, SqlValue, StoreType, Value};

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
