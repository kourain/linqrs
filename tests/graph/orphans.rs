//! Entities that the program takes out of a navigation. `update` deletes them, or unlinks those that can be
//! without their holder, as `SaveChanges` of Entity Framework does. What the tests expect is what Entity
//! Framework Core 10 does, unless they say otherwise.

use super::changes::{comment, load, loaded, open_with, stored, update_and_save};
use super::*;

const POST: &str = r#"DELETE FROM "posts" WHERE "id" = ? AND "version" = ?"#;
const COMMENT: &str = r#"DELETE FROM "comments" WHERE "id" = ?"#;
const TAG: &str = r#"DELETE FROM "post_tags" WHERE "post_id" = ? AND "tag_name" = ?"#;
const NO_AUTHOR: &str = r#"UPDATE "posts" SET "author_id" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#;

fn queued(db: &Db<Blocking>) -> Vec<String> {
    db.source().pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect()
}

/// The author with this name and the posts that they have written.
fn writer(db: &Db<Blocking>, name: &str) -> Author {
    query!(db.author.include(|a| a.written).where_(|a| a.name == name)).single().execute().unwrap()
}

/// `First` of `Rust` is by Ann, and `Second` of it by Bob.
fn open_with_writers() -> Db<Blocking> {
    let db = open();
    db.author.add_range(&["Ann", "Bob"].map(author));
    let first = Post { author_id: Some(21), comments: vec![comment("On the first")], ..post("First") };
    db.blog.add_range(&[blog("Rust", vec![first, Post { author_id: Some(22), ..post("Second") }]), blog("Zig", Vec::new())]);
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

// What is deleted

#[test]
fn what_is_taken_out_of_a_list_is_deleted() {
    type Change = fn(&mut Blog);
    let cases: [(&str, Change, &[&str]); 12] = [
        ("remove", |blog| drop(blog.posts.remove(0)), &[POST]),
        ("pop", |blog| drop(blog.posts.pop()), &[POST]),
        ("retain", |blog| blog.posts.retain(|post| post.title == "Second"), &[POST]),
        ("truncate", |blog| blog.posts.truncate(1), &[POST]),
        ("clear", |blog| blog.posts.clear(), &[POST, POST]),
        ("drain", |blog| drop(blog.posts.drain(..)), &[POST, POST]),
        ("another list", |blog| blog.posts = vec![blog.posts[1].clone()], &[POST]),
        ("a list in another order", |blog| (blog.posts[0].comments.reverse(), drop(blog.posts[0].comments.remove(0))).1, &[COMMENT]),
        ("comments", |blog| blog.posts[0].comments.clear(), &[COMMENT, COMMENT]),
        ("a tag", |blog| drop(blog.posts[0].tags.remove(0)), &[TAG]),
        ("the name of a tag", |blog| blog.posts[0].tags[0].tag.as_mut().unwrap().names.clear(), &[r#"DELETE FROM "tag_names" WHERE "id" = ?"#]),
        ("on two levels", |blog| (blog.posts[0].comments.pop(), blog.posts.pop(), blog.posts[0].tags.pop()).2.map(drop).unwrap(), &[COMMENT, TAG, POST]),
    ];
    for (name, change, expected) in cases {
        let db = open_with(&[whole_blog()]);
        let mut blog = load(&db, "Rust");
        change(&mut blog);
        db.blog.update(&blog);
        assert_eq!(queued(&db), expected, "{name}");
        assert_eq!(db.save_changes().unwrap(), expected.len(), "{name}");
        assert_eq!(stored(&db, "Rust"), blog, "{name}");
        db.blog.update(&blog);
        assert!(!db.source().has_changes(), "{name}");
    }
}

/// The database deletes the comments and tags of a post with it, as `ON DELETE CASCADE` says. Those that have
/// moved to another post before stay.
#[test]
fn what_an_entity_holds_goes_with_it() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let mut first = blog.posts.remove(0);
    blog.posts[0].comments.push(first.comments.remove(0));
    db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), 2);
    let comments = query!(db.comment.select(|c| (c.text, c.post_id))).to_list().unwrap();
    assert_eq!(comments, [("Good".to_owned(), 32)]);
    assert_eq!((db.post_tag.count().execute().unwrap(), db.tag.count().execute().unwrap(), db.author.count().execute().unwrap()), (0, 2, 4));
}

/// The new list has none of the old entities, as when a request says which tags a post has from now on.
#[test]
fn a_list_is_replaced() {
    let names = |db: &Db<Blocking>| query!(db.post_tag.order_by(|t| t.tag_name).select(|t| t.tag_name)).to_list().unwrap();
    for tags in [&["a", "b"][..], &["rust", "a"], &["rust", "sql"], &[]] {
        let db = open_with(&[whole_blog()]);
        db.tag.add_range(&["a", "b"].map(tag));
        db.save_changes().unwrap();
        let mut post = load(&db, "Rust").posts.remove(0);
        post.tags.clear();
        post.tags.extend(tags.iter().map(|name| PostTag { tag_name: name.to_string(), rank: 1, ..PostTag::default() }));
        db.post.update(&post);
        db.save_changes().unwrap();
        let mut expected = tags.to_vec();
        expected.sort_unstable();
        assert_eq!(names(&db), expected);
    }
}

/// A blog has one header. Without the old one, there is place for the new one. A `None` may only not have been
/// loaded, so that it deletes nothing, unlike in Entity Framework.
#[test]
fn an_entity_in_the_place_of_another_one_replaces_it() {
    let db = open_with(&[whole_blog(), Blog { header: Some(Header { text: "Of Zig".into(), ..Header::default() }), ..blog("Zig", Vec::new()) }]);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    rust.header = Some(Header { text: "New".into(), ..Header::default() });
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(stored(&db, "Rust"), rust);
    // The one of the other blog comes here.
    rust.header = zig.header.take();
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!((update_and_save(&db, &mut zig), update_and_save(&db, &mut rust)), (0, 0));
    assert_eq!(query!(db.header.select(|h| (h.text, h.blog_id))).to_list().unwrap(), [("Of Zig".to_owned(), 11)]);
    rust.header = None;
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!(db.header.count().execute().unwrap(), 1);
}

#[tokio::test]
async fn what_is_taken_out_is_deleted_or_unlinked_async() {
    let db = open_async().await;
    db.blog.add(&whole_blog());
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    let mut blog = whole!(&db, "Rust").single_async().await.unwrap();
    blog.posts.remove(1);
    blog.posts[0].comments.remove(0);
    let mut finn = query!(db.author.include(|a| a.written).where_(|a| a.name == "Finn")).single_async().await.unwrap();
    finn.written.clear();
    db.blog.update(&blog);
    db.author.update(&finn);
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    (blog.posts[0].author, blog.posts[0].author_id, blog.posts[0].version) = (None, None, 2);
    assert_eq!(whole!(&db, "Rust").as_no_tracking().single_async().await.unwrap(), blog);
}

/// The query loaded some of the posts, so that only these can be missing.
#[test]
fn a_filtered_list_loses_what_it_had() {
    let db = open_with(&[blog("Rust", ["One", "Two", "Three", "Four"].map(post).to_vec())]);
    let load = || query!(db.blog.include(|b| b.posts.where_(|p| p.title == "Two" || p.title == "Four"))).single().execute().unwrap();
    let mut rust = load();
    rust.posts.retain(|post| post.title != "Two");
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["One in Rust by -", "Three in Rust by -", "Four in Rust by -"]);
    let mut rust = load();
    rust.posts = vec![post("Five")];
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(saved(&db).1, ["One in Rust by -", "Three in Rust by -", "Five in Rust by -"]);
}

// What is unlinked

/// The post stays without its author, and a node without its parent. What the program has of them still
/// refers to these, so that they are linked again when it gives them to the context.
#[test]
fn what_can_be_without_its_holder_is_unlinked() {
    let db = open_with_writers();
    let mut ann = writer(&db, "Ann");
    let first = ann.written.remove(0);
    db.author.update(&ann);
    assert_eq!(queued(&db), [NO_AUTHOR]);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["First in Rust by -", "Second in Rust by Bob"]);
    assert_eq!((db.comment.count().execute().unwrap(), update_and_save(&db, &mut load(&db, "Rust"))), (1, 0));
    db.post.update(&first);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1[0], "First in Rust by Ann");

    let node = |name: &str, children: Vec<Node>| Node { name: name.into(), children, ..Node::default() };
    db.node.add(&node("a", vec![node("b", vec![node("c", Vec::new())]), node("d", Vec::new())]));
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut a = query!(db.node.include(|n| n.children).then_include(|n| n.children).where_(|n| n.name == "a")).single().execute().unwrap();
    a.children.remove(0);
    db.node.update(&a);
    assert_eq!(queued(&db), [r#"UPDATE "nodes" SET "parent_id" = ? WHERE "id" = ?"#]);
    db.save_changes().unwrap();
    let nodes = query!(db.node.order_by(|n| n.id).select(|n| (n.name, n.parent_id))).to_list().unwrap();
    assert_eq!(nodes, [("a", None), ("b", None), ("c", Some(2)), ("d", Some(1))].map(|(name, parent)| (name.to_owned(), parent)));
}

macro_rules! items {
    ($($name:ident, $table:literal, $behavior:ident, $key:ty;)+) => {
        $(
            #[derive(Entity, Debug, Clone, PartialEq, Default)]
            #[entity(table = $table)]
            struct $name {
                id: i64,
                #[entity(foreign_key = Shelf, on_delete = $behavior)]
                shelf_id: $key,
            }
        )+
    };
}

items! {
    Cascading, "cascading", Cascade, Option<i64>;
    Nulled, "nulled", SetNull, Option<i64>;
    Restricted, "restricted", Restrict, Option<i64>;
    Kept, "kept", Restrict, i64;
    Left, "left_alone", NoAction, i64;
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "shelves")]
struct Shelf {
    id: i64,
    cascading: Vec<Cascading>,
    nulled: Vec<Nulled>,
    restricted: Vec<Restricted>,
    kept: Vec<Kept>,
    left: Vec<Left>,
}

#[derive(DbContext)]
struct Shelves<S: DataSource> {
    shelf: Table<Shelf, S>,
    cascading: Table<Cascading, S>,
    nulled: Table<Nulled, S>,
    restricted: Table<Restricted, S>,
    kept: Table<Kept, S>,
    left: Table<Left, S>,
}

fn open_shelves() -> (Shelves<Blocking>, Shelf) {
    let db = Shelves::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    let shelf = Shelf {
        cascading: vec![Cascading::default()],
        nulled: vec![Nulled::default()],
        restricted: vec![Restricted::default()],
        kept: vec![Kept::default(), Kept::default()],
        left: vec![Left::default()],
        ..Shelf::default()
    };
    db.shelf.add_range(&[shelf, Shelf::default()]);
    db.save_changes().unwrap();
    db.source().discard_changes();
    let include = query!(db.shelf.include(|s| s.cascading).include(|s| s.nulled).include(|s| s.restricted).include(|s| s.kept).include(|s| s.left));
    let shelf = query!(include.where_(|s| s.id == 1)).single().execute().unwrap();
    (db, shelf)
}

