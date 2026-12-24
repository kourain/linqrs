//! New rows that are saved with those that refer to them: `temporary_key` stands for a key that the
//! database has yet to generate, like the temporary values of Entity Framework.

mod db_common;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use db_common::{TempFile, at_every_wait, cancel_after, cancel_commit};
use linqrs::query;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{Added, Change, ChangeQueue, DataSource, DbContext, Entity, EntityValues, ForeignKey, QueryError, SharedConnection, Sqlite, Table, TableSchema, TemporaryKey, Value};

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(unique)]
    url: String,
}

/// Its key has 32 bits.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "authors")]
struct Author {
    id: i32,
    name: String,
    #[entity(foreign_key = Author)]
    editor_id: Option<i32>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    #[entity(foreign_key = Author, on_delete = SetNull)]
    author_id: Option<i32>,
    title: String,
    #[entity(row_version)]
    version: i64,
}

/// A join table: its key is made of foreign keys.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "likes")]
struct Like {
    #[entity(key, foreign_key = Post)]
    post_id: i64,
    #[entity(key, foreign_key = Author)]
    author_id: i32,
    stars: i32,
}

/// One row at most for each author: the key is the foreign key.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "profiles")]
struct Profile {
    #[entity(key, foreign_key = Author)]
    author_id: i32,
    bio: String,
}

/// Its key is the one of a profile, which is the one of an author.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "avatars")]
struct Avatar {
    #[entity(key, foreign_key = Profile)]
    author_id: i32,
    file: String,
}

/// A foreign key of two fields.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "reports")]
#[entity(foreign_key(post, reader, references = Like))]
struct Report {
    id: i64,
    text: String,
    post: Option<i64>,
    reader: Option<i32>,
}

/// Each place of a blog has one.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "pages")]
#[entity(unique(blog_id, place))]
struct Page {
    id: i64,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    place: i32,
    #[entity(foreign_key = Author, on_delete = SetNull)]
    author_id: Option<i32>,
}

/// It refers to blogs without a foreign key.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "notes")]
struct Note {
    id: i64,
    blog_id: i64,
    score: i32,
}

type Blocking = SharedConnection<rusqlite::Connection>;
type Async = SharedConnection<SqliteConnection>;

#[derive(DbContext)]
struct Db<S: DataSource> {
    blog: Table<Blog, S>,
    author: Table<Author, S>,
    post: Table<Post, S>,
    like: Table<Like, S>,
    profile: Table<Profile, S>,
    avatar: Table<Avatar, S>,
    report: Table<Report, S>,
    page: Table<Page, S>,
    note: Table<Note, S>,
}

/// Each table has other keys, so that no wrong one is right by chance: the first blog is 11, the
/// first author 21, the first post 31 and the first report 41.
const FIRST_KEYS: &str = "INSERT INTO sqlite_sequence (name, seq) VALUES ('blogs', 10), ('authors', 20), ('posts', 30), ('reports', 40)";

fn open() -> Db<Blocking> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.source().lock().execute_batch(FIRST_KEYS).unwrap();
    db
}

async fn open_async(url: &str) -> Db<Async> {
    let db = Db::new(SharedConnection::connect(url).await.unwrap());
    db.ensure_created_async().await.unwrap();
    linqrs::query::sqlx::query(FIRST_KEYS).execute(&mut *db.source().lock().await.unwrap()).await.unwrap();
    db
}

fn blog(url: &str) -> Blog {
    Blog { id: 0, url: url.to_owned() }
}

fn author(name: &str, editor_id: Option<i32>) -> Author {
    Author { id: 0, name: name.to_owned(), editor_id }
}

fn post(blog_id: i64, author_id: Option<i32>, title: &str) -> Post {
    Post {
        id: 0,
        blog_id,
        author_id,
        title: title.to_owned(),
        version: 1,
    }
}

/// The blogs and the posts in the database.
fn saved(db: &Db<Blocking>) -> (Vec<Blog>, Vec<Post>) {
    let blogs = query!(db.blog.as_no_tracking().order_by(|b| b.id)).to_list().unwrap();
    (blogs, query!(db.post.as_no_tracking().order_by(|p| p.id)).to_list().unwrap())
}

async fn saved_async(db: &Db<Async>) -> (Vec<Blog>, Vec<Post>) {
    let blogs = query!(db.blog.as_no_tracking().order_by(|b| b.id)).to_list_async().await.unwrap();
    (blogs, query!(db.post.as_no_tracking().order_by(|p| p.id)).to_list_async().await.unwrap())
}

/// The table, the column and the other table of the error, and its text.
fn temporary<T: std::fmt::Debug>(result: Result<T, QueryError>) -> (&'static str, &'static str, Option<&'static str>, String) {
    match result {
        Err(ref error @ QueryError::TemporaryKey { table, column, key_of }) => (table, column, key_of, error.to_string()),
        other => panic!("{other:?}"),
    }
}

fn violates<T: std::fmt::Debug>(result: Result<T, QueryError>, constraint: &str) -> bool {
    result.unwrap_err().to_string().contains(&format!("{constraint} constraint failed"))
}

// Rows that refer to new ones

#[test]
fn a_new_row_is_saved_with_those_that_refer_to_it() {
    let db = open();
    let mut blog = blog("one");
    let added = db.blog.add(&blog);
    let mut posts = ["First", "Second"].map(|title| post(added.temporary_key(), None, title));
    let added_posts = db.post.add_range(&posts);
    assert_eq!((added.key(), added_posts[0].key(), added_posts[0].assign_key(&mut posts[0])), (None, None, false));
    assert_eq!(db.save_changes().unwrap(), 3);

    // Every entity gets its own key and that of the blog.
    assert!(added.assign_key(&mut blog));
    for (added, post) in added_posts.iter().zip(&mut posts) {
        assert!(added.assign_key(post));
    }
    assert_eq!((blog.id, posts.each_ref().map(|post| (post.id, post.blog_id))), (11, [(31, 11), (32, 11)]));
    assert_eq!(saved(&db), (vec![blog.clone()], posts.to_vec()));

    // The context knows the rows by these keys, so nothing changed.
    db.blog.update(&blog);
    db.post.update_range(&posts);
    assert!(!db.source().has_changes());
}

#[tokio::test]
async fn a_new_row_is_saved_with_those_that_refer_to_it_async() {
    let db = open_async("sqlite::memory:").await;
    let mut blog = blog("one");
    let added = db.blog.add(&blog);
    let temporary = added.temporary_key();
    let mut posts = ["First", "Second"].map(|title| post(added.temporary_key(), None, title));
    let added_posts = db.post.add_range(&posts);
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    assert!(added.assign_key(&mut blog));
    for (added, post) in added_posts.iter().zip(&mut posts) {
        assert!(added.assign_key(post));
    }
    assert_eq!((blog.id, posts.each_ref().map(|post| (post.id, post.blog_id))), (11, [(31, 11), (32, 11)]));
    assert_eq!(saved_async(&db).await, (vec![blog.clone()], posts.to_vec()));

    // The temporary key still finds the row.
    let mut copy = Blog { id: temporary, url: "other".into() };
    assert!(db.blog.reload_async(&mut copy).await.unwrap());
    assert_eq!(copy, blog);
}

#[test]
fn rows_that_wait_for_different_ones_stay_apart() {
    let db = open();
    let blogs = db.blog.add_range(&["one", "two", "three"].map(blog));
    let authors = db.author.add_range(&[author("Ann", None), author("Bob", None)]);
    for (blog, writer) in [(2, 1), (0, 0), (1, 1), (0, 1)] {
        db.post.add(&post(blogs[blog].temporary_key(), Some(authors[writer].temporary_key()), &format!("{blog} by {writer}")));
    }
    assert_eq!(db.save_changes().unwrap(), 9);
    let posts: Vec<_> = saved(&db).1.into_iter().map(|post| (post.blog_id, post.author_id, post.title)).collect();
    let expected = [(13, 22, "2 by 1"), (11, 21, "0 by 0"), (12, 22, "1 by 1"), (11, 22, "0 by 1")];
    assert_eq!(posts, expected.map(|(blog, author, title)| (blog, Some(author), title.to_owned())));
}

