//! The fields of an entity that hold its related entities, like the navigation properties of Entity
//! Framework, which `include` loads.

// Only the queries of an include read them.
#![cfg_attr(not(feature = "sql"), allow(dead_code))]

use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

use super::expr::{BinaryOp, Node};
use super::joins::{Hop, Origin, column};
use super::many_to_many::Between;
use super::required;
use super::value::{ValueKey, is_empty};
use super::{Entity, EntityValues, Expr, FromRow, IntoExpr, Ordered, QueryError, QueryModel, QueryOperand, Queryable, RowReader, Unordered, Value};

/// Which columns relate an entity to the entities of one of its navigations.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// The positions of the columns of the entity.
    pub(crate) entity: &'static [usize],
    /// The positions of the columns of the related entity that have the same values.
    pub(crate) related: &'static [usize],
    /// Whether the navigation holds one entity.
    pub(crate) single: bool,
    /// Whether the entity has the foreign key, like `IsOnDependent` in Entity Framework, and not the
    /// related one.
    pub(crate) on_dependent: bool,
    /// Whether the navigation is no `Option`, so that it holds an entity in any case.
    pub(crate) required: bool,
    /// The table that relates the two, when neither has a foreign key to the other.
    pub(crate) between: Option<Between>,
}

const OTHER_FIELD: &str = "no foreign key that relates the two entities of this navigation has the field that `navigation = ...` names";

impl Link {
    /// The link of a `Vec<T>` in `E`: a foreign key of `T` leads to `E`. `field` is a field of the
    /// foreign key, which tells it from another one. In a constant, as `#[derive(Entity)]` uses it,
    /// it does not compile without exactly one.
    pub const fn to_many<E: EntityValues, T: EntityValues>(field: Option<&str>) -> Self {
        match foreign_key::<T, E>(field) {
            Some((columns, key)) => Link {
                entity: key,
                related: columns,
                single: false,
                on_dependent: false,
                required: false,
                between: None,
            },
            None if field.is_some() => panic!("{}", OTHER_FIELD),
            None => panic!(
                "no foreign key leads from the entities of this navigation to the entity that has it: declare it with `#[entity(foreign_key = ...)]`, or mark the navigation with `#[entity(many_to_many)]` for a table between them"
            ),
        }
    }

    /// The link of an `Option<T>` in `E`: a foreign key of `E` leads to `T`, or else one of `T` to
    /// `E`, for a row that refers to this one.
    pub const fn to_one<E: EntityValues, T: EntityValues>(field: Option<&str>) -> Self {
        match (foreign_key::<E, T>(field), foreign_key::<T, E>(field)) {
            (Some((columns, key)), _) => Link {
                entity: columns,
                related: key,
                single: true,
                on_dependent: true,
                required: false,
                between: None,
            },
            (None, Some((columns, key))) => Link {
                entity: key,
                related: columns,
                single: true,
                on_dependent: false,
                required: false,
                between: None,
            },
            (None, None) if field.is_some() => panic!("{}", OTHER_FIELD),
            (None, None) => panic!("no foreign key leads from one of the two entities of this navigation to the other: declare it with `#[entity(foreign_key = ...)]`"),
        }
    }

    /// The link of a `T` without `Option` in `E`, which every `E` needs: a foreign key of `E` that
    /// cannot be `NULL` leads to it.
    pub const fn to_required<E: EntityValues, T: EntityValues>(field: Option<&str>) -> Self {
        let Some((columns, key)) = foreign_key::<E, T>(field) else {
            assert!(field.is_none(), "{}", OTHER_FIELD);
            panic!("no foreign key leads from the entity to the one of this navigation, so there may be none: make it an `Option`, or declare the key with `#[entity(foreign_key = ...)]`");
        };
        let mut index = 0;
        while index < columns.len() {
            assert!(
                columns[index] >= E::COLUMN_TYPES.len() || !E::COLUMN_TYPES[columns[index]].1,
                "the foreign key of this navigation is an `Option`, so there may be no related entity: make the navigation an `Option`, too"
            );
            index += 1;
        }
        Link {
            entity: columns,
            related: key,
            single: true,
            on_dependent: true,
            required: true,
            between: None,
        }
    }