/// `on_delete` says what happens when the holder is deleted, not when the program takes an entity out of it.
#[test]
fn an_optional_foreign_key_becomes_null_whatever_on_delete_says() {
    let (db, mut shelf) = open_shelves();
    shelf.cascading.clear();
    shelf.nulled.clear();
    shelf.restricted.clear();
    db.shelf.update(&shelf);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(db.cascading.to_list().unwrap(), [Cascading { id: 1, shelf_id: None }]);
    assert_eq!(db.nulled.to_list().unwrap(), [Nulled { id: 1, shelf_id: None }]);
    assert_eq!(db.restricted.to_list().unwrap(), [Restricted { id: 1, shelf_id: None }]);
}

/// Without a shelf it cannot be, and with `Restrict` or `NoAction` nothing deletes it. The save fails until the
/// program says what becomes of it.
#[test]
fn one_that_nothing_deletes_needs_a_holder() {
    let (db, mut shelf) = open_shelves();
    shelf.left.clear();
    db.shelf.update(&shelf);
    query!(db.shelf.entry(&mut shelf).collection(|s| s.left.where_(|l| l.id > 0))).load().unwrap();
    assert!(shelf.left.is_empty(), "a load does not bring it back");
    let error = db.save_changes().unwrap_err();
    assert!(matches!(error, QueryError::Severed { table: "left_alone", principal: "shelves" }));
    assert!(error.to_string().starts_with("an entity of `left_alone` was taken out of its entity of `shelves`"), "{error}");
    db.source().discard_changes();

    type Repair = fn(&Shelves<Blocking>, &mut Shelf, Kept);
    let repairs: [(&str, Repair, &[i64]); 5] = [
        ("it comes back", |db, shelf, kept| (shelf.kept.push(kept), drop(db.shelf.update(shelf))).1, &[1, 1]),
        ("it goes to another shelf", |db, _, kept| drop(db.shelf.update(&Shelf { id: 2, kept: vec![kept], ..Shelf::default() })), &[2, 1]),
        ("its foreign key changes", |db, _, kept| drop(db.kept.update(&Kept { shelf_id: 2, ..kept })), &[2, 1]),
        ("it is removed", |db, _, kept| db.kept.remove(&kept), &[1]),
        ("the context forgets it", |db, _, kept| db.kept.detach(&kept), &[1, 1]),
    ];
    for (name, repair, expected) in repairs {
        let (db, mut shelf) = open_shelves();
        let kept = shelf.kept.remove(0);
        for _ in 0..2 {
            db.shelf.update(&shelf);
            assert!(matches!(db.save_changes(), Err(QueryError::Severed { table: "kept", .. })), "{name}");
        }
        repair(&db, &mut shelf, kept);
        db.save_changes().unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(query!(db.kept.order_by(|k| k.id).select(|k| k.shelf_id)).to_list().unwrap(), expected, "{name}");
    }
}

// What stays

/// Both blogs are given to the context, in any order. The post is updated once, and keeps its comments.
#[test]
fn one_that_moves_is_not_deleted() {
    type Calls = fn(&Db<Blocking>, &Blog, &Blog);
    let orders: [(&str, Calls); 4] = [
        ("from, to", |db, rust, zig| drop((db.blog.update(rust), db.blog.update(zig)))),
        ("to, from", |db, rust, zig| drop((db.blog.update(zig), db.blog.update(rust)))),
        ("both at once", |db, rust, zig| drop(db.blog.update_range([rust, zig]))),
        ("both at once, the other way around", |db, rust, zig| drop(db.blog.update_range([zig, rust]))),
    ];
    for (name, update) in orders {
        let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
        let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
        zig.posts.push(rust.posts.remove(0));
        for expected in [1, 0] {
            update(&db, &rust, &zig);
            assert_eq!(db.save_changes().unwrap(), expected, "{name}");
        }
        assert_eq!(saved(&db).1, ["First in Zig by Finn", "Second in Rust by -", "Third in Zig by -"], "{name}");
        assert_eq!((db.comment.count().execute().unwrap(), db.post_tag.count().execute().unwrap()), (2, 2), "{name}");
    }
}

/// It has another holder by its foreign key, or by the list of another entity.
#[test]
fn one_with_another_foreign_key_is_not_deleted() {
    type Move = fn(&Db<Blocking>, Post);
    let moves: [(&str, Move, &str); 6] = [
        ("its foreign key", |db, first| drop(db.post.update(&Post { blog_id: 12, ..first })), "First in Zig by Ann"),
        ("its blog", |db, first| drop(db.post.update(&Post { blog: Some(Box::new(db.blog.find(12).execute().unwrap().unwrap())), ..first })), "First in Zig by Ann"),
        ("a new blog", |db, first| drop(db.blog.add(&blog("Go", vec![first]))), "First in Go by Ann"),
        ("its foreign key in another graph", |db, _| {
            let mut ann = writer(db, "Ann");
            ann.written[0].blog_id = 12;
            db.author.update(&ann);
        }, "First in Zig by Ann"),
        ("its blog in another graph", |db, _| {
            let mut ann = writer(db, "Ann");
            ann.written[0].blog = Some(Box::new(db.blog.find(12).execute().unwrap().unwrap()));
            db.author.update(&ann);
        }, "First in Zig by Ann"),
        ("a new blog in another graph", |db, _| {
            let mut ann = writer(db, "Ann");
            ann.written[0].blog = Some(Box::new(blog("Go", Vec::new())));
            db.author.update(&ann);
        }, "First in Go by Ann"),
    ];
    for (name, moves, expected) in moves {
        for is_first in [false, true] {
            let db = open_with_writers();
            let mut rust = load(&db, "Rust");
            let first = rust.posts.remove(0);
            if is_first {
                moves(&db, first);
                db.blog.update(&rust);
            } else {
                db.blog.update(&rust);
                moves(&db, first);
            }
            db.save_changes().unwrap_or_else(|error| panic!("{name}, {is_first}: {error}"));
            assert_eq!(saved(&db).1, [expected, "Second in Rust by Bob"], "{name}, {is_first}");
            assert_eq!(db.comment.count().execute().unwrap(), 1, "{name}, {is_first}");
        }
    }
}

/// The post goes from one author to the other with one update, whichever is given to the context first.
#[test]
fn one_that_moves_is_not_unlinked() {
    for is_first in [false, true] {
        let db = open_with_writers();
        let (mut ann, mut bob) = (writer(&db, "Ann"), writer(&db, "Bob"));
        bob.written.push(ann.written.remove(0));
        if is_first { db.author.update_range([&bob, &ann]) } else { db.author.update_range([&ann, &bob]) };
        assert_eq!(db.save_changes().unwrap(), 1);
        assert_eq!(saved(&db).1, ["First in Rust by Bob", "Second in Rust by Bob"]);
    }
}

/// The program changes its mind before the save. What it added below the post in between is not lost.
#[test]
fn one_that_comes_back_stays() {
    type Return = fn(&Db<Blocking>, &mut Blog, Post);
    let returns: [(&str, Return); 3] = [
        ("into its list", |db, rust, first| (rust.posts.push(first), drop(db.blog.update(rust))).1),
        ("on its own", |db, _, first| drop(db.post.update(&first))),
        ("reloaded", |db, _, mut first| (db.post.reload(&mut first).unwrap(), drop(db.post.update(&first))).1),
    ];
    for (name, returns) in returns {
        let db = open_with_writers();
        let mut rust = load(&db, "Rust");
        rust.posts[0].comments.push(comment("New"));
        db.blog.update(&rust);
        let first = rust.posts.remove(0);
        db.blog.update(&rust);
        assert_eq!(queued(&db), [POST], "{name}");
        returns(&db, &mut rust, first);
        // It was not in this list since the last call either.
        db.blog.update(&rust);
        assert_eq!(db.save_changes().unwrap(), 2, "{name}");
        assert_eq!(saved(&db).1, ["First in Rust by Ann", "Second in Rust by Bob"], "{name}");
        assert_eq!(db.comment.count().execute().unwrap(), 2, "{name}");
    }
}

/// The post is in no other list, or was removed as well: there is one delete.
#[test]
fn one_that_is_taken_out_twice_is_deleted_once() {
    type Change = fn(&Db<Blocking>, &mut Blog, &mut Author);
    let cases: [(&str, Change); 5] = [
        ("removed after", |db, rust, _| {
            let first = rust.posts.remove(0);
            db.blog.update(rust);
            db.post.remove(&first);
        }),
        ("removed before", |db, rust, _| {
            db.post.remove(&rust.posts.remove(0));
            db.blog.update(rust);
        }),
        ("out of both lists", |db, rust, ann| {
            drop((rust.posts.remove(0), ann.written.remove(0)));
            db.blog.update(rust);
            db.author.update(ann);
        }),
        ("out of one graph", |db, rust, _| {
            db.source().lock().execute_batch("UPDATE blogs SET owner_id = 21 WHERE id = 11").unwrap();
            db.source().discard_changes();
            *rust = query!(db.blog.include(|b| b.posts).include(|b| b.owner).then_include(|a| a.written).where_(|b| b.id == 11)).single().execute().unwrap();
            rust.posts.retain(|post| post.title == "Second");
            rust.owner.as_mut().unwrap().written.clear();
            db.blog.update(rust);
        }),
        ("given twice", |db, rust, _| {
            rust.posts.remove(0);
            db.blog.update(rust);
            db.blog.update(rust);
        }),
    ];
    for (name, change) in cases {
        let db = open_with_writers();
        let (mut rust, mut ann) = (load(&db, "Rust"), writer(&db, "Ann"));
        change(&db, &mut rust, &mut ann);
        assert_eq!(queued(&db), [POST], "{name}");
        db.save_changes().unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(saved(&db).1, ["Second in Rust by Bob"], "{name}");
        // It is still in the list of its author, where it stays deleted.
        db.author.update(&writer(&db, "Ann"));
        assert_eq!(update_and_save(&db, &mut rust), 0, "{name}");
    }
}

/// A new comment on a post that is taken out could not be saved without it.
#[test]
fn a_new_entity_goes_with_the_one_that_holds_it() {
    let db = open_with_writers();
    let (mut rust, mut ann) = (load(&db, "Rust"), writer(&db, "Ann"));
    rust.posts[0].comments.push(comment("New"));
    rust.posts[0].title = "Changed".into();
    db.blog.update(&rust);
    rust.posts.remove(0);
    assert_eq!(update_and_save(&db, &mut rust), 2, "the update and the delete of the post");
    assert_eq!((db.comment.count().execute().unwrap(), saved(&db).1), (0, texts(&["Second in Rust by Bob"])));

    // One without its author keeps what is new in it.
    let db = open_with_writers();
    ann.written[0].comments.push(comment("New"));
    db.author.update(&writer(&db, "Ann"));
    let mut known = writer(&db, "Ann");
    known.written[0].comments.push(comment("New"));
    db.author.update(&known);
    known.written.clear();
    db.author.update(&known);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!((db.comment.count().execute().unwrap(), saved(&db).1[0].as_str()), (2, "First in Rust by -"));
}

// Lists of which nobody knows that they had all