/// The temporary key of an author is also the one of its profile, and that of a post is a part of
/// the key of its likes.
#[test]
fn a_key_that_is_a_foreign_key_waits_too() {
    let db = open();
    let blog = db.blog.add(&blog("one")).temporary_key();
    let ann = db.author.add(&author("Ann", None)).temporary_key();
    let bob = db.author.add(&author("Bob", Some(ann))).temporary_key();
    let post = db.post.add(&post(blog, Some(ann), "First")).temporary_key();
    db.profile.add(&Profile { author_id: ann, bio: "new".into() });
    db.avatar.add(&Avatar { author_id: ann, file: "ann.png".into() });
    let mut like = Like { post_id: post, author_id: bob, stars: 4 };
    let added = db.like.add(&like);
    let mut report = Report { id: 0, text: "spam".into(), post: Some(post), reader: Some(bob) };
    let reported = db.report.add(&report);
    assert_eq!(db.save_changes().unwrap(), 8);

    assert_eq!(query!(db.author.order_by(|a| a.id)).to_list().unwrap()[1], Author { id: 22, name: "Bob".into(), editor_id: Some(21) });
    assert_eq!(db.profile.to_list().unwrap()[0].author_id, 21);
    assert_eq!(db.avatar.to_list().unwrap()[0].author_id, 21);
    assert_eq!(db.like.to_list().unwrap(), [Like { post_id: 31, author_id: 22, stars: 4 }]);
    // A copy with the temporary keys still finds its row.
    like.stars = 5;
    db.like.update(&like);
    db.avatar.remove(&Avatar { author_id: ann, file: String::new() });
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((db.like.as_no_tracking().to_list().unwrap()[0].stars, db.avatar.to_list().unwrap()), (5, Vec::new()));

    // An entity without a generated key gets those of the others.
    assert!(added.assign_key(&mut like) && reported.assign_key(&mut report));
    assert_eq!((like.post_id, like.author_id, added.key()), (31, 22, None));
    assert_eq!((report.id, report.post, report.reader), (41, Some(31), Some(22)));
}

#[test]
fn a_row_moves_to_a_new_one() {
    for is_tracked in [true, false] {
        let db = open();
        let old = db.blog.add(&blog("old"));
        db.post.add(&post(old.temporary_key(), None, "First"));
        db.save_changes().unwrap();
        let mut moved = db.post.first().execute().unwrap();
        if !is_tracked {
            db.source().discard_changes();
        }

        let new = db.blog.add(&blog("new"));
        moved.blog_id = new.temporary_key();
        let updated = db.post.update(&moved);
        assert!(!updated.assign_key(&mut moved));
        db.blog.remove(&Blog { id: old.key().unwrap(), url: "old".into() });
        assert_eq!(db.save_changes().unwrap(), 3, "tracked: {is_tracked}");
        assert!(updated.assign_key(&mut moved) && updated.assign_row_version(&mut moved));
        assert_eq!((moved.blog_id, moved.version), (12, 2));
        assert_eq!(saved(&db), (vec![Blog { id: 12, url: "new".into() }], vec![moved]));
    }
}

/// An update finds the row by the token that the change before it leaves.
#[test]
fn a_concurrency_token_can_be_a_temporary_key() {
    #[derive(Entity, Debug, PartialEq)]
    #[entity(table = "tickets")]
    struct Ticket {
        id: i64,
        #[entity(foreign_key = Blog, concurrency_token)]
        blog_id: i64,
    }

    let db = open();
    db.source().lock().execute_batch(TableSchema::of::<Ticket>().create_sql()).unwrap();
    let tickets: Table<Ticket, Blocking> = Table::from_source(db.source().clone());
    let [one, two] = ["one", "two"].map(|url| db.blog.add(&blog(url)).temporary_key());
    let id = tickets.add(&Ticket { id: 0, blog_id: one }).temporary_key();
    tickets.update(&Ticket { id, blog_id: two });
    assert_eq!(db.save_changes().unwrap(), 4);
    // The context knows the last one.
    tickets.update(&Ticket { id: 1, blog_id: 12 });
    assert!(!db.source().has_changes());
    assert_eq!(tickets.to_list().unwrap(), [Ticket { id: 1, blog_id: 12 }]);
}

/// Entity Framework needs two saves for them, since each one would have to be the first.
#[test]
fn an_update_makes_new_rows_refer_to_each_other_or_to_themselves() {
    let db = open();
    let ann = db.author.add(&author("Ann", None)).temporary_key();
    let bob = db.author.add(&author("Bob", Some(ann))).temporary_key();
    let eve = db.author.add(&author("Eve", None)).temporary_key();
    db.author.update(&Author { id: ann, ..author("Ann", Some(bob)) });
    db.author.update(&Author { id: eve, ..author("Eve", Some(eve)) });
    assert_eq!(db.save_changes().unwrap(), 5);
    let editors: Vec<_> = query!(db.author.order_by(|a| a.id)).to_list().unwrap().iter().map(|a| (a.id, a.editor_id)).collect();
    assert_eq!(editors, [(21, Some(22)), (22, Some(21)), (23, Some(23))]);
}

// Keys

/// Entities with a key of the type `$key`, and what their first two temporary keys are.
macro_rules! keys {
    ($($module:ident: $key:ty),*) => {$(
        mod $module {
            use super::*;

            #[derive(Entity, Debug)]
            #[entity(table = "parents")]
            pub struct Parent {
                id: $key,
            }

            #[derive(Entity, Debug)]
            #[entity(table = "children")]
            pub struct Child {
                id: i64,
                #[entity(foreign_key = Parent)]
                parent_id: $key,
                #[entity(foreign_key = Parent)]
                other_id: Option<$key>,
            }

            #[derive(DbContext)]
            struct Family {
                parent: Table<Parent, Blocking>,
                child: Table<Child, Blocking>,
            }

            pub fn temporary() -> [i128; 2] {
                let db = Family::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
                db.ensure_created().unwrap();
                let parents = db.parent.add_range(&[Parent { id: 0 }, Parent { id: 0 }]);
                let keys = [parents[0].temporary_key(), parents[1].temporary_key()];
                let mut child = Child { id: 0, parent_id: keys[1], other_id: Some(keys[0]) };
                let added = db.child.add(&child);
                assert_eq!(db.save_changes().unwrap(), 3);
                assert!(added.assign_key(&mut child));
                assert_eq!((child.id, child.parent_id, child.other_id), (1, 2, Some(1)));
                let saved = db.child.as_no_tracking().first().execute().unwrap();
                assert_eq!((saved.id, saved.parent_id, saved.other_id), (1, 2, Some(1)));
                keys.map(|key| key as i128)
            }
        }
    )*};
}

keys!(i32_keys: i32, u32_keys: u32, i64_keys: i64, u64_keys: u64);

/// They are as far from the keys of a database as those of Entity Framework.
#[test]
fn every_type_of_key_of_32_or_64_bits_has_temporary_ones() {
    let least = [(i32_keys::temporary(), i128::from(i32::MIN) + 1000), (i64_keys::temporary(), i128::from(i64::MIN) + 1000)];
    for ([one, other], first) in least {
        assert!((first..other).contains(&one) && other < first + 1_000_000, "{one}, {other}");
    }
    // No column has a number above that of an `i64`.
    let most = [(u32_keys::temporary(), i128::from(u32::MAX) - 1000), (u64_keys::temporary(), i128::from(i64::MAX) - 1000)];
    for ([one, other], first) in most {
        assert!((other + 1..=first).contains(&one) && other > first - 1_000_000, "{one}, {other}");
    }

    assert_eq!((Blog::TEMPORARY_KEY, Author::TEMPORARY_KEY), (i64::MIN + 1000, i64::from(i32::MIN) + 1000));
    // Only a generated key has them.
    assert_eq!((Like::TEMPORARY_KEY, Profile::TEMPORARY_KEY), (0, 0));
}

/// Temporary keys of 16 bits could be those of a database, so there are none. The context still
/// tells the new rows apart from all others.
#[test]
fn new_rows_with_small_keys_stay_apart() {
    #[derive(Entity, Debug, PartialEq)]
    #[entity(table = "smalls")]
    struct Small {
        id: i16,
    }
    assert_eq!((Small::GENERATED, Small::TEMPORARY_KEY), (&[0][..], 0));

    let db = open();
    db.source().lock().execute_batch(TableSchema::of::<Small>().create_sql()).unwrap();
    let small: Table<Small, Blocking> = Table::from_source(db.source().clone());
    let added = small.add_range(&[Small { id: 0 }, Small { id: 0 }]);
    for id in i16::MIN..=i16::MAX {
        small.detach(&Small { id });
    }
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((added[0].key(), added[1].key(), small.to_list().unwrap()), (Some(1), Some(2), vec![Small { id: 1 }, Small { id: 2 }]));
}