    /// Whether two entities with the columns `one` and `other` have the same related entities.
    pub fn is_same(&self, one: &[Value], other: &[Value]) -> bool {
        self.entity.iter().all(|&position| one.get(position) == other.get(position))
    }
}

/// Goes through the entities that the navigations of an entity hold. `#[derive(Entity)]` calls it for
/// each navigation.
#[doc(hidden)]
pub trait RelatedVisitor {
    /// Takes the entities of the navigation at `position`.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, link: Link, memory: Memory, entities: impl Iterator<Item = &'e T>);
}

/// The memory of a navigation. It has none when it is as it is when nothing was loaded into it: an `Option`
/// without an entity, or a `Vec` without memory, unlike one that the program has emptied. That of a list stays
/// the same until it grows.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    address: usize,
    /// The number of the entities for which there is room.
    capacity: usize,
}

impl Memory {
    pub fn of<T>(list: &Vec<T>) -> Self {
        let capacity = list.capacity();
        Memory {
            address: if capacity == 0 { 0 } else { list.as_ptr().addr() },
            capacity,
        }
    }

    /// The memory of a navigation to one entity.
    pub fn of_one(is_there: bool) -> Self {
        Memory {
            address: 0,
            capacity: usize::from(is_there),
        }
    }

    pub(crate) fn is_none(self) -> bool {
        self.capacity == 0
    }

    /// Whether there is room for more than `count` entities.
    #[cfg(feature = "dbctx")]
    pub(crate) fn has_room(self, count: usize) -> bool {
        self.capacity > count
    }
}