/// Nothing tells whether these blogs lack a post on purpose, unlike in Entity Framework, where a post belongs
/// to the one blog that the context has.
#[test]
fn a_list_that_was_not_loaded_loses_nothing() {
    type Change = fn(&Db<Blocking>) -> Blog;
    let plain = |posts: Vec<Post>| Blog { id: 11, ..blog("Rust", posts) };
    let first = || Post { id: 31, blog_id: 11, author_id: Some(21), ..post("First") };
    let _ = (plain, first);
    let cases: [(&str, Change); 7] = [
        ("an empty list that is not the loaded one", |db| Blog { posts: Vec::new(), ..load(db, "Rust") }),
        ("the list is taken", |db| {
            let mut rust = load(db, "Rust");
            assert_eq!(std::mem::take(&mut rust.posts).len(), 2);
            rust
        }),
        ("the blog was loaded without its posts", |db| {
            let mut rust = db.blog.find(11).execute().unwrap().unwrap();
            rust.posts.push(db.post.find(31).execute().unwrap().unwrap());
            db.blog.update(&rust);
            rust.posts.clear();
            rust
        }),
        ("a blog from elsewhere", |db| {
            let first = db.post.find(31).execute().unwrap().unwrap();
            let mut rust = Blog { id: 11, ..blog("Rust", vec![first]) };
            db.blog.update(&rust);
            rust.posts.clear();
            rust
        }),
        ("a query that does not track", |db| {
            let mut rust = stored(db, "Rust");
            rust.posts.remove(0);
            rust
        }),
        ("the context starts anew", |db| {
            let mut rust = load(db, "Rust");
            db.source().discard_changes();
            rust.posts.remove(0);
            rust
        }),
        ("taken for a while, with an update in between", |db| {
            let mut rust = load(db, "Rust");
            let mut posts = std::mem::take(&mut rust.posts);
            db.blog.update(&rust);
            posts.remove(0);
            Blog { posts, ..rust }
        }),
    ];
    for (name, change) in cases {
        let db = open_with_writers();
        let rust = change(&db);
        for _ in 0..2 {
            db.blog.update(&rust);
            assert!(!queued(&db).iter().any(|sql| sql.starts_with("DELETE")), "{name}: {:?}", queued(&db));
            db.save_changes().unwrap();
        }
        assert_eq!(saved(&db).1, ["First in Rust by Ann", "Second in Rust by Bob"], "{name}");
    }
}

/// Pages of posts go into a blog whose own ones were never loaded, or into one that was. The first list is
/// never all there is. The second one was, so that another page replaces it.
#[test]
fn a_page_of_posts_replaces_only_a_loaded_list() {
    for is_loaded in [false, true] {
        for assigns in [false, true] {
            let db = open_with(&[blog("Rust", vec![post("Old")])]);
            let mut rust = if is_loaded { load(&db, "Rust") } else { db.blog.find(11).execute().unwrap().unwrap() };
            for page in [["A", "B"], ["C", "D"]] {
                rust.posts = page.into_iter().map(post).collect();
                let updated = db.blog.update(&rust);
                db.save_changes().unwrap();
                if assigns {
                    updated.assign_key(&mut rust);
                }
            }
            let expected: &[&str] = match (is_loaded, assigns) {
                (false, _) => &["Old", "A", "B", "C", "D"],
                (true, true) => &["C", "D"],
                // The program never had the first page with its keys.
                (true, false) => &["A", "B", "C", "D"],
            };
            assert_eq!(query!(db.post.order_by(|p| p.id).select(|p| p.title)).to_list().unwrap(), expected, "{is_loaded}, {assigns}");
        }
    }

    // There were no posts when a query loaded the list, and the last one did not load it.
    let db = open_with(&[blog("Rust", Vec::new())]);
    let (loaded, mut rust) = (load(&db, "Rust"), find(&db));
    for page in ["A", "B"] {
        rust.posts = vec![post(page)];
        assert_eq!(update_and_save(&db, &mut rust), 1);
    }
    rust.posts.clear();
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!((loaded.posts.len(), db.post.count().execute().unwrap()), (0, 2));
}

/// A blog from the body of a request is taken for the loaded one, so that the posts that it lacks are deleted.
/// Without any it says nothing about them, and nobody knows then whether the loaded one still has its own.
#[test]
fn a_blog_from_elsewhere_is_taken_for_the_loaded_one() {
    for is_empty_first in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
        let rust = load(&db, "Rust");
        let body = |posts: &[Post]| Blog { posts: posts.to_vec(), ..Blog { id: 11, ..blog("Rust", Vec::new()) } };
        if is_empty_first {
            assert_eq!(update_and_save(&db, &mut body(&[])), 0);
        }
        for expected in [usize::from(!is_empty_first), 0] {
            assert_eq!(update_and_save(&db, &mut body(&rust.posts[1..])), expected);
        }
    }

    // One without a list came first, so that the others only add.
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let loaded = load(&db, "Rust");
    for posts in [Vec::new(), vec![post("Second")], vec![post("Third")]] {
        let count = posts.len();
        assert_eq!(update_and_save(&db, &mut Blog { id: 11, ..blog("Rust", posts) }), count);
    }
    assert_eq!((loaded.posts.len(), db.post.count().execute().unwrap()), (1, 3));
}

// Lists of new entities

/// The context has added the blog, so that nothing else can be in its lists. The program has to have the keys.
#[test]
fn what_is_taken_out_of_an_added_entity_is_deleted() {
    for is_empty in [false, true] {
        let db = open();
        let posts = || vec![Post { comments: vec![comment("On one"), comment("On one, too")], ..post("One") }, post("Two"), post("Three")];
        let mut rust = blog("Rust", if is_empty { Vec::new() } else { posts() });
        let added = db.blog.add(&rust);
        db.save_changes().unwrap();
        added.assign_key(&mut rust);
        if is_empty {
            rust.posts = posts();
            update_and_save(&db, &mut rust);
        }
        drop((rust.posts.remove(1), rust.posts[0].comments.remove(0)));
        assert_eq!(update_and_save(&db, &mut rust), 2, "{is_empty}");
        assert_eq!(saved(&db).1, ["One in Rust by -", "Three in Rust by -"]);
        rust.posts = vec![post("Four")];
        assert_eq!(update_and_save(&db, &mut rust), 3, "{is_empty}");
        assert_eq!(saved(&db).1, ["Four in Rust by -"]);
        rust.posts.clear();
        assert_eq!(update_and_save(&db, &mut rust), 1, "{is_empty}");
    }
}

/// The posts of the blog were loaded, though there were none.
#[test]
fn a_loaded_list_can_be_empty_at_first() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    let mut rust = load(&db, "Rust");
    rust.name = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    rust.posts.extend([post("One"), post("Two")]);
    assert_eq!(update_and_save(&db, &mut rust), 2);
    rust.posts.remove(0);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["Two in Changed by -"]);
}

/// One of the posts lacks its key, so that nobody knows which ones are there. Once it has the key, the one that
/// was taken out is deleted.
#[test]
fn nothing_is_deleted_beside_an_entity_without_its_key() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(post("Third"));
    let updated = db.blog.update(&rust);
    db.save_changes().unwrap();
    rust.posts.remove(0);
    for _ in 0..2 {
        db.blog.update(&rust);
        assert!(!db.source().has_changes());
        assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "posts" })));
    }
    assert!(updated.assign_key(&mut rust));
    db.blog.update(&rust);
    assert_eq!(queued(&db), [POST]);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["Second in Rust by -", "Third in Rust by -"]);
}

// Saves and transactions

/// The rollback puts the post back, which the next update deletes again. The same for an author.
#[test]
fn a_rolled_back_delete_is_written_again() {
    let db = open_with_writers();
    let (mut rust, mut bob) = (load(&db, "Rust"), writer(&db, "Bob"));
    rust.posts.remove(0);
    bob.written.clear();
    for is_kept in [false, false, true] {
        let transaction = db.begin_transaction().unwrap();
        db.blog.update(&rust);
        db.author.update(&bob);
        assert_eq!(db.save_changes().unwrap(), 2);
        assert_eq!(saved(&db).1, ["Second in Rust by -"]);
        if is_kept {
            transaction.commit().unwrap();
        } else {
            transaction.rollback().unwrap();
            assert_eq!(saved(&db).1, ["First in Rust by Ann", "Second in Rust by Bob"]);
        }
    }
    db.blog.update(&rust);
    db.author.update(&bob);
    assert!(!db.source().has_changes());

    // The program takes it back after the rollback.
    let db = open_with_writers();
    let mut rust = load(&db, "Rust");
    let first = rust.posts.remove(0);
    let transaction = db.begin_transaction().unwrap();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    transaction.rollback().unwrap();
    db.blog.update(&rust);
    db.post.update(&first);
    db.blog.update(&rust);
    assert!(!db.source().has_changes(), "{:?}", queued(&db));
}

/// The delete waits for a save that succeeds.
#[test]
fn a_failed_save_keeps_a_delete() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")]), blog("Zig", vec![post("Taken")])]);
    let mut rust = load(&db, "Rust");
    let first = rust.posts.remove(0);
    rust.posts[0].title = "Taken".into();
    db.blog.update(&rust);
    assert!(violates(db.save_changes(), "UNIQUE"));
    rust.posts[0].title = "Changed".into();
    db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).1, ["Changed in Rust by -", "Taken in Zig by -"]);

    // Another program has changed the post, so that the delete fails until the context lets the post go.
    let mut zig = load(&db, "Zig");
    db.source().lock().execute_batch("UPDATE posts SET version = 5 WHERE title = 'Taken'").unwrap();
    let mut taken = zig.posts.remove(0);
    db.blog.update(&zig);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    assert!(db.post.reload(&mut taken).unwrap());
    assert_eq!(db.save_changes().unwrap(), 0);
    db.post.remove(&taken);
    assert_eq!((db.save_changes().unwrap(), first.id), (1, 31));
}

/// The title of the post that goes is free for another one, and so is the place of the header.
#[test]
fn a_unique_value_is_free_after_the_delete() {
    let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    rust.posts.remove(0);
    rust.posts[0].title = "First".into();
    zig.posts.push(post("Second"));
    db.blog.update_range([&zig, &rust]);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Third in Zig by -", "Second in Zig by -"]);
}

/// A save is running while the program takes a post out, or puts one back that the save deletes.
#[tokio::test]
async fn a_list_changes_while_a_save_writes_it() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First"), post("Second"), post("Third")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        let first = rust.posts.remove(0);
        db.blog.update(&rust);
        let mut save = Box::pin(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        if !ended {
            rust.posts.remove(0);
            db.blog.update(&rust);
            save.await.unwrap();
            assert_eq!(db.save_changes_async().await.unwrap(), 1, "after {polls} polls");
            assert_eq!(whole!(&db, "Rust").as_no_tracking().single_async().await.unwrap(), rust, "after {polls} polls");
            // The save has deleted it, so that it does not come back without `add`.
            rust.posts.push(first);
            db.blog.update(&rust);
            assert!(matches!(db.save_changes_async().await, Err(QueryError::RowNotFound { .. })), "after {polls} polls");
        }
        ended
    })
    .await;
}

/// The save was cancelled, and the post is put back. When the database had deleted it by then, the next save
/// says so.
#[tokio::test]
async fn a_cancelled_save_can_be_taken_back() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First"), post("Second")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        let first = rust.posts.remove(0);
        db.blog.update(&rust);
        let ended = cancel_after(polls, db.save_changes_async()).await;
        if !ended {
            let has_committed = db.post.count_async().await.unwrap() == 1;
            rust.posts.insert(0, first);
            db.blog.update(&rust);
            assert_eq!(matches!(db.save_changes_async().await, Err(QueryError::RowNotFound { .. })), has_committed, "after {polls} polls");
            assert_eq!(db.post.count_async().await.unwrap(), if has_committed { 1 } else { 2 }, "after {polls} polls");
        }
        ended
    })
    .await;
}

