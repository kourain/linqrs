//! The indexes and foreign keys that an entity declares for its table, like `HasIndex` and
//! `HasForeignKey` of Entity Framework.

// Only the tables that a context creates, and the order in which it saves, use them.
#![cfg_attr(not(feature = "dbctx"), allow(dead_code))]

use super::EntityValues;
use super::entity::assert_key;
#[cfg(feature = "dbctx")]
use super::TableSchema;

/// An index of an entity's table, like `HasIndex` of Entity Framework. `#[derive(Entity)]` makes
/// one from `#[entity(index)]`, or `#[entity(unique)]` for `IsUnique()`: on a field, or on the
/// struct with the names of the fields, for an index of several.
///
/// ```no_run
/// use linqrs::query;
/// use linqrs::query::{Entity, TableSchema};
///
/// #[derive(Entity)]
/// #[entity(table = "posts")]
/// #[entity(index(author, descending(stars), filter = "stars > 0"))]
/// struct Post {
///     id: i64,
///     #[entity(unique)]
///     slug: String,
///     author: String,
///     stars: i32,
/// }
///
/// assert_eq!(
///     TableSchema::of::<Post>().index_sql(),
///     [
///         r#"CREATE UNIQUE INDEX "IX_posts_slug" ON "posts" ("slug")"#,
///         r#"CREATE INDEX "IX_posts_author_stars" ON "posts" ("author", "stars" DESC) WHERE stars > 0"#,
///     ]
/// );
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Index {
    pub(crate) columns: &'static [usize],
    pub(crate) unique: bool,
    pub(crate) descending: &'static [usize],
    pub(crate) name: Option<&'static str>,
    pub(crate) filter: Option<&'static str>,
}

impl Index {
    /// An index of the columns at the positions `columns` in
    /// [`COLUMNS`](super::Entity::COLUMNS), in that order.
    pub const fn on(columns: &'static [usize]) -> Self {
        assert!(!columns.is_empty(), "an index needs a column");
        Index {
            columns,
            unique: false,
            descending: &[],
            name: None,
            filter: None,
        }
    }

    /// No two rows have the same values in the columns, like `IsUnique()`. Rows with a `NULL` in
    /// one of them are never the same.
    pub const fn unique(self) -> Self {
        Index { unique: true, ..self }
    }

    /// Sorts the columns at the positions `columns` from the greatest value, like
    /// `IsDescending()`.
    pub const fn descending(self, columns: &'static [usize]) -> Self {
        Index { descending: columns, ..self }
    }

    /// Names the index, like `HasDatabaseName()`. By default it is `IX_`, the table and the
    /// columns, as in Entity Framework.
    pub const fn name(self, name: &'static str) -> Self {
        Index { name: Some(name), ..self }
    }

    /// Leaves the rows for which the SQL `condition` is not true out of the index, like
    /// `HasFilter()`.
    pub const fn filter(self, condition: &'static str) -> Self {
        Index { filter: Some(condition), ..self }
    }
}

/// A foreign key of an entity's table: its columns hold the key of a row of another table, as
/// `HasOne<P>().WithMany().HasForeignKey(...)` declares it in Entity Framework.
/// `#[derive(Entity)]` makes one from `#[entity(foreign_key = Blog)]` on a field, or from
/// `#[entity(foreign_key(shelf, place, references = Slot))]` on the struct for a key of several.
///
/// ```no_run
/// use linqrs::query;
/// use linqrs::query::{Entity, TableSchema};
///
/// #[derive(Entity)]
/// #[entity(table = "blogs")]
/// struct Blog {
///     id: i64,
/// }
///
/// #[derive(Entity)]
/// #[entity(table = "posts")]
/// struct Post {
///     id: i64,
///     #[entity(foreign_key = Blog, on_delete = Restrict)]
///     blog_id: i64,
/// }
///
/// assert!(TableSchema::of::<Post>().create_sql().ends_with(
///     r#"CONSTRAINT "FK_posts_blogs_blog_id" FOREIGN KEY ("blog_id") REFERENCES "blogs" ("id") ON DELETE RESTRICT)"#
/// ));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ForeignKey {
    pub(crate) columns: &'static [usize],
    pub(crate) principal: Principal,
    pub(crate) on_delete: Option<DeleteBehavior>,
    pub(crate) name: Option<&'static str>,
}