/// Goes through them to change them.
#[doc(hidden)]
pub trait RelatedVisitorMut {
    /// Takes the entities of the navigation at `position`.
    fn visit<'e, T: EntityValues + 'e>(&mut self, position: usize, entities: impl Iterator<Item = &'e mut T>);
}

/// The columns of the foreign key of `D` to `P`, the one with `field` when it is given.
const fn foreign_key<D: EntityValues, P: EntityValues>(field: Option<&str>) -> Option<(&'static [usize], &'static [usize])> {
    let keys = D::FOREIGN_KEYS;
    let mut found = None;
    let mut index = 0;
    while index < keys.len() {
        let columns = keys[index].columns;
        let has_field = match field {
            Some(field) => is_among::<D>(field, columns),
            None => true,
        };
        if has_field && is_same(keys[index].principal.table, P::TABLE) {
            assert!(
                found.is_none(),
                "more than one foreign key relates the two entities of this navigation: name a field of the right one, as in `#[entity(navigation = author_id)]`"
            );
            found = Some((columns, keys[index].principal.key));
        }
        index += 1;
    }
    found
}

/// Whether `field` is the name of a field of `E` in one of `columns`.
const fn is_among<E: EntityValues>(field: &str, columns: &[usize]) -> bool {
    let mut index = 0;
    while index < columns.len() {
        if is_same(E::FIELDS[columns[index]], field) {
            return true;
        }
        index += 1;
    }
    false
}

pub(crate) const fn is_same(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// A field with the related entities of an entity, of type `F`, which is `Vec<T>` or `Option<T>`, as a
/// query closure receives it.
///
/// In the closure of `include`, it is what to load. Like the filtered include of Entity Framework, it
/// takes `where_`, `order_by`, `then_by`, `skip` and `take`, which are about the related entities of
/// each entity:
///
/// ```ignore
/// let blogs = query!(db.blog.include(|b| b.posts.where_(|p| p.stars > 3).order_by_descending(|p| p.stars).take(5))).to_list()?;
/// ```
///
/// In any other closure, it reaches the related entities, as a navigation of Entity Framework does. The
/// columns of an `Option<T>` are those of a joined row, which are all missing where there is none, and
/// a `Vec<T>` is a subquery of its rows, which ends with an operator that returns one value:
///
/// ```no_run
/// # use linqrs::query;
/// # use linqrs::query::{Entity, Postgres};
/// #[derive(Entity)]
/// #[entity(table = "blogs")]
/// struct Blog { id: i64, name: String, posts: Vec<Post> }
///
/// #[derive(Entity)]
/// #[entity(table = "posts")]
/// struct Post { id: i64, #[entity(foreign_key = Blog)] blog_id: i64, stars: i64, blog: Option<Blog> }
///
/// let of_rust = query!(Post::query().where_(|p| p.blog.name == "Rust").select(|p| p.id));
/// assert_eq!(
///     of_rust.to_sql(&Postgres).sql,
///     r#"SELECT "j0"."id" FROM "posts" AS "j0" LEFT JOIN "blogs" AS "j1" ON "j0"."blog_id" = "j1"."id" WHERE "j1"."name" = $1"#
/// );
/// let good = query!(Blog::query().where_(|b| b.posts.where_(|p| p.stars > 3).any()).select(|b| b.name));
/// assert_eq!(
///     good.to_sql(&Postgres).sql,
///     r#"SELECT "name" FROM "blogs" WHERE EXISTS (SELECT 1 FROM "posts" AS "t0" WHERE "t0"."blog_id" = "blogs"."id" AND "t0"."stars" > $1)"#
/// );
/// ```
pub struct Navigation<T, F = Vec<T>> {
    position: usize,
    hop: Hop,
    /// The position of the table of the entity in a join.
    table: Option<u8>,
    _marker: PhantomData<fn() -> (T, F)>,
}

impl<T, F> Navigation<T, F> {
    /// The navigation at `position` among those of `E`.
    #[doc(hidden)]
    pub const fn of<E: Entity>(position: usize, link: Link) -> Self
    where
        T: Entity,
    {
        Navigation {
            position,
            hop: Hop::new::<E, T>(link, true),
            table: None,
            _marker: PhantomData,
        }
    }

    #[doc(hidden)]
    pub const fn in_table(self, table: Option<u8>) -> Self {
        Navigation { table, ..self }
    }
}

impl<T, F> Clone for Navigation<T, F> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T, F> Copy for Navigation<T, F> {}

impl<T, F> fmt::Debug for Navigation<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Navigation").field("table", &self.table).field("position", &self.position).field("link", &self.hop.link).finish()
    }
}

impl<T: Entity, F> Navigation<T, F> {
    fn with<O>(self, query: Queryable<T, T, O>) -> FilteredNavigation<T, O> {
        FilteredNavigation {
            position: self.position,
            link: self.hop.link,
            query,
        }
    }

    /// Loads only the related entities that satisfy `predicate`.
    #[track_caller]
    pub fn where_<P>(self, predicate: P) -> FilteredNavigation<T, Unordered>
    where
        P: FnOnce(&T::Columns) -> Expr<bool>,
    {
        self.with(T::query().where_(predicate))
    }

    /// Sorts the related entities by `key_selector`, ascending.
    #[track_caller]
    pub fn order_by<K, S>(self, key_selector: S) -> FilteredNavigation<T, Ordered>
    where
        S: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(T::query().order_by(key_selector))
    }

    /// Sorts the related entities by `key_selector`, descending.
    #[track_caller]
    pub fn order_by_descending<K, S>(self, key_selector: S) -> FilteredNavigation<T, Ordered>
    where
        S: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(T::query().order_by_descending(key_selector))
    }

    /// Skips the first `count` related entities of each entity.
    pub fn skip(self, count: u64) -> FilteredNavigation<T, Paged> {
        self.with(T::query()).skip(count)
    }

    /// Loads at most `count` related entities for each entity.
    pub fn take(self, count: u64) -> FilteredNavigation<T, Paged> {
        self.with(T::query()).take(count)
    }
}