/// The program takes a tag from a post and gives it back later. The key is the same, and the row is new. It is
/// not when the list still has what the program deleted.
#[test]
fn an_entity_with_the_key_of_a_deleted_one_is_new() {
    let ranks = |db: &Db<Blocking>| query!(db.post_tag.order_by(|t| t.tag_name).select(|t| (t.tag_name, t.rank))).to_list().unwrap();
    let sql = || ("sql".to_owned(), 1);
    for saves in [false, true] {
        for removes in [false, true] {
            let context = format!("{saves}, {removes}");
            let db = open_with(&[whole_blog()]);
            let mut rust = load(&db, "Rust");
            let old = rust.posts[0].tags.remove(0);
            if removes {
                db.post_tag.remove(&old);
            }
            db.blog.update(&rust);
            if saves {
                assert_eq!(db.save_changes().unwrap(), 1, "{context}");
                assert_eq!(ranks(&db), [sql()], "{context}");
            }
            rust.posts[0].tags.push(PostTag { rank: 5, tag: old.tag.clone(), ..PostTag::default() });
            update_and_save(&db, &mut rust);
            assert_eq!(ranks(&db), [("rust".to_owned(), 5), sql()], "{context}");
            assert_eq!(update_and_save(&db, &mut rust), 0, "{context}");

            let last = rust.posts[0].tags.pop().unwrap();
            db.post_tag.remove(&last);
            rust.posts[0].tags.push(last);
            for _ in 0..3 {
                update_and_save(&db, &mut rust);
                assert_eq!(ranks(&db), [sql()], "{context}");
            }
        }
    }
}

// More than one copy of a blog

fn find(db: &Db<Blocking>) -> Blog {
    db.blog.find(11).execute().unwrap().unwrap()
}

fn posts_of(db: &Db<Blocking>, title: &str) -> Vec<Post> {
    query!(db.post.where_(|p| p.title == title)).to_list().unwrap()
}

/// The program loads the blog with its posts, and something else has loaded it before or after, as to find out
/// whether it may be changed. What is left in the list came with it, so that this is no other copy.
#[test]
fn another_copy_does_not_matter_for_a_loaded_list() {
    type Load = fn(&Db<Blocking>) -> Blog;
    let with: Load = |db| loaded(db, "Rust");
    for (lists_posts, loads) in [(true, vec![with]), (true, vec![find, with]), (false, vec![find, with]), (false, vec![with, find]), (true, vec![with, with]), (false, vec![with, find, find, find, find, find])] {
        for (count, is_copied) in [(2, false), (12, false), (2, true), (12, true)] {
            if is_copied && lists_posts {
                // The program may have put the posts that it has listed into any blog.
                continue;
            }
            let titles: Vec<String> = (0..count).map(|number| format!("Post {number}")).collect();
            let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
            if lists_posts {
                db.post.to_list().unwrap();
            }
            let mut copies: Vec<Blog> = loads.iter().map(|load| load(&db)).collect();
            let rust = copies.iter_mut().rfind(|copy| !copy.posts.is_empty()).unwrap();
            rust.posts.retain(|post| post.title == "Post 1");
            if is_copied {
                rust.posts = rust.posts.clone();
            }
            for expected in [count - 1, 0] {
                db.blog.update(rust);
                assert_eq!(db.save_changes().unwrap(), expected, "{} loads, {count} posts, {lists_posts}, {is_copied}", loads.len());
            }
            assert_eq!(saved(&db).1, ["Post 1 in Rust by -"]);
        }
    }
}

/// The program puts posts into a blog that it has loaded without them, while the context knows all of them from
/// another copy.
#[test]
fn a_list_that_the_program_has_filled_loses_nothing() {
    type Fill = fn(&Db<Blocking>, &mut Blog);
    let fills: [(&str, Fill); 6] = [
        ("those of a query", |db, rust| rust.posts = posts_of(db, "Second")),
        ("one of a query, beside a visit", |db, rust| {
            rust.posts = posts_of(db, "Second");
            rust.visits.push(Visit { page: "/new".into(), ..Visit::default() });
        }),
        ("one that was found", |db, rust| rust.posts.push(db.post.find(32).execute().unwrap().unwrap())),
        ("a new one", |_, rust| rust.posts.push(post("New"))),
        ("one of a query and a new one", |db, rust| rust.posts = posts_of(db, "Second").into_iter().chain([post("New")]).collect()),
        ("one that comes from another blog", |db, rust| {
            let mut zig = load(db, "Zig");
            rust.posts.push(zig.posts.remove(0));
        }),
    ];
    for (name, fill) in fills {
        for is_first in [false, true] {
            for others in 0..4 {
                let visits = vec![Visit { page: "/".into(), ..Visit::default() }];
                let db = open_with(&[Blog { visits, ..blog("Rust", vec![post("First"), post("Second"), post("Third")]) }, blog("Zig", vec![post("Fourth")])]);
                let mut rust = is_first.then(|| find(&db));
                let loaded = load(&db, "Rust");
                let rust = rust.get_or_insert_with(|| find(&db));
                // The context does not keep all of the copies.
                for number in 0..others {
                    db.source().lock().execute_batch(&format!("UPDATE blogs SET name = 'Name {number}' WHERE id = 11")).unwrap();
                    load(&db, &format!("Name {number}"));
                }
                fill(&db, rust);
                for _ in 0..2 {
                    let updated = db.blog.update(rust);
                    db.save_changes().unwrap();
                    updated.assign_key(rust);
                }
                let count = query!(db.post.where_(|p| p.id <= 33)).count().execute().unwrap();
                assert_eq!((count, loaded.posts.len()), (3, 3), "{name}, {is_first}, {others}");
            }
        }
    }
}

/// The program empties the loaded list, or takes its new posts out of the other one again.
#[test]
fn an_empty_list_is_known_by_its_memory() {
    for count in 1..=9 {
        for (is_first, is_loaded) in [(false, false), (false, true), (true, false), (true, true)] {
            let titles: Vec<String> = (0..count).map(|number| format!("Post {number}")).collect();
            let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
            let mut other = is_first.then(|| find(&db));
            let mut rust = loaded(&db, "Rust");
            let other = other.get_or_insert_with(|| find(&db));
            let blog = if is_loaded { &mut rust } else { other };
            if !is_loaded {
                blog.posts.extend([post("New"), post("Newer")]);
            }
            blog.posts.retain(|post| post.title.is_empty());
            db.blog.update(blog);
            let expected = if is_loaded { count } else { 0 };
            assert_eq!(db.save_changes().unwrap(), expected, "{count} posts, {is_first}, {is_loaded}");
        }
    }
}

/// The blog moves in memory, as in a list that grows, and another query has found one more post since. The copy
/// of the program never had that.
#[test]
fn a_copy_that_moves_loses_no_post_of_a_later_one() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut blogs = vec![load(&db, "Rust")];
    blogs[0].name = "Changed".into();
    assert_eq!(update_and_save(&db, &mut blogs[0]), 1);
    db.post.add(&Post { blog_id: 11, ..post("Third") });
    db.save_changes().unwrap();
    let later = load(&db, "Changed");
    let mut moved = Box::new(blogs.remove(0));
    moved.posts[0].title = "First, changed".into();
    moved.posts.remove(1);
    assert_eq!(update_and_save(&db, &mut moved), 2);
    assert_eq!((later.posts.len(), saved(&db).1), (3, texts(&["First, changed in Changed by -", "Third in Changed by -"])));
}

/// The context no longer knows the blog to which the program has added a post. It may be the one that it is
/// given, unless the list is the loaded one.
#[test]
fn a_forgotten_copy_leaves_a_doubt() {
    for is_loaded in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
        let mut other = find(&db);
        other.posts.push(post("Third"));
        assert_eq!(update_and_save(&db, &mut other), 1);
        let kept: Vec<Blog> = (0..4).map(|_| loaded(&db, "Rust")).collect();
        let mut rust = loaded(&db, "Rust");
        if is_loaded {
            rust.posts.retain(|post| post.title != "Second");
            assert_eq!(update_and_save(&db, &mut rust), 1);
        } else {
            other.posts.push(post("Fourth"));
            assert_eq!(update_and_save(&db, &mut other), 1);
        }
        assert_eq!((kept.len(), db.post.count().execute().unwrap()), (4, if is_loaded { 2 } else { 4 }));
    }
}

/// The header of the blog is known from another copy. There can be only one.
#[test]
fn an_only_entity_is_replaced_in_every_copy() {
    for is_first in [false, true] {
        let db = open_with(&[whole_blog()]);
        let mut rust = is_first.then(|| find(&db));
        let loaded = load(&db, "Rust");
        let rust = rust.get_or_insert_with(|| find(&db));
        rust.header = Some(Header { text: "New".into(), ..Header::default() });
        assert_eq!(update_and_save(&db, rust), 2);
        assert_eq!((loaded.posts.len(), db.header.to_list().unwrap().len(), stored(&db, "Rust").header.unwrap().text.as_str()), (2, 1, "New"));
    }
}

/// Two copies of the blog replace the header by turns, so that each has one that the other one has deleted.
#[test]
fn copies_replace_the_only_entity_by_turns() {
    let db = open_with(&[whole_blog()]);
    let mut copies = [load(&db, "Rust"), load(&db, "Rust")];
    for number in 0..4 {
        let rust = &mut copies[number % 2];
        rust.header = Some(Header { text: format!("Header {number}"), ..Header::default() });
        assert_eq!(update_and_save(&db, rust), 2, "{number}");
        let headers = query!(db.header.select(|h| h.text)).to_list().unwrap();
        assert_eq!(headers, [format!("Header {number}")]);
    }
}

/// With another name or row version, it is no other copy.
#[test]
fn the_columns_tell_which_copy_it_is() {
    let db = open_with(&[whole_blog()]);
    let mut rust = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE blogs SET name = 'Changed'; UPDATE posts SET version = 7").unwrap();
    let (other, first, comments) = (find(&db), db.post.find(31).execute().unwrap().unwrap(), db.comment.to_list().unwrap());
    rust.posts[0].comments.remove(0);
    rust.posts.remove(1);
    db.blog.update(&rust);
    // The name is written too, as nobody knows which one is right.
    assert_eq!((other.name.as_str(), first.version, comments.len(), &queued(&db)[1..]), ("Changed", 7, 2, &[COMMENT.to_owned(), POST.to_owned()][..]));

    // The other blog has no list, which does not matter for this one.
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE blogs SET name = 'Changed'").unwrap();
    db.blog.update(&find(&db));
    rust.posts.remove(0);
    db.blog.update(&rust);
    assert_eq!(queued(&db).iter().filter(|sql| *sql == POST).count(), 1);

    // The post in another version has no comments, so that a new list cannot be of that.
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    let load_first = || query!(db.post.include(|p| p.comments)).single().execute().unwrap();
    let others = [load_first(), db.post.find(31).execute().unwrap().unwrap()];
    db.source().lock().execute_batch("UPDATE posts SET version = 7").unwrap();
    let mut first = load_first();
    first.comments = vec![comment("New")];
    db.post.update(&first);
    db.save_changes().unwrap();
    assert_eq!((others.map(|other| other.version), first.version), ([1, 1], 7));
    assert_eq!(query!(db.comment.select(|c| c.text)).to_list().unwrap(), ["New"]);
}