/// An entity written by hand sets what the derive sets, here for a key of a type of its own.
#[test]
fn an_entity_written_by_hand_has_temporary_keys() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct PageId(i64);

    impl From<i64> for PageId {
        fn from(key: i64) -> Self {
            PageId(key)
        }
    }

    impl TemporaryKey for PageId {}

    #[derive(Entity)]
    #[entity(table = "pages")]
    struct Columns {
        id: i64,
        number: i64,
        parent: Option<i64>,
    }
    #[derive(Debug, PartialEq)]
    struct Page {
        id: PageId,
        number: i64,
        parent: Option<PageId>,
    }

    impl Entity for Page {
        type Columns = ColumnsColumns;
        const TABLE: &'static str = Columns::TABLE;
        const COLUMNS: &'static [&'static str] = Columns::COLUMNS;

        fn columns_in(table: Option<u8>) -> ColumnsColumns {
            Columns::columns_in(table)
        }
    }

    impl EntityValues for Page {
        type Key = PageId;
        const KEY: &'static [usize] = &[0];
        // The database chooses the number of a page too.
        const GENERATED: &'static [usize] = &[0, 1];
        const TEMPORARY_KEY: i64 = i64::MIN + 1000;
        const FOREIGN_KEYS: &'static [ForeignKey] = &[ForeignKey::to::<Page>(&[2])];

        fn values(&self) -> Vec<Value> {
            let parent = self.parent.map_or(Value::Null, |parent| Value::Int(parent.0));
            vec![Value::Int(self.id.0), Value::Int(self.number), parent]
        }

        fn set_generated_key(&mut self, key: i64) {
            self.id = PageId(key);
        }

        fn set_foreign_key(&mut self, position: usize, key: Value) {
            let Value::Int(key) = key else { panic!("{key:?}") };
            assert_eq!(position, 2);
            self.parent = Some(PageId(key));
        }
    }

    let connection = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    let create = "CREATE TABLE pages (id INTEGER PRIMARY KEY, number INTEGER DEFAULT 5, parent INTEGER REFERENCES pages (id))";
    connection.lock().execute_batch(create).unwrap();
    let pages: Table<Page, Blocking> = Table::from_source(connection.clone());
    let page = |parent, number| Page { id: PageId(0), number, parent };
    pages.add(&page(None, 0));
    let parent = pages.add(&page(None, 0));
    let mut child = page(Some(parent.temporary_key()), 8);
    let added = pages.add(&child);
    let inserts = connection.pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect::<Vec<_>>();
    assert_eq!(inserts[1..], [r#"INSERT INTO "pages" ("parent") VALUES (?) RETURNING "id""#, r#"INSERT INTO "pages" ("number", "parent") VALUES (?, ?) RETURNING "id""#]);
    assert_eq!(connection.save_changes().unwrap(), 3);
    assert!(added.assign_key(&mut child));
    assert_eq!(child, Page { id: PageId(3), number: 8, parent: Some(PageId(2)) });
    let numbers: Vec<(i64, i64, Option<i64>)> = query!(Columns::query().select(|p| (p.id, p.number, p.parent))).with_source(connection).to_list().unwrap();
    assert_eq!(numbers, [(1, 5, None), (2, 5, None), (3, 8, Some(2))]);
}

#[test]
fn a_saved_row_has_its_real_key() {
    let db = open();
    let one = db.blog.add(&blog("one"));
    let temporary = one.temporary_key();
    assert_eq!(one.temporary_key(), temporary);
    // A key that the entity has is the real one from the start.
    let seven = db.blog.add(&Blog { id: 7, url: "seven".into() });
    assert_eq!(seven.temporary_key(), 7);
    db.post.add(&post(seven.temporary_key(), None, "First"));
    db.save_changes().unwrap();
    assert_eq!((one.temporary_key(), one.key()), (11, Some(11)));
    assert_eq!((seven.temporary_key(), seven.key()), (7, Some(7)));

    // The temporary one stands for it as long as the context lives.
    db.post.add(&post(temporary, None, "Second"));
    db.post.add(&post(one.temporary_key(), None, "Third"));
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).1.iter().map(|post| post.blog_id).collect::<Vec<_>>(), [7, 11, 11]);
}

/// The keys of two tables that refer to each other lead to no generated one, so a number in them is
/// only a number.
#[test]
fn keys_that_refer_to_each_other_have_no_temporary_ones() {
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "left_halves")]
    struct Left {
        #[entity(key, foreign_key = Right)]
        id: i32,
    }
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "right_halves")]
    struct Right {
        #[entity(key, foreign_key = Left)]
        id: i32,
    }

    let db = open();
    let number = open().author.add(&author("Ann", None)).temporary_key();
    let left: Table<Left, Blocking> = Table::from_source(db.source().clone());
    let right: Table<Right, Blocking> = Table::from_source(db.source().clone());
    let tables = [TableSchema::of::<Left>(), TableSchema::of::<Right>()];
    let sql = tables.map(|table| table.create_sql().to_owned() + ";").concat() + "PRAGMA foreign_keys = OFF";
    db.source().lock().execute_batch(&sql).unwrap();
    left.add(&Left { id: number });
    right.add(&Right { id: number });
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((left.to_list().unwrap(), right.to_list().unwrap()), (vec![Left { id: number }], vec![Right { id: number }]));
}

/// Every call that takes an entity takes a copy with the temporary key too.
#[test]
fn a_copy_with_the_temporary_key_is_the_saved_row() {
    let db = open();
    let mut copy = blog("one");
    copy.id = db.blog.add(&copy).temporary_key();
    let temporary = copy.id;
    assert!(!db.blog.reload(&mut copy).unwrap(), "there is no row yet");
    assert_eq!(db.save_changes().unwrap(), 1, "it still waits to be added");

    db.blog.update(&copy);
    assert!(!db.source().has_changes());
    copy.url = "two".into();
    let updated = db.blog.update(&copy);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).params, [Value::Text("two".into()), Value::Int(11)]);
    db.blog.detach(&copy);
    assert!(!db.source().has_changes());
    assert!(updated.assign_key(&mut copy));
    assert_eq!(copy.id, 11);

    copy.id = temporary;
    assert!(db.blog.reload(&mut copy).unwrap());
    assert_eq!(copy, Blog { id: 11, url: "one".into() });
    db.blog.remove(&Blog { id: temporary, url: "one".into() });
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).0, []);
}

// The row that waits to be added

#[test]
fn the_temporary_key_finds_the_row_that_waits_to_be_added() {
    let queued = |change: fn(&Db<Blocking>, Post)| {
        let db = open();
        let blog = db.blog.add(&blog("one"));
        let mut copy = post(blog.temporary_key(), None, "First");
        copy.id = db.post.add(&copy).temporary_key();
        change(&db, copy);
        let written = db.save_changes().unwrap();
        (written, saved(&db).1.into_iter().map(|post| (post.id, post.blog_id, post.title, post.version)).collect::<Vec<_>>())
    };
    // The queue always reads as if each change was saved on its own.
    let update = queued(|db, copy| drop(db.post.update(&Post { title: "Other".into(), ..copy })));
    assert_eq!(update, (3, vec![(31, 11, "Other".into(), 2)]));
    assert_eq!(queued(|db, copy| db.post.remove(&copy)), (3, Vec::new()));
    assert_eq!(queued(|db, copy| db.post.detach(&copy)), (1, Vec::new()));
    // It is one entity, which is added once, with its last values.
    let again = queued(|db, copy| drop(db.post.add(&Post { title: "Again".into(), ..copy })));
    assert_eq!(again, (2, vec![(31, 11, "Again".into(), 1)]));
    let kept = queued(|db, copy| {
        db.post.remove(&copy);
        db.post.update(&Post { title: "Kept".into(), ..copy.clone() });
        db.post.remove(&copy);
        db.post.add(&copy);
    });
    assert_eq!(kept, (2, vec![(31, 11, "First".into(), 1)]));
}

#[test]
fn an_entity_that_is_added_again_keeps_its_key() {
    let db = open();
    let first = db.blog.add(&blog("one"));
    let child = db.post.add(&post(first.temporary_key(), None, "First"));
    db.blog.detach(&Blog { id: first.temporary_key(), url: String::new() });
    let again = db.blog.add(&Blog { id: first.temporary_key(), url: "again".into() });
    assert_eq!(again.temporary_key(), first.temporary_key());
    // The insert comes after the post now, but the save writes it first.
    assert_eq!(db.source().pending_changes().iter().map(Change::table).collect::<Vec<_>>(), ["posts", "blogs"]);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((first.key(), again.key(), child.key()), (Some(11), Some(11), Some(31)));
    assert_eq!(saved(&db).0, [Blog { id: 11, url: "again".into() }]);

    // At its old place in the queue, it is still found by the key.
    let two = db.blog.add_range(&[blog("two"), blog("three")]);
    let copy = Blog { id: two[0].temporary_key(), url: "other".into() };
    db.blog.add(&copy);
    assert_eq!(db.source().pending_changes()[0], Change::insert(&blog("other")));
    db.blog.detach(&copy);
    assert_eq!((db.save_changes().unwrap(), saved(&db).0[1].url.as_str()), (1, "three"));
}