/// A field with the one related entity that every entity has, such as `blog: Blog`, as a query closure
/// receives it. The closure can use its columns, as in `where_(|p| p.blog.name == "Rust")`, for which
/// the query joins its table. Every query of the entity loads it, so `include` is only needed to go on
/// from there with `then_include`:
///
/// ```ignore
/// let posts = query!(db.post.include(|p| p.blog).then_include(|b| b.owner)).to_list()?;
/// ```
pub struct RequiredNavigation<T> {
    position: usize,
    /// Where the columns of the related entity begin in those of the entity.
    offset: usize,
    hop: Hop,
    /// The position of the table of the entity in a join.
    table: Option<u8>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> RequiredNavigation<T> {
    /// The navigation at `position` among those of `E`, and at `index` in its
    /// [`REQUIRED`](Entity::REQUIRED) ones.
    #[doc(hidden)]
    pub fn of<E: Entity>(position: usize, index: usize) -> Self {
        RequiredNavigation {
            position,
            offset: required::offset(E::COLUMNS.len(), E::REQUIRED, index),
            hop: E::REQUIRED[index].hop,
            table: None,
            _marker: PhantomData,
        }
    }

    #[doc(hidden)]
    pub fn in_table(self, table: Option<u8>) -> Self {
        RequiredNavigation { table, ..self }
    }
}

impl<T> Clone for RequiredNavigation<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for RequiredNavigation<T> {}

impl<T> fmt::Debug for RequiredNavigation<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequiredNavigation").field("table", &self.table).field("position", &self.position).field("offset", &self.offset).finish()
    }
}

/// A navigation to one entity, whose columns a query closure can use, as in `p.blog.name`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no columns for a query closure to use",
    label = "this is no navigation to one entity",
    note = "`p.blog.name` needs a field `blog` of type `Option<Blog>` or `Blog`; a `Vec<Post>` is a query of its rows, as in `b.posts.where_(|p| p.stars > 3).any()`"
)]
pub trait OneRelated {
    type Entity: Entity;

    /// The navigation, and the position of the table that it starts from.
    fn hop(&self) -> (Option<u8>, Hop);
}

impl<T: Entity> OneRelated for Navigation<T, Option<T>> {
    type Entity = T;

    fn hop(&self) -> (Option<u8>, Hop) {
        (self.table, self.hop)
    }
}

impl<T: Entity> OneRelated for RequiredNavigation<T> {
    type Entity = T;

    fn hop(&self) -> (Option<u8>, Hop) {
        (self.table, self.hop)
    }
}

/// What a query closure takes from a related entity.
#[doc(hidden)]
pub trait Through {
    /// The same of the entity to which `hop` leads from the table at position `table`.
    fn through(self, table: Option<u8>, hop: Hop) -> Self;
}

impl<T> Through for Expr<T> {
    fn through(self, table: Option<u8>, hop: Hop) -> Self {
        Expr::new(self.into_node().through(table, hop))
    }
}

/// The related entity of a navigation as a value: it is compared with `None`, or by its key with that of
/// another navigation.
#[doc(hidden)]
pub struct RelatedEntity<T>(PhantomData<fn() -> T>);

fn key_of<T: EntityValues>(navigation: impl OneRelated<Entity = T>) -> Expr<Option<RelatedEntity<T>>> {
    const {
        assert!(
            T::KEY.len() == 1,
            "a navigation is compared by the key of its entity, which must be one field: compare a column instead, as in `Some(b.seat.number) == None`"
        )
    };
    let (table, hop) = navigation.hop();
    Expr::new(column(T::COLUMNS[T::KEY[0]], None).through(table, hop))
}

impl<T: EntityValues> IntoExpr for Navigation<T, Option<T>> {
    type Type = Option<RelatedEntity<T>>;

    fn into_expr(self) -> Expr<Self::Type> {
        key_of(self)
    }
}

impl<T: EntityValues> IntoExpr for RequiredNavigation<T> {
    type Type = Option<RelatedEntity<T>>;