/// Another program has added a post since the older copy was loaded, which that never had.
#[test]
fn an_older_copy_loses_only_what_it_had() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    db.post.add(&Post { blog_id: 11, ..post("Third") });
    db.save_changes().unwrap();
    let later = load(&db, "Rust");
    rust.posts.clear();
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!((later.posts.len(), saved(&db).1), (3, texts(&["Third in Rust by -"])));
}

/// The post came into the list of the blog with it, so that this is the blog with the other posts.
#[test]
fn a_new_post_tells_in_which_list_it_is() {
    for is_first in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let mut other = is_first.then(|| find(&db));
        let mut rust = load(&db, "Rust");
        let other = other.get_or_insert_with(|| find(&db));
        rust.posts.push(post("Second"));
        assert_eq!(update_and_save(&db, &mut rust), 1);
        rust.posts.remove(0);
        assert_eq!((update_and_save(&db, &mut rust), other.id), (1, 11));
        assert_eq!(saved(&db).1, ["Second in Rust by -"]);
    }
}

/// The program had the post in many ways before it puts it into a blog that it has loaded without its posts.
#[test]
fn a_post_from_anywhere_can_be_put_into_a_list() {
    type Get = fn(&Db<Blocking>) -> Post;
    let found: Get = |db| db.post.find(32).execute().unwrap().unwrap();
    let untracked: Get = |db| db.post.as_no_tracking().to_list().unwrap().remove(1);
    let ways: [(&str, Get, Get); 5] = [
        ("found", found, found),
        ("saved", found, |db| {
            let mut second = untracked_post(db);
            second.title = "Changed".into();
            let updated = db.post.update(&second);
            db.save_changes().unwrap();
            updated.assign_key(&mut second);
            second
        }),
        ("reloaded", found, |db| {
            let mut second = untracked_post(db);
            assert!(db.post.reload(&mut second).unwrap());
            second
        }),
        ("another version", |db| {
            let second = db.post.find(32).execute().unwrap().unwrap();
            db.source().lock().execute_batch("UPDATE posts SET version = 9 WHERE id = 32").unwrap();
            second
        }, untracked),
        ("forgotten by the context", untracked, |db| {
            let second = untracked_post(db);
            db.post.detach(&second);
            second
        }),
    ];
    for (name, before, after) in ways {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
        let mut rust = find(&db);
        before(&db);
        let loaded = load(&db, "Rust");
        rust.posts = vec![after(&db)];
        db.blog.update(&rust);
        db.save_changes().unwrap();
        assert_eq!((loaded.posts.len(), db.post.count().execute().unwrap()), (3, 3), "{name}");
    }
}

fn untracked_post(db: &Db<Blocking>) -> Post {
    query!(db.post.as_no_tracking().where_(|p| p.id == 32)).single().execute().unwrap()
}

/// The program has put posts into the blog before, and goes on with that after another query has loaded all.
#[test]
fn a_filled_list_can_get_more() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
    let mut rust = find(&db);
    rust.posts = posts_of(&db, "Second");
    rust.posts.push(post("New"));
    assert_eq!(update_and_save(&db, &mut rust), 1);
    let loaded = load(&db, "Rust");
    rust.posts.extend(posts_of(&db, "Third"));
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!((loaded.posts.len(), db.post.count().execute().unwrap()), (4, 4));
}

/// The post loses its author and gets another blog. The one does not take back the other. What the program has
/// of it still has the foreign key to its author, unlike in Entity Framework, which counts when the context is
/// given that later.
#[test]
fn one_can_lose_its_author_and_move() {
    for (is_author_first, clears_key, expected) in [(true, true, "-"), (true, false, "Ann"), (false, true, "-"), (false, false, "-")] {
        let db = open_with_writers();
        let (mut ann, mut zig) = (writer(&db, "Ann"), load(&db, "Zig"));
        let mut first = ann.written.remove(0);
        if clears_key {
            first.author_id = None;
        }
        zig.posts.push(first);
        if is_author_first {
            db.author.update(&ann);
            db.blog.update(&zig);
        } else {
            db.blog.update(&zig);
            db.author.update(&ann);
        }
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, [&format!("First in Zig by {expected}"), "Second in Rust by Bob"], "{is_author_first}, {clears_key}");
    }

    // It was taken out of its blog, and another author gets it: it stays where it was, with its comments.
    let db = open_with_writers();
    let (mut rust, mut bob) = (load(&db, "Rust"), writer(&db, "Bob"));
    bob.written.push(rust.posts.remove(0));
    db.blog.update(&rust);
    db.author.update(&bob);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!((saved(&db).1[0].as_str(), db.comment.count().execute().unwrap()), ("First in Rust by Bob", 1));

    // The same in one graph, whose blog belongs to Ann.
    let db = open_with_writers();
    db.source().lock().execute_batch("UPDATE blogs SET owner_id = 21").unwrap();
    let include = query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts));
    let read = |name: &str| query!(include.where_(|b| b.name == name)).single().execute().unwrap();
    let mut rust = read("Rust");
    rust.posts.sort_by_key(|post| post.id);
    let second = rust.posts.remove(1);
    rust.owner.as_mut().unwrap().written.push(second);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Ann", "Second in Rust by Ann"]);
    db.source().discard_changes();
    let mut zig = read("Zig");
    let moving = zig.owner.as_mut().unwrap().written.pop().unwrap();
    zig.posts.push(moving);
    db.blog.update(&zig);
    db.save_changes().unwrap();
    let mut posts = saved(&db).1;
    posts.sort_unstable_by_key(|post| post.contains("Rust"));
    assert!(posts[0].ends_with("in Zig by -") && posts[1].ends_with("in Rust by Ann"), "{posts:?}");
}

/// The blog has no list for a while, and gives the post back then. It stays without the author whom it lost
/// meanwhile. Or that one gets it back, and it keeps what has changed in between.
#[test]
fn one_change_does_not_take_back_another_one() {
    let db = open_with_writers();
    let (mut rust, mut ann) = (load(&db, "Rust"), writer(&db, "Ann"));
    let posts = std::mem::take(&mut rust.posts);
    db.blog.update(&rust);
    ann.written.clear();
    db.author.update(&ann);
    rust.posts = posts;
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1[0], "First in Rust by -");

    let db = open_with_writers();
    let (mut rust, mut ann) = (load(&db, "Rust"), writer(&db, "Ann"));
    let first = ann.written.remove(0);
    db.author.update(&ann);
    rust.posts[0].title = "Changed".into();
    db.blog.update(&rust);
    ann.written.push(first);
    db.author.update(&ann);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1[0], "Changed in Rust by Ann");
}

/// The author with the list came from another query.
#[test]
fn a_list_of_an_entity_from_elsewhere_counts() {
    let db = open_with_writers();
    let mut rust = load(&db, "Rust");
    rust.posts[1].author = Some(writer(&db, "Ann"));
    assert_eq!(update_and_save(&db, &mut rust), 1);
    rust.posts[1].author.as_mut().unwrap().written.remove(0);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Second in Rust by Ann"]);
}

/// The post comes back while the save deletes it. The next save tells when that was too late.
#[tokio::test]
async fn one_that_comes_back_during_the_save_is_kept_or_missed() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First"), post("Second")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        let first = rust.posts.remove(0);
        db.blog.update(&rust);
        let mut save = Box::pin(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        if !ended {
            rust.posts.push(first);
            db.blog.update(&rust);
            save.await.unwrap();
            let is_missed = matches!(db.save_changes_async().await, Err(QueryError::RowNotFound { .. }));
            assert_eq!(db.post.count_async().await.unwrap(), if is_missed { 1 } else { 2 }, "after {polls} polls");
        }
        ended
    })
    .await;
}

/// The loaded blog loses its list, and is as the other copy was. So the next one may be that, which only adds.
#[test]
fn a_copy_that_loses_its_list_leaves_a_doubt() {
    for (is_first, count) in [(false, 1), (false, 2), (true, 1), (true, 2)] {
        for name in ["Rust", "Changed"] {
            let db = open_with(&[blog("Rust", ["First", "Second"][..count].iter().map(|title| post(title)).collect())]);
            let mut other = is_first.then(|| find(&db));
            let mut rust = load(&db, "Rust");
            let other = other.get_or_insert_with(|| find(&db));
            (rust.posts, rust.name) = (Vec::new(), name.into());
            db.blog.update(&rust);
            other.posts.push(post("Third"));
            db.blog.update(other);
            db.save_changes().unwrap();
            assert_eq!(db.post.count().execute().unwrap(), count + 1, "{is_first}, {count}, {name}");
        }
    }
}

/// The program has added the post on its own before it puts it into the blog.
#[test]
fn an_added_post_can_be_put_into_a_list() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = find(&db);
    let mut third = Post { blog_id: 11, ..post("Third") };
    let added = db.post.add(&third);
    db.save_changes().unwrap();
    added.assign_key(&mut third);
    let loaded = load(&db, "Rust");
    rust.posts.push(third);
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!((loaded.posts.len(), db.post.count().execute().unwrap()), (3, 3));
}

/// Other lists come and go, so that a new one may get the memory of one that a query returned.
#[test]
fn a_list_in_the_memory_of_another_one_loses_nothing() {
    for count in 1..=8 {
        let titles: Vec<String> = (0..count).map(|number| format!("Post {number}")).collect();
        let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
        for round in 0..8 {
            let kept = load(&db, "Rust").posts.len();
            let mut rust = find(&db);
            for number in 0..=round {
                rust.posts.push(post(&format!("New {number}")));
            }
            rust.posts.clear();
            db.blog.update(&rust);
            assert_eq!((db.save_changes().unwrap(), kept), (0, count), "{count} posts, round {round}");
        }

        // The program has found the posts since then. It makes a list for as many as there are, or one that is full.
        for round in 0..8 {
            let mut rust = find(&db);
            drop(load(&db, "Rust"));
            rust.posts = Vec::with_capacity(count);
            rust.posts.extend(posts_of(&db, "Post 0"));
            db.blog.update(&rust);
            assert_eq!(db.save_changes().unwrap(), 0, "{count} posts, round {round}");
        }
        for size in 1..count + 5 {
            let mut rust = find(&db);
            let new: Vec<Post> = (1..size).map(|number| post(&format!("New {size}, {number}"))).collect();
            drop(load(&db, "Rust"));
            rust.posts = Vec::with_capacity(size);
            rust.posts.extend(posts_of(&db, "Post 0").into_iter().chain(new));
            db.blog.update(&rust);
            assert_eq!(db.save_changes().unwrap(), size - 1, "{count} posts, {size} in the list");
        }
    }
}

// Entities at their places in a graph

/// The post is in the list of its author too, without its comments and tags. Its place in the blog tells which
/// one it is, or its tag, which came with the blog. On its own and with nothing but a new comment, it may be the
/// one of the author.
#[test]
fn the_place_tells_which_copy_it_is() {
    for (has_tag, is_alone, expected) in [(false, false, &["New"][..]), (true, false, &["New"]), (true, true, &["New"]), (false, true, &["New", "Old"])] {
        let db = open();
        db.author.add(&author("Ann"));
        db.tag.add(&tag("rust"));
        db.save_changes().unwrap();
        let text = |text: &str| Comment { writer_id: 21, text: text.into(), ..Comment::default() };
        let tags = Vec::from_iter(has_tag.then(|| PostTag { tag_name: "rust".into(), rank: 1, ..PostTag::default() }));
        let first = Post { author_id: Some(21), comments: vec![text("Old")], tags, ..post("First") };
        db.blog.add(&Blog { owner_id: Some(21), ..blog("Rust", vec![first]) });
        db.save_changes().unwrap();
        db.source().discard_changes();
        let include = query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts).then_include(|p| p.comments).include(|b| b.posts).then_include(|p| p.tags));
        let mut rust = include.single().execute().unwrap();
        assert_eq!(rust.owner.as_ref().unwrap().written.len(), 1);
        rust.posts[0].comments = vec![text("New")];
        if is_alone { drop(db.post.update(&rust.posts[0])) } else { drop(db.blog.update(&rust)) }
        db.save_changes().unwrap();
        assert_eq!(query!(db.comment.order_by(|c| c.text).select(|c| c.text)).to_list().unwrap(), expected, "{has_tag}, {is_alone}");
    }
}