/// A change that is queued by hand has the temporary keys too.
#[test]
fn a_change_of_ones_own_has_temporary_keys() {
    let db = open();
    let one = db.blog.add(&blog("one"));
    db.source().queue(Change::insert(&Blog { id: one.temporary_key(), url: "again".into() }));
    assert_eq!((db.save_changes().unwrap(), saved(&db).0), (1, vec![Blog { id: 11, url: "again".into() }]));

    let db = open();
    let blog_key = db.blog.add(&blog("one")).temporary_key();
    let mut copy = post(blog_key, None, "First");
    copy.id = db.post.add(&copy).temporary_key();
    db.source().queue(Change::insert(&post(blog_key, None, "Second")));
    db.source().queue(Change::update(&Post { title: "Other".into(), ..copy.clone() }));
    assert_eq!(db.save_changes().unwrap(), 4);
    db.source().queue(Change::delete(&Post { version: 2, ..copy }));
    db.source().queue(Change::insert(&Note { id: 0, blog_id: 3, score: 0 }));
    db.source().queue(Change::insert(&post(blog_key, None, "Third")));
    assert_eq!(db.save_changes().unwrap(), 3);
    let posts: Vec<_> = saved(&db).1.into_iter().map(|post| (post.id, post.blog_id, post.title)).collect();
    assert_eq!(posts, [(32, 11, "Second".into()), (33, 11, "Third".into())]);
}

/// Two entity types may share a table. Each knows the row by its own columns.
#[test]
fn an_entity_of_another_type_finds_the_new_row() {
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "authors")]
    struct Name {
        id: i32,
        name: String,
    }

    let db = open();
    let names: Table<Name, Blocking> = Table::from_source(db.source().clone());
    let ann = db.author.add(&author("Ann", None)).temporary_key();
    names.update(&Name { id: ann, name: "Anna".into() });
    // The foreign key names the other type of the same table.
    let bob = names.add(&Name { id: 0, name: "Bob".into() }).temporary_key();
    db.author.add(&author("Eve", Some(bob)));
    assert_eq!(db.save_changes().unwrap(), 4);
    let authors: Vec<_> = query!(db.author.order_by(|a| a.id)).to_list().unwrap().into_iter().map(|a| (a.id, a.name, a.editor_id)).collect();
    assert_eq!(authors, [(21, "Anna".into(), None), (22, "Bob".into(), None), (23, "Eve".into(), Some(22))]);

    // It is not the entity that waits to be added, so it is another row with the same key.
    let zoe = db.author.add(&author("Zoe", None)).temporary_key();
    names.add(&Name { id: zoe, name: "Zoe".into() });
    assert!(violates(db.save_changes(), "UNIQUE"));
}

// Saves that fail

#[test]
fn a_failed_save_can_be_corrected_by_the_temporary_key() {
    type Correct = fn(&Db<Blocking>, Blog);
    let corrections: [(&str, Correct); 4] = [
        ("update", |db, blog| drop(db.blog.update(&blog))),
        ("add", |db, blog| drop(db.blog.add(&blog))),
        ("queue", |db, blog| db.source().queue(Change::insert(&blog))),
        ("detach and add", |db, blog| {
            db.blog.detach(&blog);
            db.blog.add(&blog);
        }),
    ];
    for (name, correct) in corrections {
        let db = open();
        db.blog.add(&blog("taken"));
        db.save_changes().unwrap();
        let added = db.blog.add(&blog("taken"));
        let mut child = post(added.temporary_key(), None, "First");
        let added_child = db.post.add(&child);
        assert!(violates(db.save_changes(), "UNIQUE"), "{name}");
        assert_eq!((added.key(), added_child.key(), added_child.assign_key(&mut child)), (None, None, false), "{name}");

        correct(&db, Blog { id: added.temporary_key(), url: "free".into() });
        assert_eq!(db.source().pending_changes().len(), 2, "{name}");
        assert_eq!(db.save_changes().unwrap(), 2, "{name}");
        // SQLite takes back the number of the insert that failed.
        assert_eq!((added.key(), added_child.key()), (Some(12), Some(31)), "{name}");
        assert!(added_child.assign_key(&mut child), "{name}");
        assert_eq!(saved(&db).0[1], Blog { id: 12, url: "free".into() }, "{name}");
        assert_eq!(saved(&db).1, [child], "{name}");
    }
}

#[test]
fn a_failed_save_can_be_tried_again_as_it_is() {
    let db = open();
    let taken = db.blog.add(&blog("taken"));
    db.save_changes().unwrap();
    let added = db.blog.add(&blog("taken"));
    db.post.add(&post(added.temporary_key(), None, "First"));
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.source().lock().execute_batch("UPDATE blogs SET url = 'other'").unwrap();
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((taken.key(), added.key(), saved(&db).1[0].blog_id), (Some(11), Some(12), 12));
}

/// The key stays what the database made it, as in Entity Framework, but the row is gone.
#[test]
fn a_rolled_back_row_can_be_added_again() {
    let db = open();
    let transaction = db.begin_transaction().unwrap();
    let mut copy = blog("one");
    let added = db.blog.add(&copy);
    copy.id = added.temporary_key();
    db.save_changes().unwrap();
    db.post.add(&post(copy.id, None, "First"));
    transaction.rollback().unwrap();
    assert_eq!((added.key(), added.temporary_key()), (Some(11), 11));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.blog.add(&copy);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).0, [Blog { id: 11, url: "one".into() }]);
    assert_eq!(saved(&db).1[0].blog_id, 11);
}

// Temporary keys that no real one can replace

#[test]
fn a_temporary_key_needs_a_foreign_key_to_its_table() {
    let db = open();
    let blog = db.blog.add(&blog("one"));
    let note = db.note.add(&Note { id: 0, blog_id: blog.temporary_key(), score: 0 });
    let text = "`notes.blog_id` has the temporary key of a new row of `blogs`, but it is no foreign key to it, which `#[entity(foreign_key = ...)]` declares";
    assert_eq!(temporary(db.save_changes()), ("notes", "blog_id", Some("blogs"), text.to_owned()));
    // Nothing was written, and the changes still wait.
    assert_eq!((blog.key(), saved(&db).0.len(), db.source().pending_changes().len()), (None, 0, 2));
    db.note.detach(&Note { id: note.temporary_key(), blog_id: 0, score: 0 });
    assert_eq!(db.save_changes().unwrap(), 1);

    // It stays an error once the row has its real key, which the note cannot be given either.
    for column in ["blog_id", "score"] {
        let blog = db.blog.add(&Blog { id: 0, url: column.into() }).temporary_key();
        let author = db.author.add(&author("Ann", None)).temporary_key();
        db.save_changes().unwrap();
        let note = if column == "score" { Note { id: 0, blog_id: 11, score: author } } else { Note { id: 0, blog_id: blog, score: 0 } };
        db.note.add(&note);
        let (_, found, key_of, _) = temporary(db.save_changes());
        assert_eq!((found, key_of), (column, Some(if column == "score" { "authors" } else { "blogs" })));
        // Once the context forgot the row, a number of 32 bits is a value like any other.
        db.source().discard_changes();
        db.note.add(&note);
        match db.save_changes() {
            Ok(written) => assert_eq!((column, written), ("score", 1)),
            error => assert_eq!((column, temporary(error).2), ("blog_id", None)),
        }
        db.source().discard_changes();
    }
}

#[test]
fn a_foreign_key_to_another_table_does_not_take_the_key() {
    let db = open();
    let blog = db.blog.add(&blog("one")).temporary_key();
    let post = db.post.add(&post(blog, None, "First")).temporary_key();
    db.author.add(&Author { id: 5, ..author("Ann", None) });
    // The likes refer to the post, not to its blog.
    db.like.add(&Like { post_id: blog, author_id: 5, stars: 1 });
    assert_eq!(temporary(db.save_changes()).0, "likes");
    db.like.detach(&Like { post_id: blog, author_id: 5, stars: 1 });
    // Nor does a post become the row of a blog.
    db.post.update(&Post { id: blog, blog_id: blog, author_id: None, title: "Other".into(), version: 1 });
    let (table, column, key_of, _) = temporary(db.save_changes());
    assert_eq!((table, column, key_of), ("posts", "id", Some("blogs")));
    db.post.detach(&Post { id: blog, blog_id: blog, author_id: None, title: String::new(), version: 1 });
    db.like.add(&Like { post_id: post, author_id: 5, stars: 1 });
    assert_eq!(db.save_changes().unwrap(), 4);
}