/// The entity that a foreign key refers to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Principal {
    pub(crate) table: &'static str,
    pub(crate) columns: &'static [&'static str],
    /// The positions of the columns to which it refers: the primary key, or others that are unique.
    pub(crate) key: &'static [usize],
    /// The positions of the columns that the database generates.
    pub(crate) generated: &'static [usize],
    /// Its own foreign keys, one of which may refer to the table with this one in turn.
    pub(crate) foreign_keys: fn() -> &'static [ForeignKey],
    /// Its table, which may refer to the table with the foreign key in turn.
    #[cfg(feature = "dbctx")]
    pub(crate) schema: fn() -> TableSchema,
}

impl ForeignKey {
    /// The columns at the positions `columns` in [`COLUMNS`](super::Entity::COLUMNS) refer to
    /// the key of `P`, in the order of its fields. In a constant, as `#[derive(Entity)]` uses it,
    /// it does not compile when they are not as many.
    pub const fn to<P: EntityValues>(columns: &'static [usize]) -> Self {
        assert_key::<P>();
        Self::to_columns::<P>(columns, P::KEY)
    }

    /// The columns refer to those of `P` at the positions `key`, which have a unique index without a filter with the same
    /// columns in the same order, like `HasPrincipalKey()`. In a constant, it does not compile without one.
    pub const fn to_columns<P: EntityValues>(columns: &'static [usize], key: &'static [usize]) -> Self {
        assert!(columns.len() == key.len(), "a foreign key has as many fields as the key that it refers to");
        assert!(is_same(key, P::KEY) || is_unique::<P>(key), "`principal_key` needs a unique index on the same fields in the same order: mark the field with `#[entity(unique)]`");
        let mut index = 0;
        while index < key.len() {
            assert!(key[index] >= P::COLUMN_TYPES.len() || !P::COLUMN_TYPES[key[index]].1, "`principal_key` cannot name an `Option`: a row without a value is none to refer to");
            index += 1;
        }
        ForeignKey {
            columns,
            principal: Principal {
                table: P::TABLE,
                columns: P::COLUMNS,
                key,
                generated: P::GENERATED,
                foreign_keys: || P::FOREIGN_KEYS,
                #[cfg(feature = "dbctx")]
                schema: TableSchema::of::<P>,
            },
            on_delete: None,
            name: None,
        }
    }

    /// What happens to the rows that refer to a row that is deleted, like `OnDelete()`. By
    /// default it is [`Cascade`](DeleteBehavior::Cascade), or
    /// [`NoAction`](DeleteBehavior::NoAction) when a column can be `NULL`.
    pub const fn on_delete(self, behavior: DeleteBehavior) -> Self {
        ForeignKey {
            on_delete: Some(behavior),
            ..self
        }
    }

    /// Names the constraint, like `HasConstraintName()`. By default it is `FK_`, the two tables
    /// and the columns, as in Entity Framework.
    pub const fn name(self, name: &'static str) -> Self {
        ForeignKey { name: Some(name), ..self }
    }
}

const fn is_same(left: &[usize], right: &[usize]) -> bool {
    let mut index = 0;
    while index < left.len() && index < right.len() && left[index] == right[index] {
        index += 1;
    }
    index == left.len() && index == right.len()
}

/// Whether a value of the columns belongs to one row.
const fn is_unique<P: EntityValues>(columns: &[usize]) -> bool {
    let mut index = 0;
    while index < P::INDEXES.len() {
        let found = &P::INDEXES[index];
        if found.unique && found.filter.is_none() && is_same(found.columns, columns) {
            return true;
        }
        index += 1;
    }
    false
}

/// What the database does with the rows that refer to a row that is deleted, like
/// `DeleteBehavior` of Entity Framework.
///
/// Entity Framework has more of them, for what a context does with the entities it tracks, such as
/// `ClientSetNull`, its default when the foreign key can be `NULL`. In the database they are all
/// `NoAction`. Here a context does not change the entities that it tracks.
///
/// As in Entity Framework, it also says what becomes of an entity that `update` finds missing in a list
/// and whose foreign key cannot be `NULL`: `Cascade` deletes it, and with the others the save fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteBehavior {
    /// Deletes them too. The default of a foreign key without an `Option`.
    Cascade,
    /// Sets their foreign key to `NULL`.
    SetNull,
    /// Refuses to delete the row.
    Restrict,
    /// Refuses to delete the row, unless the rows that refer to it are gone when the statement
    /// ends. The default of a foreign key with an `Option`.
    NoAction,
}