/// The program gives the post to the context alone, or with its blog, where it may have another place by then.
#[test]
fn an_entity_is_known_where_it_was_given_alone() {
    for number in 0..8 {
        let [is_alone_first, is_alone_then, reverses] = [1, 2, 4].map(|bit| number & bit != 0);
        let context = format!("{is_alone_first}, {is_alone_then}, {reverses}");
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
        db.tag.add(&tag("rust"));
        db.save_changes().unwrap();
        let mut rust = load(&db, "Rust");
        let first = &mut rust.posts[0];
        first.tags.push(PostTag { tag_name: "rust".into(), rank: 1, ..PostTag::default() });
        first.title = "Changed".into();
        if is_alone_first {
            let updated = db.post.update(&rust.posts[0]);
            db.save_changes().unwrap();
            updated.assign_key(&mut rust.posts[0]);
        } else {
            update_and_save(&db, &mut rust);
        }
        if reverses {
            rust.posts.reverse();
        }
        let first = rust.posts.iter_mut().find(|post| post.id == 31).unwrap();
        assert_eq!(first.tags.pop().unwrap().post_id, 31, "{context}");
        if is_alone_then { drop(db.post.update(first)) } else { drop(db.blog.update(&rust)) }
        assert_eq!(db.save_changes().unwrap(), 1, "{context}");
        assert_eq!(db.post_tag.count().execute().unwrap(), 0, "{context}");
        // The tag comes back with the same key.
        let first = rust.posts.iter_mut().find(|post| post.id == 31).unwrap();
        first.tags.push(PostTag { tag_name: "rust".into(), rank: 2, ..PostTag::default() });
        if is_alone_first { drop(db.post.update(first)) } else { drop(db.blog.update(&rust)) }
        assert_eq!(db.save_changes().unwrap(), 1, "{context}");
        assert_eq!(db.post_tag.count().execute().unwrap(), 1, "{context}");
    }
}

/// A function that only borrows the blog adds a post to a clone. The blog that the query has returned does not get
/// that, and is known by the memory of its lists. So saving it later deletes nothing but what it has lost itself.
#[test]
fn the_original_of_a_clone_keeps_what_the_clone_has_added() {
    for (count, comes_later) in [(0, false), (2, false), (0, true), (2, true)] {
        let db = open_with(&[blog("Rust", ["First", "Second"][..count].iter().map(|title| post(title)).collect())]);
        let mut rust = if comes_later { db.blog.find(11).execute().unwrap().unwrap() } else { loaded(&db, "Rust") };
        if comes_later {
            db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        }
        for number in 0..3 {
            let mut copy = rust.clone();
            copy.posts.push(post(&format!("New {number}")));
            db.blog.update(&copy);
            assert_eq!(db.save_changes().unwrap(), 1);
            rust.name = format!("Name {number}");
            assert_eq!(update_and_save(&db, &mut rust), 1, "{count}, {comes_later}: {number}");
        }
        assert_eq!(db.post.count().execute().unwrap(), count + 3);
        rust.posts.clear();
        assert_eq!(update_and_save(&db, &mut rust), count, "{count}, {comes_later}");
        assert_eq!(db.post.count().execute().unwrap(), 3);
        // Once it is full, the list tells no more, and what the blog was before does not count.
        rust.posts.extend((0..rust.posts.capacity()).map(|number| post(&format!("Last {number}"))));
        db.blog.update(&rust);
        rust.posts.pop();
        let left = rust.posts.len();
        assert_eq!(update_and_save(&db, &mut rust), left, "{count}, {comes_later}");
    }
    // The same for a post in the blog, which gets a comment on its own.
    for gets_comments in [false, true] {
        let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Good")], ..post("First") }])]);
        let mut rust = if gets_comments { query!(db.blog.include(|b| b.posts)).single().execute().unwrap() } else { loaded(&db, "Rust") };
        if gets_comments {
            db.post.entry(&mut rust.posts[0]).collection(|p| p.comments).load().unwrap();
        }
        rust.posts[0].title = "Changed".into();
        db.post.update(&rust.posts[0]);
        assert_eq!(db.save_changes().unwrap(), 1);
        let mut copy = rust.posts[0].clone();
        copy.comments.push(comment("New"));
        db.post.update(&copy);
        assert_eq!(db.save_changes().unwrap(), 2);
        rust.posts[0].comments[0].text = "Better".into();
        assert_eq!(update_and_save(&db, &mut rust), 1, "{gets_comments}");
        rust.posts[0].comments.clear();
        assert_eq!(update_and_save(&db, &mut rust), 1, "{gets_comments}");
        assert_eq!(query!(db.comment.select(|c| c.text)).to_list().unwrap(), ["New"]);
    }
}

/// The list of the first copy is loaded, though it is empty. Another copy, from a query without the list, adds a post.
#[test]
fn an_empty_list_is_known_after_another_copy_has_added() {
    for (order, clears) in [(false, false), (false, true), (true, false), (true, true)] {
        let db = open_with(&[blog("Rust", Vec::new())]);
        let (one, two) = (find(&db), loaded(&db, "Rust"));
        let (mut other, mut rust) = if order { (find(&db), two) } else { (one, loaded(&db, "Rust")) };
        other.posts.push(post("New"));
        assert_eq!(update_and_save(&db, &mut other), 1);
        rust.name = "Changed".into();
        if clears {
            rust.posts.clear();
        }
        assert_eq!(update_and_save(&db, &mut rust), 1, "{order}, {clears}");
        assert_eq!(db.post.count().execute().unwrap(), 1, "{order}, {clears}");
    }
}

/// One copy of the blog has its posts, and the others were loaded without them, before that or later. The program
/// adds new posts and posts that it has found to all of them, and takes some out. Only those are deleted that the
/// loaded one has lost, or none when it may be another one.
#[test]
fn random_copies_lose_only_what_was_taken_out() {
    let mut deleted = 0;
    for seed in 1..=300u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let titles: Vec<String> = (0..1 + random.below(5)).map(|number| format!("Post {number}")).collect();
        let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
        let count = 2 + random.below(3);
        let loaded = random.below(count);
        let mut copies: Vec<Blog> = (0..count).map(|number| if number == loaded { load(&db, "Rust") } else { find(&db) }).collect();
        let (mut steps, mut taken) = (vec![format!("{loaded} of {count} is loaded, {} posts", titles.len())], Vec::new());
        for number in 0..3 + random.below(8) {
            let one = random.below(count);
            let list = &mut copies[one].posts;
            let position = random.below(list.len().max(1));
            let step = match random.below(6) {
                0 => {
                    list.push(post(&format!("New {number}")));
                    "new"
                }
                1 | 2 if !list.is_empty() => {
                    taken.push(list.remove(position).id);
                    "remove"
                }
                3 if one != loaded => {
                    let id = 31 + random.below(titles.len()) as i64;
                    let Some(found) = db.post.find(id).execute().unwrap().filter(|found| list.iter().all(|post| post.id != found.id)) else { continue };
                    list.push(found);
                    "find"
                }
                4 if random.below(3) == 0 => {
                    taken.extend(list.iter().map(|post| post.id));
                    list.clear();
                    "clear"
                }
                5 if !list.is_empty() => {
                    list[position].title = format!("Changed {number}");
                    "change"
                }
                _ => continue,
            };
            let ids = |blog: &Blog| blog.posts.iter().map(|post| post.id).collect::<Vec<_>>();
            steps.push(format!("{one}: {step} {:?}", ids(&copies[one])));
            if random.below(3) == 0 {
                continue;
            }
            let read = || query!(db.post.as_no_tracking().order_by(|p| p.id).select(|p| p.id)).to_list().unwrap();
            let before = read();
            let updated = db.blog.update(&copies[one]);
            if db.save_changes().is_err() {
                // It was deleted by another copy.
                break;
            }
            updated.assign_key(&mut copies[one]);
            let after = read();
            let lost: Vec<i64> = before.into_iter().filter(|id| !after.contains(id)).collect();
            deleted += lost.len();
            assert!(lost.iter().all(|id| taken.contains(id)), "seed {seed}, lost {lost:?}: {}", steps.join(" | "));
        }
    }
    assert!(deleted > if CLONES { 50 } else { 100 }, "{deleted} posts are deleted");
}

/// A tag was deleted, and the post has it again. Before the save, the post moves to another blog with it.
#[test]
fn what_is_new_in_a_post_moves_with_it() {
    for is_first in [false, true] {
        let db = open_with(&[blog("Rust", vec![tagged("First", &["a"])]), blog("Zig", Vec::new())]);
        let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
        rust.posts[0].tags.clear();
        assert_eq!(update_and_save(&db, &mut rust), 1);
        rust.posts[0].tags.push(PostTag { tag_name: "a".into(), rank: 2, ..PostTag::default() });
        db.blog.update(&rust);
        zig.posts.push(rust.posts.remove(0));
        if is_first {
            db.blog.update_range([&zig, &rust]);
        } else {
            db.blog.update_range([&rust, &zig]);
        }
        db.save_changes().unwrap();
        assert_eq!((saved(&db).1, db.post_tag.count().execute().unwrap()), (texts(&["First in Zig by -"]), 1), "{is_first}");
    }
}

/// The post has other comments than before, and its author another name. The author tells that it is the post of
/// the blog, and not the one in the list of the owner, which has neither.
#[test]
fn a_new_list_hides_no_other_change() {
    let db = open();
    db.author.add(&author("Ann"));
    let text = |text: &str| Comment { writer_id: 21, text: text.into(), ..Comment::default() };
    db.save_changes().unwrap();
    db.blog.add(&Blog { owner_id: Some(21), ..blog("Rust", vec![Post { author_id: Some(21), comments: ["A", "B", "C", "D"].map(text).to_vec(), ..post("First") }]) });
    db.save_changes().unwrap();
    db.source().discard_changes();
    let include = query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts).then_include(|p| p.comments).include(|b| b.posts).then_include(|p| p.author));
    let mut rust = include.single().execute().unwrap();
    let first = &mut rust.posts[0];
    first.comments = vec![text("New")];
    first.author.as_mut().unwrap().name = "Anna".into();
    db.post.update(first);
    assert_eq!(db.save_changes().unwrap(), 6);
    assert_eq!((rust.owner.unwrap().written.len(), saved(&db).1), (1, texts(&["First in Rust by Anna"])));
    assert_eq!(query!(db.comment.select(|c| c.text)).to_list().unwrap(), ["New"]);
}