    fn into_expr(self) -> Expr<Self::Type> {
        key_of(self)
    }
}

/// A navigation to many entities, which is a query of them in a closure, as in `b.posts.any()`.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` holds no list of related entities, so it is no query in a closure",
    label = "this is no navigation to many entities",
    note = "`b.posts.any()` needs a field `posts` of type `Vec<Post>` or `Json<Vec<Post>>`; the columns of a navigation to one entity are used as in `p.blog.name`"
)]
pub trait ManyRelated {
    type Rows: FoundRows;

    fn rows(&self) -> Self::Rows;
}

/// How a closure finds the rows that belong to an entity.
#[doc(hidden)]
pub trait FoundRows: Through {
    type Row;

    /// The query of these rows, in a closure `depth` closures inside of the one whose parameter has them.
    fn into_query(self, depth: usize) -> Queryable<Self::Row>;
}

impl<T: Entity> ManyRelated for Navigation<T, Vec<T>> {
    type Rows = RelatedKeys<T>;

    fn rows(&self) -> RelatedKeys<T> {
        RelatedKeys {
            table: self.table,
            link: self.hop.link,
            keys: self.hop.foreign().map(|name| column(name, self.table)).collect(),
            _marker: PhantomData,
        }
    }
}

/// How a closure finds the related entities of a navigation.
#[doc(hidden)]
pub struct RelatedKeys<T> {
    /// The position of the table that the path to the entity starts from.
    table: Option<u8>,
    link: Link,
    /// The key of the entity.
    keys: Vec<Node>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Through for RelatedKeys<T> {
    fn through(self, table: Option<u8>, hop: Hop) -> Self {
        RelatedKeys {
            table,
            keys: self.keys.into_iter().map(|key| key.through(table, hop)).collect(),
            ..self
        }
    }
}

impl<T: Entity> FoundRows for RelatedKeys<T> {
    type Row = T;

    fn into_query(self, depth: usize) -> Queryable<T> {
        let mut query = T::query();
        let model = query.model_mut();
        let equal = |name, key| Node::Binary(BinaryOp::Eq, Box::new(column(name, None)), Box::new(key));
        for (&position, key) in self.link.related.iter().zip(self.keys) {
            let key = (0..=depth).fold(key, |key, _| Node::Outer(Box::new(key)));
            model.restrict(match self.link.between {
                Some(between) => between.contains(column(T::COLUMNS[position], None), equal(between.own_column(), Node::Outer(Box::new(key)))),
                None => equal(T::COLUMNS[position], key),
            });
        }
        for relations in &mut model.relations {
            relations.origin = Some(Origin {
                depth,
                table: self.table,
                ignored: Vec::new(),
            });
        }
        query
    }
}

/// Marks a [`FilteredNavigation`] after `skip` or `take`, which nothing but them can follow.
pub struct Paged;

/// A [`Navigation`] with a condition, an order or a page, like a filtered include.
pub struct FilteredNavigation<T, O> {
    position: usize,
    link: Link,
    query: Queryable<T, T, O>,
}

impl<T, O> Clone for FilteredNavigation<T, O> {
    fn clone(&self) -> Self {
        FilteredNavigation {
            query: self.query.clone(),
            ..*self
        }
    }
}

impl<T, O> fmt::Debug for FilteredNavigation<T, O> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FilteredNavigation").field("position", &self.position).field("link", &self.link).field("query", &self.query).finish()
    }
}

impl<T, O> FilteredNavigation<T, O> {
    fn with<O2>(&self, query: Queryable<T, T, O2>) -> FilteredNavigation<T, O2> {
        FilteredNavigation {
            position: self.position,
            link: self.link,
            query,
        }
    }
}

impl<T: Entity, O> FilteredNavigation<T, O> {
    fn paged(&self, query: Queryable<T, T, Unordered>) -> FilteredNavigation<T, Paged> {
        self.with(Queryable::from_parts(query.into_model(), ()))
    }