#[test]
fn a_temporary_key_needs_the_insert_of_its_row() {
    let missing = |queue: fn(&Db<Blocking>, &Added<Blog>) -> i64| {
        let db = open();
        let blog = db.blog.add(&blog("one"));
        let key = queue(&db, &blog);
        db.post.add(&post(key, None, "First"));
        let error = temporary(db.save_changes());
        assert_eq!(error.3, "`posts.blog_id` has the temporary key of a row that no change adds before it");
        assert_eq!((error.0, error.1, error.2, saved(&db).0.len()), ("posts", "blog_id", None, 0));
    };
    missing(|db, blog| {
        db.blog.detach(&Blog { id: blog.temporary_key(), url: String::new() });
        blog.temporary_key()
    });
    missing(|db, blog| {
        let key = blog.temporary_key();
        db.source().discard_changes();
        key
    });
    // Another context has other keys.
    missing(|_, _| open().blog.add(&blog("other")).temporary_key());

    // The save that failed did not add it, and now nothing does.
    let db = open();
    let ann = db.author.add(&author("Ann", None)).temporary_key();
    let bob = db.author.add(&author("Bob", Some(ann))).temporary_key();
    db.source().queue(Change::delete(&Author { id: 9, ..author("nobody", None) }));
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    db.author.detach(&Author { id: 9, ..author("nobody", None) });
    db.author.remove(&Author { id: ann, ..author("Ann", None) });
    assert_eq!((temporary(db.save_changes()).0, db.source().pending_changes().len()), ("authors", 1));
    db.author.update(&Author { id: bob, ..author("Bob", None) });
    assert_eq!(db.save_changes().unwrap(), 1);

    // Two new rows cannot both be the first.
    let eve = db.author.add(&author("Eve", None)).temporary_key();
    let zoe = db.author.add(&author("Zoe", Some(eve))).temporary_key();
    db.author.add(&Author { id: eve, ..author("Eve", Some(zoe)) });
    let (table, column, key_of, _) = temporary(db.save_changes());
    assert_eq!((table, column, key_of), ("authors", "editor_id", None));

    // A delete says nothing about the other columns of its row.
    db.source().discard_changes();
    db.author.remove(&Author { id: 21, ..author("Bob", Some(eve)) });
    assert_eq!((db.save_changes().unwrap(), db.author.to_list().unwrap()), (1, Vec::new()));
}

#[tokio::test]
async fn a_temporary_key_without_its_row_fails_async() {
    let db = open_async("sqlite::memory:").await;
    let blog = db.blog.add(&blog("one"));
    db.note.add(&Note { id: 0, blog_id: blog.temporary_key(), score: 0 });
    let (table, column, key_of, _) = temporary(db.save_changes_async().await);
    assert_eq!((table, column, key_of, blog.key()), ("notes", "blog_id", Some("blogs"), None));
    assert_eq!((saved_async(&db).await.0, db.source().pending_changes().len()), (Vec::new(), 2));
}

/// A number of 32 bits is a value like any other in a column that has no generated keys, unless the
/// context gave it to a new row.
#[test]
fn a_value_that_looks_like_a_temporary_key_is_saved() {
    let number = open().author.add(&author("Ann", None)).temporary_key();
    let db = open();
    let note = Note { id: 0, blog_id: 3, score: number };
    let added = db.note.add(&note);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(db.note.first().execute().unwrap(), Note { id: added.key().unwrap(), ..note });
    // The ends of the range are values that programs use.
    for score in [i32::MIN, i32::MIN + 999, i32::MAX, -1] {
        db.note.add(&Note { id: 0, blog_id: i64::MIN, score });
        db.note.add(&Note { id: 0, blog_id: i64::MAX, score });
        db.author.add(&Author { id: score, ..author("Bob", Some(score)) });
    }
    assert_eq!(db.save_changes().unwrap(), 12);

    // In a column with generated keys it is the key of a row that is not there.
    let stranger = Author { id: number, ..author("Ann", None) };
    for queue in [|db, ann| drop(db.author.add(ann)), |db, ann| drop(db.author.update(ann)), |db, ann| db.author.remove(ann)] as [fn(&Db<Blocking>, &Author); 3] {
        queue(&db, &stranger);
        let (table, column, key_of, _) = temporary(db.save_changes());
        assert_eq!((table, column, key_of), ("authors", "id", None));
        db.author.detach(&stranger);
    }
    db.author.add(&author("Eve", Some(number)));
    assert_eq!(temporary(db.save_changes()).1, "editor_id");
}

/// The queue can be taken apart and put together again in another order.
#[test]
fn queued_changes_keep_their_temporary_keys() {
    let db = open();
    let blog = db.blog.add(&blog("one")).temporary_key();
    let ann = db.author.add(&author("Ann", None));
    let post = db.post.add(&post(blog, Some(ann.temporary_key()), "First")).temporary_key();
    db.like.add(&Like { post_id: post, author_id: ann.temporary_key(), stars: 5 });
    let changes = db.source().pending_changes();
    db.source().discard_changes();
    for change in changes.into_iter().rev() {
        db.source().queue(change);
    }
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(ann.key(), Some(21));
    assert_eq!(db.like.to_list().unwrap(), [Like { post_id: 31, author_id: 21, stars: 5 }]);

    // A key in the wrong column stays an error, also before the row that has it.
    let bob = db.author.add(&author("Bob", None)).temporary_key();
    db.note.add(&Note { id: 0, blog_id: 3, score: bob });
    let changes = db.source().pending_changes();
    db.source().discard_changes();
    for change in changes.into_iter().rev() {
        db.source().queue(change);
    }
    let (table, column, key_of, _) = temporary(db.save_changes());
    assert_eq!((table, column, key_of), ("notes", "score", Some("authors")));
}

/// A source that only queues changes.
#[derive(Clone, Default)]
struct Outbox(Rc<RefCell<Vec<Change>>>);

impl DataSource for Outbox {
    type Target = ();

    fn target(&self) -> &() {
        &()
    }
}

impl ChangeQueue for Outbox {
    fn queue(&self, change: Change) {
        self.0.borrow_mut().push(change);
    }
}

#[test]
fn a_source_of_ones_own_queues_inserts() {
    let outbox = Outbox::default();
    let blogs: Table<Blog, Outbox> = Table::from_source(outbox.clone());
    let added = blogs.add(&blog("one"));
    let seven = blogs.add(&Blog { id: 7, url: "seven".into() });
    assert_eq!((added.key(), seven.key(), seven.temporary_key()), (None, None, 7));
    let sql = outbox.0.borrow().iter().map(|change| change.to_sql(&Sqlite).params.len()).collect::<Vec<_>>();
    assert_eq!(sql, [1, 2]);
}

/// Nothing would put the real key in its place.
#[test]
#[should_panic(expected = "the source of the table only queues changes, so it has no temporary keys")]
fn a_source_of_ones_own_has_no_temporary_keys() {
    let blogs: Table<Blog, Outbox> = Table::from_source(Outbox::default());
    blogs.add(&blog("one")).temporary_key();
}

#[test]
fn equal_entities_have_equal_inserts() {
    assert_eq!(Change::insert(&blog("one")), Change::insert(&blog("one")));
    assert_ne!(Change::insert(&blog("one")), Change::insert(&blog("two")));
    assert_ne!(Change::insert(&blog("one")), Change::insert(&Blog { id: 7, url: "one".into() }));
    #[derive(Entity)]
    #[entity(table = "feeds")]
    struct Feed {
        id: i64,
        url: String,
    }
    assert_ne!(Change::insert(&blog("one")), Change::insert(&Feed { id: 0, url: "one".into() }));
    let first = post(1, None, "First");
    assert_ne!(Change::update(&first), Change::delete(&first));
    assert_ne!(Change::update(&first), Change::update(&Post { version: 2, ..first.clone() }));
}

// Async saves

/// The save stops at every place where it waits for the database.
#[tokio::test]
async fn a_cancelled_save_keeps_the_temporary_keys() {
    at_every_wait(async |polls| {
        let db = open_async("sqlite::memory:").await;
        let one = db.blog.add(&blog("one"));
        let first = db.post.add(&post(one.temporary_key(), None, "First"));
        let ended = cancel_after(polls, db.save_changes_async()).await;
        // The database may have kept what the save wrote, so the key is the temporary one still.
        let second = db.post.add(&post(one.temporary_key(), None, "Second"));
        let two = db.blog.add(&blog("two"));
        db.post.update(&Post { id: first.temporary_key(), ..post(two.temporary_key(), None, "Moved") });
        db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        let (blogs, posts) = saved_async(&db).await;
        assert_eq!(blogs.iter().map(|blog| (blog.id, blog.url.as_str())).collect::<Vec<_>>(), [(11, "one"), (12, "two")], "after {polls} polls");
        let posts: Vec<_> = posts.iter().map(|post| (post.id, post.blog_id, post.title.as_str())).collect();
        assert_eq!(posts, [(31, 12, "Moved"), (32, 11, "Second")], "after {polls} polls");
        assert_eq!((one.key(), first.key(), second.key()), (Some(11), Some(31), Some(32)), "after {polls} polls");
        assert!(!db.source().has_changes(), "after {polls} polls");
        ended
    })
    .await;
}

