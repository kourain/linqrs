//! Navigations over a table between two entities that has no entity of its own, like
//! `HasMany(p => p.Tags).WithMany(t => t.Posts)` in Entity Framework.
//!
//! For a query, the table between is a step on the way to the related rows. For `add` and `update`, a list
//! of tags is a list of [`LinkRow`], the rows between, each of which refers to a tag: they are new, known or
//! taken out like the entities of any other list.

use std::collections::HashSet;
use std::marker::PhantomData;

use super::expr::Node;
use super::joins::column;
use super::navigation::{Link, Memory, RelatedVisitor, RelatedVisitorMut};
use super::snapshot::Snapshot;
use super::value::{ValueKey, is_empty};
use super::{Entity, EntityValues, ForeignKey, QueryModel, Source, Value};

/// The table between two entities. `#[derive(Entity)]` implements it on a type of its own for each navigation
/// with `#[entity(many_to_many)]`. The one on the other side has the same table and columns, so that both
/// know the same rows.
#[doc(hidden)]
pub trait ManyToMany {
    /// The entities to which the columns refer.
    type First: EntityValues + 'static;
    type Second: EntityValues + 'static;

    const TABLE: &'static str;
    /// The two columns, in the order of their names.
    const COLUMNS: &'static [&'static str];
}

/// The table between the entity of a navigation and the related ones.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Between {
    pub(crate) table: &'static str,
    pub(crate) columns: &'static [&'static str],
    /// The position of the column that refers to the related entity: the other one refers to that with the
    /// navigation.
    related: usize,
}

const FIRST: &[usize] = &[0];
const SECOND: &[usize] = &[1];

const fn at(position: usize) -> &'static [usize] {
    if position == 0 { FIRST } else { SECOND }
}

impl Link {
    /// The link of a `Vec<T>` in `E` over the table of `M`, whose column at `RELATED` refers to `T`.
    pub const fn many_to_many<E: EntityValues, M: ManyToMany, T: EntityValues, const RELATED: usize>() -> Self {
        assert!(E::KEY.len() == 1 && T::KEY.len() == 1, "`many_to_many` is for two entities whose keys are one field each: declare an entity for the table between them");
        Link {
            entity: E::KEY,
            related: T::KEY,
            single: false,
            on_dependent: false,
            required: false,
            between: Some(Between { table: M::TABLE, columns: M::COLUMNS, related: RELATED }),
        }
    }

    /// The link from `E` to the rows between, which refer to it.
    pub const fn to_rows_between<E: EntityValues, const RELATED: usize>() -> Self {
        Link {
            entity: E::KEY,
            related: at(1 - RELATED),
            single: false,
            on_dependent: false,
            required: false,
            between: None,
        }
    }
}

impl Between {
    /// The name of the column that refers to the entity with the navigation.
    pub(crate) fn own_column(&self) -> &'static str {
        self.columns[1 - self.related]
    }

    pub(crate) fn related_column(&self) -> &'static str {
        self.columns[self.related]
    }

    pub(crate) fn source(&self, alias: Option<u8>) -> Source {
        Source::Table { name: self.table, columns: self.columns, alias }
    }

    /// Whether `key`, the key of a related entity, is in a row between for which `condition` holds.
    pub(crate) fn contains(&self, key: Node, condition: Node) -> Node {
        let mut rows = QueryModel::new(self.source(None));
        rows.filter = Some(condition);
        rows.projection = Some(vec![column(self.related_column(), None)]);
        Node::InQuery { target: Box::new(key), query: Box::new(rows) }
    }

    #[cfg(feature = "sql")]
    /// The row between for `row`, one of the related entity with its key at the position `key` and, at the end, the
    /// key of the other one.
    pub(crate) fn row_of(&self, row: &[Value], key: usize) -> Vec<Value> {
        let (own, related) = (row.last().cloned().unwrap_or(Value::Null), row.get(key).cloned().unwrap_or(Value::Null));
        if self.related == 0 { vec![related, own] } else { vec![own, related] }
    }

    /// The position of the column that refers to the entity with the navigation, as that of a foreign key.
    #[cfg(feature = "dbctx")]
    pub(crate) fn own_position(&self) -> &'static [usize] {
        at(1 - self.related)
    }
}

/// How a row between has its related entity.
enum Holds<'a, T> {
    Shared(&'a T),
    Mutable(&'a mut T),
}

/// A row of the table of `M`, for one entity in the list of another one. The column at `RELATED` refers to the
/// former, `T`.
#[doc(hidden)]
pub struct LinkRow<'a, M, T, const RELATED: usize> {
    /// The key of the entity with the list.
    own: Value,
    related: Holds<'a, T>,
    _marker: PhantomData<fn() -> M>,
}