    /// Skips the first `count` related entities of each entity.
    pub fn skip(&self, count: u64) -> FilteredNavigation<T, Paged> {
        self.paged(self.query.skip(count))
    }

    /// Loads at most `count` related entities for each entity.
    pub fn take(&self, count: u64) -> FilteredNavigation<T, Paged> {
        self.paged(self.query.take(count))
    }
}

/// The orders that a condition can follow: not [`Paged`], since the page would count what the
/// condition leaves out.
#[diagnostic::on_unimplemented(
    message = "`skip` and `take` end the closure that chooses a navigation",
    label = "called after `skip` or `take`",
    note = "call `where_` and `order_by` before `skip` and `take`"
)]
pub trait Unpaged {}

impl Unpaged for Unordered {}

impl Unpaged for Ordered {}

impl<T: Entity, O: Unpaged> FilteredNavigation<T, O> {
    /// Loads only the related entities that also satisfy `predicate`.
    #[track_caller]
    pub fn where_<F>(&self, predicate: F) -> FilteredNavigation<T, Unordered>
    where
        F: FnOnce(&T::Columns) -> Expr<bool>,
    {
        self.with(self.query.where_(predicate))
    }

    /// Sorts the related entities by `key_selector`, ascending, replacing any earlier ordering.
    #[track_caller]
    pub fn order_by<K, F>(&self, key_selector: F) -> FilteredNavigation<T, Ordered>
    where
        F: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(self.query.order_by(key_selector))
    }

    /// Sorts the related entities by `key_selector`, descending, replacing any earlier ordering.
    #[track_caller]
    pub fn order_by_descending<K, F>(&self, key_selector: F) -> FilteredNavigation<T, Ordered>
    where
        F: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(self.query.order_by_descending(key_selector))
    }
}

impl<T: Entity> FilteredNavigation<T, Ordered> {
    /// Sorts related entities with equal keys by `key_selector`, ascending.
    #[track_caller]
    pub fn then_by<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(self.query.then_by(key_selector))
    }

    /// Sorts related entities with equal keys by `key_selector`, descending.
    #[track_caller]
    pub fn then_by_descending<K, F>(&self, key_selector: F) -> Self
    where
        F: FnOnce(&T::Columns) -> Expr<K>,
    {
        self.with(self.query.then_by_descending(key_selector))
    }
}

/// What the closure of `include` and `then_include` returns: a [`Navigation`] such as `b.posts`, one
/// with `where_`, `order_by`, `skip` or `take`, or a [`RequiredNavigation`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no navigation, so `include` cannot load it",
    label = "expected a field with related entities, such as `b.posts`",
    note = "a navigation is a field of type `Vec<Post>`, `Option<Blog>` or `Blog` of an entity, for which a foreign key is declared"
)]
pub trait IncludedNavigation {
    /// The entity that it loads.
    type Entity: Entity + FromRow;

    #[doc(hidden)]
    fn into_related(self) -> Related;
}

/// The related entities that an include loads, and where they go.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Related {
    /// The position of the navigation in its entity.
    pub(crate) navigation: usize,
    pub(crate) rows: Rows,
}

/// Where the rows of a navigation are.
#[derive(Debug, Clone)]
pub(crate) enum Rows {
    /// A query of their own finds them by the key.
    Query { link: Link, model: Box<QueryModel> },
    /// The row of the entity has their columns, from this one on.
    Within(usize),
}

impl<T: Entity + FromRow, F> IncludedNavigation for Navigation<T, F> {
    type Entity = T;

    fn into_related(self) -> Related {
        self.with(T::query()).into_related()
    }
}

impl<T: Entity + FromRow, O> IncludedNavigation for FilteredNavigation<T, O> {
    type Entity = T;

    fn into_related(self) -> Related {
        Related {
            navigation: self.position,
            rows: Rows::Query {
                link: self.link,
                model: Box::new(self.query.into_model()),
            },
        }
    }
}