/// The post is in the list of its author without its comments. The program puts one of them there, which it has
/// from the post of the blog.
#[test]
fn a_list_that_was_not_loaded_at_its_place_loses_nothing() {
    let db = open_with_writers();
    let text = |text: &str| Comment { writer_id: 22, text: text.into(), ..Comment::default() };
    db.comment.add(&Comment { post_id: 31, ..text("Another one") });
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut ann = writer(&db, "Ann");
    let rust = load(&db, "Rust");
    let comments = &rust.posts.iter().find(|post| post.id == 31).unwrap().comments;
    assert_eq!(comments.len(), 2);
    ann.written[0].comments.push(comments[0].clone());
    db.author.update(&ann);
    db.save_changes().unwrap();
    assert_eq!(db.comment.count().execute().unwrap(), 2);
}

/// The post was given alone from its place in the blog, where it still is, but with another tag.
#[test]
fn its_place_in_memory_tells_which_one_it_is() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    db.tag.add_range(&["a", "b"].map(tag));
    db.save_changes().unwrap();
    let tag_of = |name: &str| PostTag { tag_name: name.into(), rank: 1, ..PostTag::default() };
    let mut rust = load(&db, "Rust");
    rust.posts[0].tags.push(tag_of("a"));
    let updated = db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust.posts[0]);
    rust.posts[0].tags = vec![tag_of("b")];
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(query!(db.post_tag.select(|t| t.tag_name)).to_list().unwrap(), ["b"]);
}

/// Two copies of a post get the same title, and only the one that was loaded alone gets a comment too.
#[test]
fn the_same_change_does_not_make_two_copies_one() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    let mut rust = load(&db, "Rust");
    let mut first = query!(db.post.include(|p| p.comments)).single().execute().unwrap();
    first.title = "Changed".into();
    first.comments.push(comment("New"));
    let updated = db.post.update(&first);
    db.save_changes().unwrap();
    updated.assign_key(&mut first);
    rust.posts[0].title = "Changed".into();
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((db.comment.count().execute().unwrap(), first.comments.len()), (2, 2));
}

/// The program had the post alone and gave it a comment, before it loaded the blog. In that, the post is at its
/// place, so that it is no older copy.
#[test]
fn an_older_copy_does_not_come_to_a_place() {
    for loads in [1, 5] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let mut first = db.post.find(31).execute().unwrap().unwrap();
        first.comments.push(comment("Old"));
        let updated = db.post.update(&first);
        db.save_changes().unwrap();
        updated.assign_key(&mut first);
        let mut blogs: Vec<Blog> = (0..loads).map(|_| load(&db, "Rust")).collect();
        let rust = blogs.last_mut().unwrap();
        rust.posts[0].comments = vec![comment("New")];
        db.blog.update(rust);
        db.save_changes().unwrap();
        assert_eq!(query!(db.comment.select(|c| c.text)).to_list().unwrap(), ["New"], "{loads} loads");
    }
}

/// Other code has found the blog without its posts, and has listed all posts, before the query or after it. The
/// posts in the loaded list are still those that the query has put there.
#[test]
fn a_loaded_list_is_whole_whatever_else_was_loaded() {
    type Change = fn(&mut Blog);
    let changes: [(&str, usize, Change); 4] = [
        ("one goes", 1, |rust| drop(rust.posts.remove(1))),
        ("all go", 3, |rust| rust.posts.clear()),
        ("one goes, and another one changes", 1, |rust| {
            rust.posts.remove(2);
            rust.posts[0].title = "Changed".into();
        }),
        ("all go, and a new one comes", 3, |rust| {
            rust.posts.clear();
            rust.posts.push(post("New"));
        }),
    ];
    for (name, count, change) in changes {
        for number in 0..16 {
            let [finds_first, lists_first, finds_then, lists_then] = [1, 2, 4, 8].map(|bit| number & bit != 0);
            let context = format!("{name}, {finds_first}, {lists_first}, {finds_then}, {lists_then}");
            let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
            let others = |finds: bool, lists: bool| (finds.then(|| find(&db)), lists.then(|| db.post.to_list().unwrap()));
            let first = others(finds_first, lists_first);
            let mut rust = loaded(&db, "Rust");
            let then = others(finds_then, lists_then);
            rust.name = "Changed".into();
            assert_eq!(update_and_save(&db, &mut rust), 1, "{context}");
            change(&mut rust);
            db.blog.update(&rust);
            assert_eq!(queued(&db).iter().filter(|sql| *sql == POST).count(), count, "{context}");
            db.save_changes().unwrap();
            assert_eq!(rust.posts.len(), db.post.count().execute().unwrap(), "{context}");
            drop((first, then));
        }
    }
}

/// Other code changes the blog without its posts, before the program takes one out of the loaded list, or after
/// that.
#[test]
fn an_update_without_the_list_does_not_matter_for_a_loaded_one() {
    for number in 0..8 {
        let [is_first, renames, updates_first] = [1, 2, 4].map(|bit| number & bit != 0);
        let context = format!("{is_first}, {renames}, {updates_first}");
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
        let mut other = is_first.then(|| find(&db));
        let mut rust = loaded(&db, "Rust");
        let other = other.get_or_insert_with(|| find(&db));
        if updates_first {
            update_and_save(&db, &mut rust);
        }
        if renames {
            other.name = "Changed".into();
        }
        assert_eq!(update_and_save(&db, other), usize::from(renames), "{context}");
        rust.name = other.name.clone();
        rust.posts.remove(1);
        assert_eq!(update_and_save(&db, &mut rust), 1, "{context}");
        assert_eq!(saved(&db).1.len(), 2, "{context}");
    }
}

/// A post goes to another blog and back again before the save. The context may take the first blog for an older
/// copy when it is as that is without the post, and gets both blogs in any order. The post stays all the same,
/// and so does the one of an author.
#[test]
fn what_comes_back_before_the_save_stays() {
    for number in 0..32 {
        let [is_reversed_first, is_reversed_then, clones, deletes, gives_older] = [1, 2, 4, 8, 16].map(|bit| number & bit != 0);
        let context = format!("{is_reversed_first}, {is_reversed_then}, {clones}, {deletes}, {gives_older}");
        let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", vec![post("Second")])]);
        let older = loaded(&db, "Rust");
        if gives_older {
            db.blog.update(&older);
        }
        db.post.add(&Post { blog_id: 11, ..post("Third") });
        db.save_changes().unwrap();
        let (rust, zig) = (loaded(&db, "Rust"), loaded(&db, "Zig"));
        let (mut rust, mut zig) = if clones { (rust.clone(), zig.clone()) } else { (rust, zig) };
        let update = |rust: &Blog, zig: &Blog, is_reversed: bool| {
            let blogs = if is_reversed { [zig, rust] } else { [rust, zig] };
            db.blog.update_range(blogs);
        };
        zig.posts.push(rust.posts.remove(1));
        update(&rust, &zig, is_reversed_first);
        let third = zig.posts.remove(1);
        if !deletes {
            rust.posts.push(third);
        }
        update(&rust, &zig, is_reversed_then);
        db.save_changes().unwrap();
        let expected: &[&str] = if deletes { &["First in Rust by -", "Second in Zig by -"] } else { &["First in Rust by -", "Second in Zig by -", "Third in Rust by -"] };
        assert_eq!((older.posts.len(), saved(&db).1), (1, texts(expected)), "{context}");
    }

    let db = open_with_writers();
    db.post.add(&Post { blog_id: 11, author_id: Some(21), ..post("Third") });
    db.save_changes().unwrap();
    let older = writer(&db, "Ann");
    let (mut ann, mut bob) = (writer(&db, "Ann"), writer(&db, "Bob"));
    for is_back in [false, true] {
        let (from, to) = if is_back { (&mut bob, &mut ann) } else { (&mut ann, &mut bob) };
        to.written.push(from.written.pop().unwrap());
        db.author.update(&ann.clone());
        db.author.update(&bob.clone());
    }
    db.save_changes().unwrap();
    assert_eq!((older.written.len(), saved(&db).1[2].as_str()), (2, "Third in Rust by Ann"));
}

/// The program sets the foreign key too as it moves the post, and not when it comes back. Only the other blog was
/// given in between, so that the first one still had the post when the context last saw it.
#[test]
fn a_post_comes_back_with_the_key_of_the_other_blog() {
    for is_reversed in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second")]), blog("Zig", Vec::new())]);
        let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
        zig.posts.push(Post { blog_id: 12, ..rust.posts.remove(1) });
        db.blog.update(&zig);
        rust.posts.push(zig.posts.remove(0));
        db.blog.update_range(if is_reversed { [&zig, &rust] } else { [&rust, &zig] });
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, ["First in Rust by -", "Second in Rust by -"], "{is_reversed}");
    }
}

/// The blog gets a new post, which is not in the list that the program makes of it then. The place of the blog
/// tells that it is still this one, and not another one that never had the post.
#[test]
fn a_new_post_leaves_with_the_list() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = loaded(&db, "Rust").clone();
    let other = loaded(&db, "Rust");
    rust.posts.push(post("New"));
    db.blog.update(&rust);
    rust.posts = rust.posts.iter().filter(|post| post.id != 0).cloned().collect();
    db.blog.update(&rust);
    assert_eq!((db.save_changes().unwrap(), other.posts.len(), db.post.count().execute().unwrap()), (0, 1, 1));
}

/// A query has loaded the comments of the post, though there were none, after another program changed it. Or that
/// changes it afterwards, and the program reloads it. What it adds to the list then can be taken out.
#[test]
fn an_empty_list_of_a_changed_row_was_loaded() {
    for reloads in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let found = db.post.find(31).execute().unwrap().unwrap();
        let change = || db.source().lock().execute_batch("UPDATE posts SET title = 'Changed', version = version + 1").unwrap();
        if !reloads {
            change();
        }
        let mut first = query!(db.post.include(|p| p.comments)).single().execute().unwrap();
        if reloads {
            change();
            assert!(db.post.reload(&mut first).unwrap());
        }
        assert_eq!((first.title.as_str(), found.title.as_str()), ("Changed", "First"));
        first.comments.push(comment("New"));
        for expected in [1, 0] {
            let updated = db.post.update(&first);
            db.save_changes().unwrap();
            updated.assign_key(&mut first);
            assert_eq!(db.comment.count().execute().unwrap(), expected, "{reloads}");
            first.comments.clear();
        }
    }
}

// A tag has no row version, which would tell its copies apart.