/// Changes that are queued while a save runs wait for the next one, which knows the keys of the first.
#[tokio::test]
async fn a_change_queued_while_the_save_runs_gets_the_real_key() {
    for fails in [false, true] {
        at_every_wait(async |polls| {
            let db = open_async("sqlite::memory:").await;
            let one = db.blog.add(&blog("one"));
            // Nobody has asked for the temporary key when the save begins.
            if fails {
                db.author.update(&Author { id: 9, ..author("nobody", None) });
            }
            let mut save = std::pin::pin!(db.save_changes_async());
            let ended = cancel_after(polls, save.as_mut()).await;
            let key = one.temporary_key();
            db.post.add(&post(key, None, "First"));
            db.blog.update(&Blog { id: key, url: "other".into() });
            db.profile.add(&Profile { author_id: 5, bio: "new".into() });
            if !ended {
                assert_eq!(save.await.is_err(), fails, "after {polls} polls");
            }
            if fails {
                db.author.detach(&Author { id: 9, ..author("nobody", None) });
            }
            assert_eq!(one.key().is_none(), fails, "after {polls} polls");
            db.author.add(&Author { id: 5, ..author("Ann", None) });
            db.save_changes_async().await.unwrap_or_else(|error| panic!("fails: {fails}, after {polls} polls: {error}"));
            let (blogs, posts) = saved_async(&db).await;
            assert_eq!((blogs, posts[0].blog_id), (vec![Blog { id: 11, url: "other".into() }], 11), "fails: {fails}, after {polls} polls");
            ended
        })
        .await;
    }
}

/// While a save writes a row, its entity cannot be added again: that is a second row with its key.
/// The save writes the row also when the entity is detached meanwhile.
#[tokio::test]
async fn a_row_that_a_save_writes_is_not_added_twice() {
    for is_detached in [false, true] {
        at_every_wait(async |polls| {
            let db = open_async("sqlite::memory:").await;
            let one = db.blog.add(&blog("one"));
            let mut copy = Blog { id: one.temporary_key(), url: "two".into() };
            let mut save = std::pin::pin!(db.save_changes_async());
            let ended = cancel_after(polls, save.as_mut()).await;
            if is_detached {
                db.blog.detach(&copy);
            }
            let again = db.blog.add(&copy);
            if !ended {
                save.await.unwrap();
            }
            let context = format!("detached: {is_detached}, after {polls} polls");
            assert!(violates(db.save_changes_async().await, "UNIQUE"), "{context}");
            assert!(again.assign_key(&mut copy), "{context}");
            assert_eq!((copy.id, one.key(), again.key()), (11, Some(11), None), "{context}");
            db.blog.detach(&copy);
            assert_eq!((db.save_changes_async().await.unwrap(), saved_async(&db).await.0.len()), (0, 1), "{context}");
            ended
        })
        .await;
    }
}

/// The next save puts them in its order by the real keys.
#[tokio::test]
async fn changes_queued_while_a_save_runs_are_written_in_order() {
    at_every_wait(async |polls| {
        let db = open_async("sqlite::memory:").await;
        let [one, two, three] = ["one", "two", "three"].map(|url| db.blog.add(&blog(url)).temporary_key());
        let ann = db.author.add(&author("Ann", None)).temporary_key();
        let first = db.post.add(&post(one, None, "First")).temporary_key();
        let second = db.post.add(&post(three, None, "Second")).temporary_key();
        let page = db.page.add(&Page { id: 0, blog_id: two, place: 1, author_id: None });
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        // A post goes before its blog, which would take it along, or moves to another one.
        db.blog.remove(&Blog { id: one, url: "one".into() });
        db.post.remove(&Post { id: first, ..post(one, None, "First") });
        db.blog.remove(&Blog { id: three, url: "three".into() });
        db.post.update(&Post { id: second, ..post(two, None, "Second") });
        // A page waits until the one before it has left its place, and its author goes after that.
        db.page.add(&Page { id: 0, blog_id: two, place: 1, author_id: Some(ann) });
        db.author.remove(&Author { id: ann, ..author("Ann", None) });
        if !ended {
            save.await.unwrap();
        }
        db.page.remove(&Page { id: page.key().unwrap(), blog_id: 12, place: 1, author_id: None });
        let written = db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        let second = Post { id: 32, version: 2, ..post(12, None, "Second") };
        assert_eq!((written, saved_async(&db).await), (7, (vec![Blog { id: 12, url: "two".into() }], vec![second])), "after {polls} polls");
        let page = Page { id: 2, blog_id: 12, place: 1, author_id: None };
        assert_eq!(db.page.as_no_tracking().to_list_async().await.unwrap(), [page], "after {polls} polls");
        ended
    })
    .await;
}

/// Only the changes that the save writes are out of reach.
#[tokio::test]
async fn a_row_queued_while_a_save_runs_can_be_added_again() {
    at_every_wait(async |polls| {
        let db = open_async("sqlite::memory:").await;
        db.blog.add(&blog("one"));
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        let two = db.blog.add(&blog("two"));
        let again = db.blog.add(&Blog { id: two.temporary_key(), url: "again".into() });
        db.post.add(&post(two.temporary_key(), None, "First"));
        if !ended {
            save.await.unwrap();
        }
        assert_eq!(db.save_changes_async().await.unwrap(), 2, "after {polls} polls");
        assert_eq!((two.key(), again.key(), saved_async(&db).await.1[0].blog_id), (Some(12), Some(12), 12), "after {polls} polls");
        ended
    })
    .await;
}

/// The commit that was cancelled ends, or it gives up, before the connection is used again.
#[tokio::test]
async fn a_save_cancelled_while_it_commits_keeps_the_temporary_keys() {
    for gives_up in [false, true] {
        let file = TempFile::new("temporary_keys");
        let db = open_async(&format!("{}?mode=rwc", file.url())).await;
        linqrs::query::sqlx::query("PRAGMA busy_timeout = 400").execute(&mut *db.source().lock().await.unwrap()).await.unwrap();
        linqrs::query::sqlx::query("PRAGMA journal_mode = DELETE").execute(&mut *db.source().lock().await.unwrap()).await.unwrap();
        let one = db.blog.add(&blog("one"));
        db.post.add(&post(one.temporary_key(), None, "First"));
        let reader = cancel_commit(&file, db.save_changes_async()).await;
        assert_eq!((one.key(), one.temporary_key() < 0), (None, true));
        db.post.add(&post(one.temporary_key(), None, "Second"));
        if gives_up {
            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        }
        drop(reader);
        db.save_changes_async().await.unwrap();
        let (blogs, posts) = saved_async(&db).await;
        assert_eq!(blogs, [Blog { id: 11, url: "one".into() }], "gives up: {gives_up}");
        assert_eq!(posts.iter().map(|post| (post.id, post.blog_id)).collect::<Vec<_>>(), [(31, 11), (32, 11)], "gives up: {gives_up}");
        assert_eq!((one.key(), one.temporary_key()), (Some(11), 11));
    }
}

/// The key may be asked for in another thread at the moment when a save sets it.
#[test]
fn a_temporary_key_of_another_thread_is_never_lost() {
    let db = open();
    let conn = db.source().clone();
    for round in 0..200 {
        let added = db.blog.add(&blog(&format!("{round}")));
        let key = std::thread::scope(|scope| {
            let asked = scope.spawn(|| {
                for _ in 0..round * 20 {
                    std::hint::spin_loop();
                }
                added.temporary_key()
            });
            conn.save_changes().unwrap();
            asked.join().unwrap()
        });
        db.post.add(&post(key, None, "First"));
        assert_eq!(db.save_changes().unwrap(), 1);
        assert_eq!(saved(&db).1.last().map(|post| Some(post.blog_id)), Some(added.key()));
    }
}

// Random saves

/// A xorshift generator.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % end
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> Option<T> {
        (!from.is_empty()).then(|| from[self.below(from.len())].clone())
    }

    /// Something of `from` or nothing.
    fn pick_or_none<T: Clone>(&mut self, from: &[T]) -> Option<T> {
        if self.below(3) == 0 { None } else { self.pick(from) }
    }
}

/// The table of a row and its name, by which it is known in every database: its key is another one
/// in each. A like has the names of its post and its author, a profile and an avatar the one of the
/// author.
type Name = (&'static str, String);

/// A row with the names of those that it refers to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Row {
    Blog(String),
    Author(String, Option<String>),
    Post(String, String, Option<String>),
    Like(String, String, i32),
    Profile(String, String),
    Avatar(String, String),
    Report(String, Option<(String, String)>),
}