impl<T: Entity + FromRow> IncludedNavigation for RequiredNavigation<T> {
    type Entity = T;

    fn into_related(self) -> Related {
        Related {
            navigation: self.position,
            rows: Rows::Within(self.offset),
        }
    }
}

/// What the closure of `collection` returns: a navigation to a list, such as `b.posts`, also with
/// `where_`, `order_by`, `skip` or `take`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no list of related entities, so `collection` cannot load it",
    label = "expected a field such as `posts: Vec<Post>`",
    note = "`reference` loads a field that holds one entity, such as `author: Option<Author>`"
)]
pub trait CollectionNavigation: IncludedNavigation {}

impl<T: Entity + FromRow> CollectionNavigation for Navigation<T, Vec<T>> {}

impl<T: Entity + FromRow, O> CollectionNavigation for FilteredNavigation<T, O> {}

/// What the closure of `reference` returns: a navigation to one entity, such as `p.author`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no navigation to one entity, so `reference` cannot load it",
    label = "expected a field such as `author: Option<Author>`",
    note = "`collection` loads a field that holds a list, such as `posts: Vec<Post>`"
)]
pub trait ReferenceNavigation: IncludedNavigation {
    /// What a query of its own reads, also for an entity that is in the rows of the one that refers to it.
    #[doc(hidden)]
    fn into_query(self) -> Related;
}

impl<T: Entity + FromRow> ReferenceNavigation for Navigation<T, Option<T>> {
    fn into_query(self) -> Related {
        self.into_related()
    }
}

impl<T: Entity + FromRow> ReferenceNavigation for RequiredNavigation<T> {
    fn into_query(self) -> Related {
        let navigation = FilteredNavigation {
            position: self.position,
            link: self.hop.link,
            query: T::query(),
        };
        navigation.into_related()
    }
}

/// The values of the columns that relate a row to others.
pub(crate) type RowKey = Vec<ValueKey>;

/// The rows that the queries of an include read, by step: the entities of the query first, then
/// those of each navigation after the entities that have it.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct Loaded {
    pub(crate) steps: Vec<LoadedStep>,
}

#[derive(Debug, Default)]
pub(crate) struct LoadedStep {
    /// The step of the entities that have the navigation, and its position in them: `None` for the
    /// entities of the query.
    pub(crate) parent: Option<(usize, usize)>,
    /// Whether its entities are in the rows of the step before it.
    pub(crate) is_within: bool,
    /// The columns of every row.
    pub(crate) rows: Vec<Vec<Value>>,
    /// How many entities are still to be read from each row: every post of a blog reads the blog of
    /// its own, so that entities need not be `Clone`.
    pub(crate) uses: Vec<usize>,
    /// The rows of each key.
    pub(crate) groups: HashMap<RowKey, Vec<usize>>,
    /// The key of every row in the step of the entities that have the navigation.
    pub(crate) parent_keys: Vec<RowKey>,
}

impl Loaded {
    /// The rows of `step` that relate to the row `parent` of the step before it.
    pub(crate) fn related(&self, step: usize, parent: usize) -> Vec<usize> {
        let step = &self.steps[step];
        step.groups.get(&step.parent_keys[parent]).cloned().unwrap_or_default()
    }

    /// The columns of a row for one more entity: the last one gets the values themselves.
    fn take(&mut self, step: usize, row: usize) -> Vec<Value> {
        let step = &mut self.steps[step];
        step.uses[row] -= 1;
        if step.uses[row] == 0 { std::mem::take(&mut step.rows[row]) } else { step.rows[row].clone() }
    }

    /// Reads the entity of a row, with the entities of its navigations.
    pub(crate) fn read<E: Entity + FromRow>(&mut self, step: usize, row: usize) -> Result<E, QueryError> {
        let mut entity = E::from_row(&mut RowReader::new(self.take(step, row)))?;
        self.fill(step, row, &mut entity)?;
        Ok(entity)
    }