/// A tag with these names, in a context that knows nothing of it.
fn open_with_names(texts: &[&str]) -> Db<Blocking> {
    let db = open();
    let names = texts.iter().map(|text| TagName { text: text.to_string(), ..TagName::default() }).collect();
    db.tag.add(&Tag { names, ..tag("rust") });
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

fn load_tag(db: &Db<Blocking>) -> Tag {
    query!(db.tag.include(|t| t.names)).single().execute().unwrap()
}

fn names(db: &Db<Blocking>) -> Vec<String> {
    query!(db.tag_name.order_by(|n| n.id).select(|n| n.text)).to_list().unwrap()
}

/// Another query has returned the tag with the texts that this one gets later, and with one name more. The color
/// tells that this is not that one.
#[test]
fn another_color_is_another_copy() {
    let db = open_with_names(&["One", "Two", "Three"]);
    let mut rust = load_tag(&db).clone();
    db.source().lock().execute_batch("UPDATE tags SET color = 'blue'; UPDATE tag_names SET text = text || '!'; INSERT INTO tag_names (tag_name, text) VALUES ('rust', 'Four')").unwrap();
    let other = load_tag(&db);
    rust.names.iter_mut().for_each(|name| name.text += "!");
    db.tag.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((other.names.len(), names(&db).len()), (4, 4));
}

/// The program shows one copy of the tag, and changes others back to what that has.
#[test]
fn a_text_is_set_back_in_a_loaded_list() {
    let db = open_with_names(&["One", "Two"]);
    let shown = load_tag(&db);
    // The next one may get the memory of this one.
    drop(load_tag(&db));
    for text in ["Changed", "One", "Changed", "One"] {
        let mut rust = load_tag(&db);
        rust.names[0].text = text.into();
        db.tag.update(&rust);
        assert_eq!(db.save_changes().unwrap(), 1, "{text}");
        assert_eq!(names(&db), [text, "Two"]);
    }
    assert_eq!(shown.names.len(), 2);
}

/// Each of two copies has one name that the other one lacks. A list without it is as much like the one as the
/// other, so that nothing is deleted that only one of them had.
#[test]
fn copies_that_are_as_close_lose_nothing() {
    for is_first in [false, true] {
        let db = open_with_names(&["One", "Two", "Three"]);
        let first = load_tag(&db);
        db.source().lock().execute_batch("DELETE FROM tag_names WHERE text = 'Three'; INSERT INTO tag_names (tag_name, text) VALUES ('rust', 'Four')").unwrap();
        let second = load_tag(&db);
        let mut rust = if is_first { first.clone() } else { second.clone() };
        rust.names.pop();
        db.tag.update(&rust);
        db.save_changes().unwrap();
        assert_eq!((first.names.len(), names(&db)), (3, texts(&["One", "Two", "Four"])), "{is_first}");
    }
}

/// The program puts a name that it has found into the copy that lacks it, together with a new one. That makes it
/// more like the other copy, which has one more.
#[test]
fn a_name_that_was_found_makes_no_other_copy() {
    let db = open_with_names(&["One"]);
    let mut rust = load_tag(&db).clone();
    db.source().lock().execute_batch("INSERT INTO tag_names (tag_name, text) VALUES ('rust', 'Two'), ('rust', 'Three')").unwrap();
    let other = load_tag(&db);
    rust.names.extend(query!(db.tag_name.where_(|n| n.text == "Two")).to_list().unwrap());
    rust.names.push(TagName { text: "New".into(), ..TagName::default() });
    db.tag.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((other.names.len(), names(&db)), (3, texts(&["One", "Two", "Three", "New"])));
}

/// The program puts the only name into the copy that it has loaded without them, and one more. That holds all
/// that the other copy has, which never gets the new one.
#[test]
fn a_copy_with_more_names_is_another_one() {
    let db = open_with_names(&["One"]);
    let mut rust = load_tag(&db).clone();
    let mut other = db.tag.find("rust").execute().unwrap().unwrap();
    other.names = db.tag_name.to_list().unwrap();
    other.names.push(TagName { text: "New".into(), ..TagName::default() });
    let updated = db.tag.update(&other);
    db.save_changes().unwrap();
    updated.assign_key(&mut other);
    rust.color = "blue".into();
    db.tag.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((other.names.len(), names(&db)), (2, texts(&["One", "New"])));
}

/// The program puts a clone of the post into the other blog, and then into a third one, which loses it. The first
/// blog still has the post in its list, which only counts until the first save.
#[test]
fn an_old_list_keeps_nothing_after_the_save() {
    for gives_first in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new()), blog("Go", Vec::new())]);
        let [mut rust, mut zig, mut go] = ["Rust", "Zig", "Go"].map(|name| load(&db, name));
        zig.posts.push(rust.posts[0].clone());
        let updated = db.blog.update(&zig);
        rust.name = "Changed".into();
        db.blog.update(&rust);
        db.save_changes().unwrap();
        updated.assign_key(&mut zig);
        assert_eq!(saved(&db).1, ["First in Zig by -"]);
        go.posts.push(zig.posts.remove(0));
        db.blog.update_range([&go, &zig]);
        if gives_first {
            rust.name = "Changed again".into();
            db.blog.update(&rust);
        }
        go.posts.clear();
        db.blog.update(&go);
        db.save_changes().unwrap();
        assert_eq!(db.post.count().execute().unwrap(), 0, "{gives_first}");
    }
}

/// Another query has returned the blog that the context has added. What that gets then may not be all.
#[test]
fn an_added_row_is_another_one_after_a_query() {
    let db = open();
    let mut rust = blog("Rust", Vec::new());
    let added = db.blog.add(&rust);
    db.save_changes().unwrap();
    added.assign_key(&mut rust);
    let mut other = find(&db);
    db.source().lock().execute_batch("INSERT INTO posts (blog_id, title, version) VALUES (11, 'First', 1)").unwrap();
    other.posts = db.post.to_list().unwrap();
    for _ in 0..2 {
        db.blog.update(&other);
        db.save_changes().unwrap();
        other.posts.clear();
    }
    assert_eq!((rust.id, db.post.count().execute().unwrap()), (11, 1));
}

/// A comment is taken out of the list that the query has returned, beside another list that the program has made
/// anew. The latter may be one for the copy without lists, and the former is surely not.
#[test]
fn each_list_is_known_by_itself() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("One"), comment("Two")], ..tagged("First", &["rust", "sql"]) }])]);
    let other = db.post.find(31).execute().unwrap().unwrap();
    let mut first = query!(db.post.include(|p| p.comments).include(|p| p.tags)).single().execute().unwrap();
    let (comments, tags) = (db.comment.to_list().unwrap(), db.post_tag.to_list().unwrap());
    first.tags = first.tags[..1].to_vec();
    first.comments.remove(0);
    db.post.update(&first);
    db.save_changes().unwrap();
    assert_eq!((other.id, comments.len(), tags.len()), (31, 2, 2));
    assert_eq!((db.comment.count().execute().unwrap(), db.post_tag.count().execute().unwrap()), (1, 2));
}

/// Two queries have loaded some of the names each, and the program makes a new list for the one with more of
/// them. Nothing in that tells which one it is, so that only what both had is taken out.
#[test]
fn a_new_list_takes_out_what_every_copy_had() {
    let db = open_with_names(&["One", "Two", "Three", "Four"]);
    let few = query!(db.tag.include(|t| t.names.where_(|n| n.text == "One" || n.text == "Two"))).single().execute().unwrap();
    let mut rust = query!(db.tag.include(|t| t.names.where_(|n| n.text != "Two"))).single().execute().unwrap();
    rust.names = vec![TagName { text: "New".into(), ..TagName::default() }];
    db.tag.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((few.names.len(), names(&db)), (2, texts(&["Two", "Three", "Four", "New"])));
}

/// The context has added the post without comments. The program changes it, or reloads it after another one has.
#[test]
fn an_added_row_keeps_its_lists() {
    for reloads in [false, true] {
        let db = open_with(&[blog("Rust", Vec::new())]);
        let mut first = Post { blog_id: 11, ..post("First") };
        let added = db.post.add(&first);
        db.save_changes().unwrap();
        added.assign_key(&mut first);
        if reloads {
            db.source().lock().execute_batch("UPDATE posts SET title = 'Changed', version = version + 1").unwrap();
            assert!(db.post.reload(&mut first).unwrap());
        } else {
            first.title = "Changed".into();
            let updated = db.post.update(&first);
            db.save_changes().unwrap();
            first.version = updated.row_version().unwrap();
        }
        first.comments.push(comment("New"));
        for expected in [1, 0] {
            let updated = db.post.update(&first);
            db.save_changes().unwrap();
            updated.assign_key(&mut first);
            assert_eq!(db.comment.count().execute().unwrap(), expected, "{reloads}");
            first.comments.clear();
        }
    }
}

/// The program shows one copy of the blog and changes others, back to what the first one has.
#[test]
fn a_value_is_set_back_though_another_copy_has_it() {
    let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", vec![post("First"), post("Second")]) }]);
    let shown = load(&db, "Rust");
    for (is_back, title) in [(false, "Changed"), (true, "First"), (false, "Changed"), (true, "First")] {
        let mut rust = load(&db, "Rust");
        rust.posts[0].title = title.into();
        rust.owner.as_mut().unwrap().name = if is_back { "Ann" } else { "Anna" }.into();
        assert_eq!(update_and_save(&db, &mut rust), 2, "{title}");
    }
    assert_eq!(load(&db, "Rust").posts[0].title, shown.posts[0].title);
}

/// A post gets another author by its foreign key, and in another copy of the blog the first one again by the
/// navigation. That is as the first copy is, but in the list that the second query has returned, which may have
/// one more post by then.
#[test]
fn an_author_is_set_back_beside_new_posts() {
    for (count, new) in (1..=5).flat_map(|count| [(count, 0), (count, 1)]) {
        let db = open();
        db.author.add_range(&["Ann", "Bob"].map(author));
        let posts = (0..count).map(|number| Post { author_id: Some(21), ..post(&format!("Post {number}")) });
        db.blog.add(&blog("Rust", posts.collect()));
        db.save_changes().unwrap();
        db.source().discard_changes();
        let load = || query!(db.blog.include(|b| b.posts).then_include(|p| p.author)).single().execute().unwrap();
        let mut first = load();
        first.posts[0].author_id = Some(22);
        assert_eq!(update_and_save(&db, &mut first), 1);
        let mut rust = load();
        rust.posts[0].author = db.author.find(21).execute().unwrap();
        rust.posts.extend((0..new).map(|number| post(&format!("New {number}"))));
        assert_eq!(update_and_save(&db, &mut rust), 1 + new, "{count}, {new}");
        assert_eq!(saved(&db).1[0], "Post 0 in Rust by Ann", "{count}, {new}");
    }
}

/// Another post came between two queries, and the program takes out of the later blog what only that has. A
/// copy of the list is as that of the first blog was, so that nothing tells which one it is.
#[test]
fn what_only_the_later_copy_has_is_deleted() {
    type Change = fn(&mut Blog);
    let changes: [(&str, bool, Change); 6] = [
        ("in place", true, |rust| rust.posts.retain(|post| post.title != "Third")),
        ("collected in place", true, |rust| rust.posts = std::mem::take(&mut rust.posts).into_iter().filter(|post| post.title != "Third").collect()),
        ("in place, with another title", true, |rust| {
            rust.posts.retain(|post| post.title != "Third");
            rust.posts[0].title = "Changed".into();
        }),
        ("in place, with a new one", true, |rust| {
            rust.posts.retain(|post| post.title != "Third");
            rust.posts.push(post("New"));
        }),
        ("all of them", true, |rust| rust.posts.clear()),
        ("another list", false, |rust| rust.posts = rust.posts.iter().filter(|post| post.title != "Third").cloned().collect()),
    ];
    for (name, is_deleted, change) in changes {
        for (gives_first, gives_then) in [(false, false), (false, true), (true, false), (true, true)] {
            let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
            let first = loaded(&db, "Rust");
            if gives_first {
                db.blog.update(&first);
            }
            db.post.add(&Post { blog_id: 11, ..post("Third") });
            db.save_changes().unwrap();
            let mut later = loaded(&db, "Rust");
            if gives_then {
                db.blog.update(&first);
            }
            change(&mut later);
            for _ in 0..2 {
                update_and_save(&db, &mut later);
                let has_third = saved(&db).1.iter().any(|post| post.starts_with("Third"));
                assert_eq!(has_third, !is_deleted, "{name}, {gives_first}, {gives_then}");
            }
        }
    }
}