impl Row {
    fn name(&self) -> Name {
        match self {
            Row::Blog(url) => ("blogs", url.clone()),
            Row::Author(name, _) => ("authors", name.clone()),
            Row::Post(title, ..) => ("posts", title.clone()),
            Row::Like(post, author, _) => ("likes", format!("{post} {author}")),
            Row::Profile(author, _) => ("profiles", author.clone()),
            Row::Avatar(author, _) => ("avatars", author.clone()),
            Row::Report(text, _) => ("reports", text.clone()),
        }
    }

    /// The rows that it refers to.
    fn refers_to(&self) -> Vec<Name> {
        let author = |name: &String| ("authors", name.clone());
        match self {
            Row::Blog(_) => Vec::new(),
            Row::Author(_, editor) => editor.iter().map(author).collect(),
            Row::Post(_, blog, writer) => std::iter::once(("blogs", blog.clone())).chain(writer.iter().map(author)).collect(),
            Row::Like(post, name, _) => vec![("posts", post.clone()), author(name)],
            Row::Profile(name, _) => vec![author(name)],
            Row::Avatar(name, _) => vec![("profiles", name.clone())],
            Row::Report(_, like) => like.iter().map(|(post, author)| ("likes", format!("{post} {author}"))).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Add,
    Update,
    Remove,
}

/// A database with the keys of its rows, the temporary ones of those that wait to be added, and the
/// versions of its posts.
struct Named<S: DataSource> {
    db: Db<S>,
    keys: HashMap<Name, i64>,
    versions: HashMap<String, i64>,
}

impl<S: ChangeQueue> Named<S> {
    fn new(db: Db<S>) -> Self {
        Named {
            db,
            keys: HashMap::new(),
            versions: HashMap::new(),
        }
    }

    fn author(&self, name: &str) -> i32 {
        self.keys[&("authors", name.to_owned())].try_into().unwrap()
    }

    fn post(&self, title: &str) -> i64 {
        self.keys[&("posts", title.to_owned())]
    }

    /// Queues a change of `row`.
    fn queue(&mut self, kind: Kind, row: &Row) {
        fn change<E: EntityValues>(table: &Table<E, impl ChangeQueue>, kind: Kind, entity: &E) -> Option<Added<E>> {
            match kind {
                Kind::Add => return Some(table.add(entity)),
                Kind::Update => drop(table.update(entity)),
                Kind::Remove => table.remove(entity),
            }
            None
        }

        let db = &self.db;
        let name = row.name();
        let id = if kind == Kind::Add { 0 } else { self.keys.get(&name).copied().unwrap_or_default() };
        let key = match row {
            Row::Blog(url) => change(&db.blog, kind, &Blog { id, url: url.clone() }).map(|blog| blog.temporary_key()),
            Row::Author(name, editor) => {
                let editor_id = editor.as_ref().map(|editor| self.author(editor));
                let author = Author { id: id.try_into().unwrap(), ..author(name, editor_id) };
                change(&db.author, kind, &author).map(|author| author.temporary_key().into())
            }
            Row::Post(title, blog, writer) => {
                let version = self.versions.get(title).copied().unwrap_or(1);
                let post = post(self.keys[&("blogs", blog.clone())], writer.as_ref().map(|writer| self.author(writer)), title);
                change(&db.post, kind, &Post { id, version, ..post }).map(|post| post.temporary_key())
            }
            Row::Like(post, author, stars) => {
                let like = Like { post_id: self.post(post), author_id: self.author(author), stars: *stars };
                change(&db.like, kind, &like).and(None)
            }
            Row::Profile(author, bio) => change(&db.profile, kind, &Profile { author_id: self.author(author), bio: bio.clone() }).and(None),
            Row::Avatar(author, file) => change(&db.avatar, kind, &Avatar { author_id: self.author(author), file: file.clone() }).and(None),
            Row::Report(text, like) => {
                let (post, reader) = like.as_ref().map(|(post, reader)| (self.post(post), self.author(reader))).unzip();
                change(&db.report, kind, &Report { id, text: text.clone(), post, reader }).map(|report| report.temporary_key())
            }
        };
        if let Some(key) = key {
            self.keys.insert(name, key);
        }
    }
}

impl Named<Blocking> {
    /// Reads the rows, and their real keys, which the next changes use. The context tracks the rows
    /// from now on or not.
    fn rows(&mut self, is_tracked: bool) -> Vec<Row> {
        fn all<E: EntityValues + linqrs::query::FromRow>(table: &Table<E, Blocking>, is_tracked: bool) -> Vec<E> {
            if is_tracked { table.to_list() } else { table.as_no_tracking().to_list() }.unwrap()
        }

        let db = &self.db;
        let (blogs, authors, posts) = (all(&db.blog, is_tracked), all(&db.author, is_tracked), all(&db.post, is_tracked));
        let reports = all(&db.report, is_tracked);
        let blog_url = |id: i64| blogs.iter().find(|blog| blog.id == id).unwrap().url.clone();
        let author_name = |id: i32| authors.iter().find(|author| author.id == id).unwrap().name.clone();
        let post_title = |id: i64| posts.iter().find(|post| post.id == id).unwrap().title.clone();
        let like = |report: &Report| Some((post_title(report.post?), author_name(report.reader?)));
        let mut rows: Vec<Row> = blogs.iter().map(|blog| Row::Blog(blog.url.clone())).collect();
        rows.extend(authors.iter().map(|author| Row::Author(author.name.clone(), author.editor_id.map(author_name))));
        rows.extend(posts.iter().map(|post| Row::Post(post.title.clone(), blog_url(post.blog_id), post.author_id.map(author_name))));
        rows.extend(all(&db.like, is_tracked).iter().map(|like| Row::Like(post_title(like.post_id), author_name(like.author_id), like.stars)));
        rows.extend(all(&db.profile, is_tracked).iter().map(|profile| Row::Profile(author_name(profile.author_id), profile.bio.clone())));
        rows.extend(all(&db.avatar, is_tracked).iter().map(|avatar| Row::Avatar(author_name(avatar.author_id), avatar.file.clone())));
        rows.extend(reports.iter().map(|report| Row::Report(report.text.clone(), like(report))));
        rows.sort();

        self.versions = posts.iter().map(|post| (post.title.clone(), post.version)).collect();
        self.keys = blogs.iter().map(|blog| (("blogs", blog.url.clone()), blog.id)).collect();
        self.keys.extend(authors.iter().map(|author| (("authors", author.name.clone()), author.id.into())));
        self.keys.extend(posts.iter().map(|post| (("posts", post.title.clone()), post.id)));
        self.keys.extend(reports.iter().map(|report| (("reports", report.text.clone()), report.id)));
        rows
    }
}

/// A change that the database may refuse. The name of a new row has the number `next`.
fn random_step(random: &mut Random, rows: &[Row], next: usize) -> Option<(Kind, Row)> {
    let kind = [Kind::Add, Kind::Add, Kind::Update, Kind::Update, Kind::Remove][random.below(5)];
    let table = ["blogs", "authors", "authors", "posts", "posts", "posts", "likes", "likes", "profiles", "avatars", "reports"][random.below(11)];
    let of = |table: &'static str| rows.iter().filter(move |row| row.name().0 == table);
    let names = |table| of(table).map(|row| row.name().1).collect::<Vec<_>>();
    let (blogs, authors) = (names("blogs"), names("authors"));
    let likes: Vec<_> = of("likes").filter_map(|row| if let Row::Like(post, author, _) = row { Some((post.clone(), author.clone())) } else { None }).collect();
    let text = format!("{table}{next}");
    let row = if kind == Kind::Add {
        match table {
            "blogs" => Row::Blog(text),
            "authors" => Row::Author(text, random.pick_or_none(&authors)),
            "posts" => Row::Post(text, random.pick(&blogs)?, random.pick_or_none(&authors)),
            "likes" => Row::Like(random.pick(&names("posts"))?, random.pick(&authors)?, 1),
            "profiles" => Row::Profile(random.pick(&authors)?, text),
            "avatars" => Row::Avatar(random.pick(&names("profiles"))?, text),
            _ => Row::Report(text, random.pick_or_none(&likes)),
        }
    } else {
        match random.pick(&of(table).cloned().collect::<Vec<_>>())? {
            row if kind == Kind::Remove => row,
            Row::Blog(_) => return None,
            Row::Author(name, _) => Row::Author(name, random.pick_or_none(&authors)),
            Row::Post(title, _, writer) if random.below(2) == 0 => Row::Post(title, random.pick(&blogs)?, writer),
            Row::Post(title, blog, _) => Row::Post(title, blog, random.pick_or_none(&authors)),
            Row::Like(post, author, stars) => Row::Like(post, author, stars + 1),
            Row::Profile(author, _) => Row::Profile(author, text),
            Row::Avatar(author, _) => Row::Avatar(author, text),
            Row::Report(text, _) => Row::Report(text, random.pick_or_none(&likes)),
        }
    };
    Some((kind, row))
}

/// Changes that can be saved one by one, which `single` then has. When `is_alone`, none of them
/// deletes a row to which another one refers, which would change that one too.
fn random_steps(random: &mut Random, single: &mut Named<Blocking>, next: &mut usize, is_alone: bool) -> Vec<(Kind, Row)> {
    let mut steps: Vec<(Kind, Row)> = Vec::new();
    let mut rows = single.rows(false);
    for _ in 0..40 {
        *next += 1;
        let Some((kind, row)) = random_step(random, &rows, *next) else {
            continue;
        };
        let name = row.name();
        let is_referred_to = rows.iter().any(|other| other.name() != name && other.refers_to().contains(&name));
        // A row that was deleted does not come back in the same save.
        let is_back = kind == Kind::Add && steps.iter().any(|(_, other)| other.name() == name);
        if is_back || (is_alone && kind == Kind::Remove && is_referred_to) {
            continue;
        }
        single.queue(kind, &row);
        let is_saved = single.db.source().has_changes() && single.db.save_changes().is_ok();
        single.db.source().discard_changes();
        rows = single.rows(random.below(2) == 0);
        if is_saved {
            steps.push((kind, row));
        }
    }
    steps
}

/// An order of the calls in which a row is added before others refer to it, the changes of a row
/// stay in their order, and a row refers to another one before that one is deleted.
fn shuffled(random: &mut Random, steps: &[(Kind, Row)]) -> Vec<usize> {
    let mut left: Vec<usize> = (0..steps.len()).collect();
    let mut order = Vec::new();
    while !left.is_empty() {
        let index = random.below(left.len());
        let (kind, row) = &steps[left[index]];
        let has_to_wait = left[..index].iter().map(|&earlier| &steps[earlier]).any(|(earlier_kind, earlier)| {
            let is_added = *earlier_kind == Kind::Add && row.refers_to().contains(&earlier.name());
            let is_deleted = *kind == Kind::Remove && earlier.refers_to().contains(&row.name());
            earlier.name() == row.name() || is_added || is_deleted
        });
        if !has_to_wait {
            order.push(left.remove(index));
        }
    }
    order
}

/// Whether no author of `rows` is its own editor, also over others.
fn has_first_editors(rows: &[Row]) -> bool {
    let editors: HashMap<&String, &String> = rows.iter().filter_map(|row| if let Row::Author(name, Some(editor)) = row { Some((name, editor)) } else { None }).collect();
    editors.keys().all(|name| std::iter::successors(editors.get(name), |editor| editors.get(*editor)).take(editors.len() + 1).count() <= editors.len())
}

/// Lets a save go on that adds a blog twice.
const SKIP_TWICE: &str = "CREATE TRIGGER IF NOT EXISTS skip BEFORE INSERT ON blogs WHEN new.url = 'twice' BEGIN SELECT RAISE(IGNORE); END";

/// Saves random changes one by one in a database and at once in another one, by temporary keys: in
/// the order of the first or in any other one. Returns how many there were.
fn random_save(seed: u64) -> usize {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let (mut single, mut other) = (Named::new(open()), Named::new(open()));
    let (mut next, mut written) = (0, 0);
    for round in 0..4 {
        let is_shuffled = round % 2 == 1;
        let steps = random_steps(&mut random, &mut single, &mut next, is_shuffled);
        let expected = single.rows(false);
        // Which rows a row referred to is only known of tracked ones.
        other.db.source().discard_changes();
        let mut text = format!("seed {seed}, round {round}, from {:?}", other.rows(is_shuffled || random.below(2) == 0));

        let order = if is_shuffled { shuffled(&mut random, &steps) } else { (0..steps.len()).collect() };
        let fails_at = (random.below(3) == 0).then(|| random.below(steps.len() + 1));
        for (position, index) in order.into_iter().map(Some).chain([None]).enumerate() {
            if fails_at == Some(position) {
                other.db.blog.add_range(&[blog("twice"), blog("twice")]);
            }
            if let Some(index) = index {
                let (kind, row) = &steps[index];
                other.queue(*kind, row);
                text += &format!("\n{index}: {kind:?} {row:?}");
            }
        }
        if fails_at.is_some() {
            assert!(violates(other.db.save_changes(), "UNIQUE"), "{text}");
            // Without the two, the same changes can be saved.
            other.db.source().lock().execute_batch(SKIP_TWICE).unwrap();
            // So can new rows whose last values take the place of all their changes. What a cascade
            // takes along could need the old order.
            if is_shuffled && random.below(2) == 0 && has_first_editors(&expected) {
                let is_new = |row: &&Row| steps.iter().any(|(kind, other)| *kind == Kind::Add && other.name() == row.name());
                for row in expected.iter().filter(is_new) {
                    other.queue(Kind::Update, row);
                    text += &format!("\nthen {row:?}");
                }
            }
        }
        if let Err(error) = other.db.save_changes() {
            panic!("{error}, {text}");
        }
        assert!(!other.db.source().has_changes(), "{text}");
        assert_eq!(expected, other.rows(false), "{text}");
        other.db.source().lock().execute_batch("DROP TRIGGER IF EXISTS skip").unwrap();
        written += steps.len();
    }
    written
}

/// A save by temporary keys writes what saves one by one write by the real ones.
#[test]
fn random_changes_are_saved_by_temporary_keys() {
    let written: usize = (1..=60).map(random_save).sum();
    assert!(written > 2000, "{written} changes");
}

/// Queues random changes while a save writes those before them, which is cancelled or fails now and
/// then, and saves them after it. Returns how many there were.
async fn random_save_async(seed: u64) -> usize {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let file = TempFile::new("random_keys");
    let mut single = Named::new(open());
    let mut other = Named::new(open_async(&format!("{}?mode=rwc", file.url())).await);
    let connection = other.db.source().clone();
    let run = async |sql: &'static str| linqrs::query::sqlx::query(sql).execute(&mut *connection.lock().await.unwrap()).await.unwrap();
    run("PRAGMA synchronous = OFF").await;
    // It reads what the other one has written.
    let mut reader = Named::new(Db::new(SharedConnection::new(file.open())));
    let (mut next, mut written) = (0, 0);
    for round in 0..3 {
        let steps = random_steps(&mut random, &mut single, &mut next, true);
        let expected = single.rows(false);
        connection.discard_changes();
        let mut text = format!("seed {seed}, round {round}, from {:?}", reader.rows(false));
        (other.keys, other.versions) = (reader.keys.clone(), reader.versions.clone());
        let db = &other.db;
        tokio::try_join!(db.blog.to_list_async(), db.author.to_list_async(), db.post.to_list_async(), db.page.to_list_async()).unwrap();
        tokio::try_join!(db.like.to_list_async(), db.profile.to_list_async(), db.avatar.to_list_async(), db.report.to_list_async()).unwrap();

        let (before, after) = steps.split_at(random.below(steps.len() + 1));
        let mut queue = |other: &mut Named<Async>, steps: &[(Kind, Row)]| {
            for index in shuffled(&mut random, steps) {
                let (kind, row) = &steps[index];
                other.queue(*kind, row);
                text += &format!("\n{index}: {kind:?} {row:?}");
            }
        };
        queue(&mut other, before);
        let (end, polls) = (seed as usize % 3, 1 + (seed as usize * 7 + round * 5) % (3 * before.len() + 4));
        if end == 2 {
            other.db.blog.add_range(&[blog("twice"), blog("twice")]);
        }
        let mut save = Box::pin(connection.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        // The next change of a row that a save failed to add takes the place of all its changes. A
        // change of another row may need one of those, and new authors that are the editors of each
        // other need them all.
        let needs_all = |(kind, row): &(Kind, Row)| *kind == Kind::Remove || matches!((kind, row), (Kind::Update, Row::Author(_, Some(_))));
        if ended && end == 2 && after.iter().any(needs_all) {
            run(SKIP_TWICE).await;
            connection.save_changes_async().await.unwrap();
        }
        queue(&mut other, after);
        text += &format!("\nthe last {} after {polls} polls of the save, end {end}", after.len());
        if !ended && end != 1 {
            assert_eq!(save.as_mut().await.is_err(), end == 2, "{text}");
        }
        drop(save);
        if end == 2 {
            run(SKIP_TWICE).await;
        }
        if let Err(error) = connection.save_changes_async().await {
            panic!("{error}, {text}");
        }
        assert!(!connection.has_changes(), "{text}");
        assert_eq!(expected, reader.rows(false), "{text}");
        run("DROP TRIGGER IF EXISTS skip").await;
        written += steps.len();
    }
    written
}

/// The next save knows the keys of the one before it.
#[tokio::test]
async fn random_changes_queued_while_a_save_runs_are_saved() {
    let mut written = 0;
    for seed in 1..=30 {
        written += random_save_async(seed).await;
    }
    assert!(written > 1000, "{written} changes");
}