    /// Reads the entities of the navigations of `entity`, which is that of a row.
    fn fill<E: Entity>(&mut self, step: usize, row: usize, entity: &mut E) -> Result<(), QueryError> {
        for child in step + 1..self.steps.len() {
            if let Some((parent, navigation)) = self.steps[child].parent
                && parent == step
            {
                let rows = if self.steps[child].is_within { vec![row] } else { self.related(child, row) };
                let rows = RelatedRows {
                    loaded: self,
                    step: child,
                    rows,
                    is_added: false,
                };
                entity.set_related(navigation, rows)?;
            }
        }
        Ok(())
    }

    /// Reads the entities of `rows`, those of the only step, into the navigation at `position` of `entity`, which
    /// the program has already.
    pub(crate) fn add_to<E: Entity>(&mut self, entity: &mut E, position: usize, rows: Vec<usize>) -> Result<(), QueryError> {
        let rows = RelatedRows {
            loaded: self,
            step: 1,
            rows,
            is_added: true,
        };
        entity.set_related(position, rows)
    }
}

/// The rows of one navigation of an entity, for [`Entity::set_related`].
#[doc(hidden)]
pub struct RelatedRows<'l> {
    loaded: &'l mut Loaded,
    step: usize,
    rows: Vec<usize>,
    /// Whether the program has the entity already, and only this navigation is loaded.
    is_added: bool,
}

impl RelatedRows<'_> {
    /// Adds the entities to `list`, after those that are there.
    pub fn many<T: Entity + FromRow>(self, list: &mut Vec<T>) -> Result<(), QueryError> {
        // One without entities has memory too, which tells that it was loaded. There is room for more, also when
        // the program adds one: a list that it makes itself is full, so that this is no such one when it gets the
        // same memory. Neither is a `Vec` that grows, which doubles its room: that is never odd. Nothing but its
        // memory may tell a list that was added from one of a copy without it, so that it gets more room.
        let count = list.len() + self.rows.len();
        let room = if self.is_added { count + 16 } else { 2 };
        let mut entities = Vec::with_capacity((count + room) | 1);
        for row in self.rows {
            entities.push(self.loaded.read(self.step, row)?);
        }
        let there = list.len();
        entities.append(list);
        entities.rotate_right(there);
        *list = entities;
        Ok(())
    }

    pub fn one<T: Entity + FromRow>(self) -> Result<Option<T>, QueryError> {
        self.rows.first().map(|row| self.loaded.read(self.step, *row)).transpose()
    }

    /// Goes on with the navigations of an entity that its row had already. One of a row of its own takes its place.
    pub fn fill<T: Entity + FromRow>(self, entity: &mut T) -> Result<(), QueryError> {
        let is_within = self.loaded.steps[self.step].is_within;
        for row in self.rows {
            if is_within {
                self.loaded.fill(self.step, row, entity)?;
            } else {
                *entity = self.loaded.read(self.step, row)?;
            }
        }
        Ok(())
    }
}

/// Whether the database has yet to generate the key of an entity with `values`.
pub(crate) fn is_unnumbered<E: EntityValues>(values: &[Value]) -> bool {
    E::GENERATED.first().is_some_and(|&key| values[key] == Value::Int(0))
}

/// Whether an entity has neither a key nor other values, and holds none that has: one that only fills a
/// field without `Option`, such as `Blog::default()` beside the `blog_id` that counts.
pub(crate) fn is_blank<E: EntityValues>(entity: &E, values: &[Value]) -> bool {
    struct Blank(bool);

    impl RelatedVisitor for Blank {
        fn visit<'e, T: EntityValues + 'e>(&mut self, _: usize, _: Link, _: Memory, mut entities: impl Iterator<Item = &'e T>) {
            self.0 = self.0 && entities.all(|entity| is_blank(entity, &entity.values()));
        }
    }

    let mut related = Blank(values.iter().all(is_empty));
    if related.0 {
        entity.visit_related(&mut related);
    }
    related.0
}