/// Whether an entity is the first one with its key in a list. One that is there twice has one row between, as in
/// Entity Framework.
fn is_first<T: EntityValues>(seen: &mut HashSet<ValueKey>, related: &T) -> bool {
    let key = related.values().swap_remove(T::KEY[0]);
    is_empty(&key) || seen.insert(ValueKey(key))
}

/// The rows between an entity with the key `own` and those in its `list`.
pub fn links<M, T: EntityValues, const RELATED: usize>(own: Value, list: &[T]) -> Vec<LinkRow<'_, M, T, RELATED>> {
    let mut seen = HashSet::new();
    let list = list.iter().filter(|related| is_first(&mut seen, *related));
    list.map(|related| LinkRow { own: own.clone(), related: Holds::Shared(related), _marker: PhantomData }).collect()
}

pub fn links_mut<M, T: EntityValues, const RELATED: usize>(own: Value, list: &mut [T]) -> Vec<LinkRow<'_, M, T, RELATED>> {
    let mut seen = HashSet::new();
    let list = list.iter_mut().filter(|related| is_first(&mut seen, &**related));
    list.map(|related| LinkRow { own: own.clone(), related: Holds::Mutable(related), _marker: PhantomData }).collect()
}

impl<M, T, const RELATED: usize> LinkRow<'_, M, T, RELATED> {
    fn related(&self) -> &T {
        match &self.related {
            Holds::Shared(related) => related,
            Holds::Mutable(related) => related,
        }
    }
}

impl<M: ManyToMany, T: EntityValues, const RELATED: usize> LinkRow<'_, M, T, RELATED> {
    /// The link to the related entity.
    const TO_RELATED: Link = Link {
        entity: at(RELATED),
        related: T::KEY,
        single: true,
        on_dependent: true,
        required: false,
        between: None,
    };
}

impl<M: ManyToMany, T: EntityValues, const RELATED: usize> Entity for LinkRow<'_, M, T, RELATED> {
    type Columns = ();

    const TABLE: &'static str = M::TABLE;
    const COLUMNS: &'static [&'static str] = M::COLUMNS;

    fn columns_in(_: Option<u8>) -> Self::Columns {}

    // Each side has a navigation of its own, by which the snapshots of the two are told apart.
    fn visit_related<V: RelatedVisitor>(&self, visitor: &mut V) {
        visitor.visit(RELATED, Self::TO_RELATED, Memory::of_one(true), std::iter::once(self.related()));
    }

    fn visit_related_mut<V: RelatedVisitorMut>(&mut self, visitor: &mut V) {
        if let Holds::Mutable(related) = &mut self.related {
            visitor.visit(RELATED, std::iter::once(&mut **related));
        }
    }
}

/// The type of the key of `E`, for a column that refers to it.
const fn key_type<E: EntityValues>() -> (&'static str, bool) {
    if E::KEY[0] < E::COLUMN_TYPES.len() { (E::COLUMN_TYPES[E::KEY[0]].0, false) } else { ("", false) }
}

const fn key_store<E: EntityValues>() -> super::row::ColumnStore {
    if E::KEY[0] < E::COLUMN_STORES.len() { E::COLUMN_STORES[E::KEY[0]] } else { (super::StoreType::Unknown, false) }
}

impl<M: ManyToMany, T: EntityValues, const RELATED: usize> EntityValues for LinkRow<'_, M, T, RELATED> {
    type Key = (<M::First as EntityValues>::Key, <M::Second as EntityValues>::Key);

    const KEY: &'static [usize] = &[0, 1];
    const GENERATED: &'static [usize] = &[];
    const COLUMN_TYPES: &'static [(&'static str, bool)] = &[key_type::<M::First>(), key_type::<M::Second>()];
    const COLUMN_STORES: &'static [super::row::ColumnStore] = &[key_store::<M::First>(), key_store::<M::Second>()];
    const FOREIGN_KEYS: &'static [ForeignKey] = &[ForeignKey::to::<M::First>(FIRST), ForeignKey::to::<M::Second>(SECOND)];
    const LINKS_TO: Option<&'static str> = Some(T::TABLE);

    fn values(&self) -> Vec<Value> {
        let related = self.related().values().swap_remove(T::KEY[0]);
        if RELATED == 0 { vec![related, self.own.clone()] } else { vec![self.own.clone(), related] }
    }

    fn is_link_of(&self, snapshot: &Snapshot) -> bool {
        let values = self.related().values();
        snapshot.related_at(RELATED).any(|related| related.is_of::<T>(&values))
    }
}

/// The table between, for `ensure_created` and migrations.
#[cfg(feature = "dbctx")]
pub fn table_between<M: ManyToMany + 'static>() -> super::TableSchema {
    super::TableSchema::of::<LinkRow<'static, M, M::Second, 1>>()
}
