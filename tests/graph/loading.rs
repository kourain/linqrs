//! Navigations that are loaded into an entity that the program has already, as `Load()` of a `CollectionEntry` and
//! of a `ReferenceEntry` does. What the tests expect is what Entity Framework Core 10 does, unless they say
//! otherwise.

use std::cell::Cell;

use linqrs::query::{EntityValues, Executor, Lookup, Snapshot, SqlQuery};

use super::changes::{comment, stored, update_and_save};
use super::*;

const POST: &str = r#"DELETE FROM "posts" WHERE "id" = ? AND "version" = ?"#;
const NEW_POST: &str = r#"INSERT INTO "posts" ("blog_id", "author_id", "title", "version") VALUES (?, ?, ?, ?) RETURNING "id""#;
const COMMENT: &str = r#"DELETE FROM "comments" WHERE "id" = ?"#;

fn queued(db: &Db<Blocking>) -> Vec<String> {
    db.source().pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect()
}

/// The blogs `Rust` with three posts, of which Ann wrote the first, and `Zig` with one, in a context that knows
/// nothing of them.
fn open_with_posts() -> Db<Blocking> {
    let db = open();
    db.author.add_range(&["Ann", "Bob"].map(author));
    let one = Post { author_id: Some(21), comments: ["Good", "Bad"].map(comment).to_vec(), ..tagged("One", &["rust"]) };
    let rust = Blog { header: Some(Header { text: "Welcome".into(), ..Header::default() }), ..blog("Rust", vec![one, post("Two"), post("Three")]) };
    db.blog.add_range(&[rust, blog("Zig", vec![post("Four")])]);
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

/// The blog without what it holds, as a query returns it, or a clone of it.
fn alone(db: &Db<Blocking>, name: &str) -> Blog {
    let blog = query!(db.blog.where_(|b| b.name == name)).single().execute().unwrap();
    if CLONES { blog.clone() } else { blog }
}

fn alone_post(db: &Db<Blocking>, title: &str) -> Post {
    let post = query!(db.post.where_(|p| p.title == title)).single().execute().unwrap();
    if CLONES { post.clone() } else { post }
}

fn titles(blog: &Blog) -> Vec<&str> {
    blog.posts.iter().map(|post| post.title.as_str()).collect()
}

/// The titles of all posts in the database.
fn all_titles(db: &Db<Blocking>) -> Vec<String> {
    query!(db.post.order_by(|p| p.id).select(|p| p.title)).to_list().unwrap()
}

/// What another program writes.
fn execute(db: &Db<Blocking>, sql: &str) {
    db.source().execute_non_query(&SqlQuery { sql: sql.into(), params: Vec::new() }).unwrap();
}

/// A context that counts its queries.
#[derive(Clone)]
struct Counted {
    source: Blocking,
    queries: Rc<Cell<usize>>,
}

impl DataSource for Counted {
    type Target = Self;

    fn target(&self) -> &Self {
        self
    }

    fn track(&self, snapshots: Vec<Snapshot>) {
        self.source.track(snapshots);
    }

    fn look_up<E: EntityValues>(&self, entity: &E, position: usize, is_whole: bool) -> Lookup {
        self.source.look_up(entity, position, is_whole)
    }

    fn leaving<T: EntityValues>(&self, rows: &[Vec<Value>], columns: &[usize]) -> Vec<bool> {
        self.source.leaving::<T>(rows, columns)
    }

    fn track_loaded<E: EntityValues>(&self, entity: &E, lookup: Lookup) {
        self.source.track_loaded(entity, lookup);
    }
}

impl Executor for Counted {
    type Dialect = Sqlite;

    fn dialect(&self) -> &Sqlite {
        &Sqlite
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.queries.set(self.queries.get() + 1);
        self.source.fetch(query)
    }

    fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
        self.source.execute_non_query(query)
    }
}

/// The same context, and how many queries `run` runs on it.
fn count<T>(db: &Db<Blocking>, run: impl FnOnce(&Db<Counted>) -> T) -> usize {
    let source = Counted { source: db.source().clone(), queries: Rc::default() };
    run(&Db::new(source.clone()));
    source.queries.get()
}

// Lists

#[test]
fn a_list_comes_into_a_blog_that_is_there() {
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    assert!(!db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded());
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    assert!(db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded());
    assert_eq!(rust, query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Rust")).as_no_tracking().single().execute().unwrap());
    db.blog.update(&rust);
    assert!(!db.source().has_changes(), "nothing has changed");
    // The context knows it as one of an include.
    rust.posts[0].title = "Changed".into();
    rust.posts.remove(1);
    rust.posts.push(post("New"));
    let updated = db.blog.update(&rust);
    assert_eq!(queued(&db), [r#"UPDATE "posts" SET "title" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#, NEW_POST, POST]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust);
    assert_eq!(all_titles(&db), ["Changed", "Three", "Four", "New"]);
    assert_eq!(update_and_save(&db, &mut rust), 0);
    // One without posts is loaded, too.
    let mut empty = blog("Empty", Vec::new());
    db.blog.add(&empty);
    db.save_changes().unwrap();
    db.source().discard_changes();
    empty = alone(&db, "Empty");
    db.blog.entry(&mut empty).collection(|b| b.posts).load().unwrap();
    assert!(empty.posts.is_empty() && db.blog.entry(&mut empty).collection(|b| b.posts).is_loaded());
}

#[tokio::test]
async fn a_list_comes_into_a_blog_that_is_there_async() {
    let db = open_async().await;
    db.blog.add(&blog("Rust", vec![post("One"), post("Two"), post("Three")]));
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    let mut rust = db.blog.find_async(11).await.unwrap().unwrap();
    query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title != "Two"))).load_async().await.unwrap();
    assert_eq!(titles(&rust), ["One", "Three"]);
    assert!(!db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded());
    rust.posts.remove(0);
    db.blog.entry(&mut rust).collection(|b| b.posts).load_async().await.unwrap();
    assert_eq!(titles(&rust), ["Three", "Two"]);
    db.blog.update(&rust);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    assert_eq!(db.blog.entry(&mut rust).collection(|b| b.posts).query().count_async().await.unwrap(), 2);
    // It can go to another task, with the blog.
    let blogs = db.blog.clone();
    let task = tokio::spawn(async move {
        rust.posts = Vec::new();
        blogs.entry(&mut rust).collection(|b| b.posts).load_async().await.map(|()| rust)
    });
    assert_eq!(titles(&task.await.unwrap().unwrap()), ["Two", "Three"]);
}

/// Cancelled at any place where it waits, a load changes neither the blog nor what the context knows.
#[tokio::test]
async fn a_cancelled_load_changes_nothing() {
    let db = open_async().await;
    db.blog.add(&blog("Rust", vec![post("One"), post("Two")]));
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    at_every_wait(async |polls| {
        let mut rust = db.blog.find_async(11).await.unwrap().unwrap();
        rust.posts.push(post("New"));
        let ended = cancel_after(polls, db.blog.entry(&mut rust).collection(|b| b.posts).load_async()).await;
        assert_eq!(titles(&rust), if ended { &["New", "One", "Two"][..] } else { &["New"] });
        assert_eq!(db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded(), ended);
        db.source().discard_changes();
        ended
    })
    .await;
}

/// `Load()` does nothing when `IsLoaded` is set, which an `Include` does, also a filtered one, but no
/// `Query().Where(...).Load()`.
#[test]
fn what_is_loaded_is_not_loaded_again() {
    let db = open_with_posts();
    let posts = |rust: &mut Blog| count(&db, |db| db.blog.entry(rust).collection(|b| b.posts).load().unwrap());
    let mut rust = alone(&db, "Rust");
    assert_eq!((posts(&mut rust), posts(&mut rust)), (1, 0));
    assert_eq!(count(&db, |db| db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded()), 0);
    // Whatever the program does with it, also when it grows beyond its room.
    rust.posts.extend((0..40).map(|number| post(&format!("New {number}"))));
    assert_eq!(posts(&mut rust), 0);
    assert_eq!(update_and_save(&db, &mut rust), 40);
    rust.posts.remove(0);
    assert_eq!((posts(&mut rust), update_and_save(&db, &mut rust), posts(&mut rust)), (0, 1, 0));
    // Without memory, a list is as before it was loaded.
    rust.posts = Vec::new();
    assert_eq!((posts(&mut rust), rust.posts.len(), posts(&mut rust)), (1, 42, 0));
    rust.posts.clear();
    assert_eq!((posts(&mut rust), update_and_save(&db, &mut rust), posts(&mut rust)), (0, 42, 0));
    // The same when there was nothing to load.
    rust.posts = Vec::new();
    assert_eq!((posts(&mut rust), rust.posts.len(), posts(&mut rust)), (1, 0, 0));
    execute(&db, "INSERT INTO posts (blog_id, title, version) VALUES (11, 'Late', 1)");
    assert_eq!(posts(&mut rust), 0);
    rust.posts = Vec::new();
    db.blog.entry(&mut rust).reference(|b| b.header).load().unwrap();
    assert_eq!((posts(&mut rust), titles(&rust)), (1, vec!["Late"]));

    for (title, updated) in [("", false), ("", true), ("Two", false), ("Two", true)] {
        let db = open_with_posts();
        // What a load leaves out of a list without memory is not taken out.
        let mut rust = alone(&db, "Rust");
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        if updated {
            db.blog.update(&rust);
        }
        rust.posts = Vec::new();
        query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title == title))).load().unwrap();
        assert_eq!((update_and_save(&db, &mut rust), rust.posts.len()), (0, usize::from(!title.is_empty())));

        let mut rust = query!(db.blog.include(|b| b.posts.where_(|p| p.title != title)).where_(|b| b.name == "Rust")).single().execute().unwrap();
        assert_eq!(count(&db, |db| db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap()), 0);
        // The others are loaded separately.
        assert_eq!(count(&db, |db| query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title == title))).load().unwrap()), 1);
        assert_eq!(rust.posts.len(), 3);
    }
    let mut rust = alone(&db, "Zig");
    let filtered = |zig: &mut Blog| count(&db, |db| query!(db.blog.entry(zig).collection(|b| b.posts.order_by(|p| p.id).take(1))).load().unwrap());
    assert_eq!((filtered(&mut rust), filtered(&mut rust), rust.posts.len()), (1, 1, 1));
    assert_eq!((posts(&mut rust), filtered(&mut rust), posts(&mut rust), rust.posts.len()), (1, 1, 0, 1));

    // One that is there needs none, unless its key says something else.
    let author = |post: &mut Post| count(&db, |db| db.post.entry(post).reference(|p| p.author).load().unwrap());
    let mut four = alone_post(&db, "Four");
    assert!(db.post.entry(&mut four).reference(|p| p.author).is_loaded(), "without a key, there is nothing to look up");
    assert_eq!((author(&mut four), four.author.is_none()), (0, true));
    four.author_id = Some(21);
    assert_eq!((author(&mut four), author(&mut four)), (1, 0));
    four.author = None;
    assert_eq!((author(&mut four), four.author.as_ref().unwrap().name.as_str()), (1, "Ann"));
}

/// The entities that a list has stay as the program has them, and the others come after them.
#[test]
fn what_is_in_a_list_stays_there() {
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    let one = Post { title: "Changed".into(), ..alone_post(&db, "One") };
    rust.posts = vec![post("New"), one];
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    assert_eq!(titles(&rust), ["New", "Changed", "Two", "Three"]);
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(all_titles(&db), ["Changed", "Two", "Three", "Four", "New"]);

    // The row says that the post is in the list, so taking that out deletes it, though the program has put it there.
    for updated in [false, true] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        rust.posts.push(alone_post(&db, "One"));
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        if updated {
            db.blog.update(&rust);
            assert!(!db.source().has_changes());
        }
        rust.posts.remove(0);
        db.blog.update(&rust);
        assert_eq!(queued(&db), [POST]);
        assert_eq!((db.save_changes().unwrap(), all_titles(&db)), (1, texts(&["Two", "Three", "Four"])));
    }

    // A new one with the key of a row is that.
    let db = open_with_posts();
    let mut one = alone_post(&db, "One");
    one.tags.push(PostTag { post_id: one.id, tag_name: "rust".into(), rank: 9, tag: None });
    db.post.entry(&mut one).collection(|p| p.tags).load().unwrap();
    assert_eq!(one.tags.iter().map(|tag| tag.rank).collect::<Vec<_>>(), [9]);
    // Two entities without a key can be alike.
    let mut zig = alone(&db, "Zig");
    db.visit.add_range(&["/", "/", "/new"].map(|page| Visit { blog_id: zig.id, page: page.into() }));
    db.save_changes().unwrap();
    zig.visits.push(Visit { blog_id: zig.id, page: "/".into() });
    for _ in 0..2 {
        db.blog.entry(&mut zig).collection(|b| b.visits).load().unwrap();
        assert_eq!(zig.visits.iter().map(|visit| visit.page.as_str()).collect::<Vec<_>>(), ["/", "/", "/new"]);
        assert_eq!(update_and_save(&db, &mut zig), 0);
        // Another query finds both of them.
        query!(db.blog.entry(&mut zig).collection(|b| b.visits.where_(|v| v.page == "/"))).load().unwrap();
        assert_eq!(zig.visits.len(), 3);
    }
}

/// What the program has taken out of a list that was loaded is gone for it, before and after `update` tells the
/// context, until a list without memory starts anew.
#[test]
fn what_was_taken_out_does_not_come_back() {
    for when in ["never", "before", "saved"] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title != "Two"))).load().unwrap();
        assert_eq!(titles(&rust), ["One", "Three"]);
        rust.posts.remove(0);
        if when != "never" {
            db.blog.update(&rust);
        }
        if when == "saved" {
            db.save_changes().unwrap();
        }
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        assert_eq!(titles(&rust), ["Three", "Two"], "{when}");
        db.blog.update(&rust);
        db.save_changes().unwrap();
        assert_eq!(all_titles(&db), ["Two", "Three", "Four"], "{when}");
        assert_eq!(update_and_save(&db, &mut rust), 0, "{when}");
    }
    // The lists of a blog that the context added are whole, too.
    let db = open();
    let mut rust = blog("Rust", ["One", "Two"].map(post).to_vec());
    let added = db.blog.add(&rust);
    db.save_changes().unwrap();
    added.assign_key(&mut rust);
    execute(&db, "INSERT INTO posts (blog_id, title, version) VALUES (11, 'Three', 1)");
    rust.posts.remove(0);
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    assert_eq!(titles(&rust), ["Two", "Three"]);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(all_titles(&db), ["Two", "Three"]);
    // Nothing was deleted, so it is there again.
    rust.posts.remove(0);
    rust.posts = Vec::new();
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    assert_eq!(titles(&rust), ["Two", "Three"]);
    assert_eq!(update_and_save(&db, &mut rust), 0);
}

// One related entity

/// What has changed counts, as for `update`: the entity that is there, or the foreign key alone.
#[test]
fn a_reference_follows_its_foreign_key() {
    type Change = fn(&mut Post, Author);
    let cases: [(&str, Change, &str, usize); 9] = [
        ("nothing", |_, _| {}, "Ann", 0),
        ("the foreign key", |post, _| post.author_id = Some(22), "Bob", 1),
        ("the foreign key, to none", |post, _| post.author_id = None, "-", 0),
        ("the foreign key, to one that is not there", |post, _| post.author_id = Some(99), "-", 1),
        ("the author", |post, bob| post.author = Some(bob), "Bob", 0),
        ("the author, to a new one", |post, _| post.author = Some(author("Eve")), "Eve", 0),
        ("both", |post, bob| (post.author_id, post.author) = (Some(99), Some(bob)), "Bob", 0),
        ("the author, to none", |post, _| post.author = None, "Ann", 1),
        ("both, to none", |post, _| (post.author_id, post.author) = (None, None), "-", 0),
    ];
    let name = |post: &Post| post.author.as_ref().map_or("-".to_owned(), |author| author.name.clone());
    for (change, apply, expected, queries) in cases {
        for is_nested in [false, true] {
            let db = open_with_posts();
            let mut rust = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).where_(|b| b.name == "Rust")).single().execute().unwrap();
            if CLONES {
                rust = rust.clone();
            }
            let mut one = alone_post(&db, "One");
            db.post.entry(&mut one).reference(|p| p.author).load().unwrap();
            let post = if is_nested { &mut rust.posts[0] } else { &mut one };
            assert_eq!(name(post), "Ann");
            apply(post, db.author.find(22).execute().unwrap().unwrap());
            let run = count(&db, |db| db.post.entry(&mut *post).reference(|p| p.author).load().unwrap());
            assert_eq!((name(post), run), (expected.to_owned(), queries), "{change}, {is_nested}");
            if change.contains("not there") {
                continue;
            }
            if is_nested {
                db.blog.update(&rust);
            } else {
                db.post.update(&one);
            }
            db.save_changes().unwrap();
            assert_eq!(saved(&db).1[0], format!("One in Rust by {expected}"), "{change}, {is_nested}");
        }
    }
}

/// What `load` has put there is no change of the program, also in an entity that is new and has no key yet, so that
/// its foreign key counts later.
#[test]
fn a_foreign_key_counts_after_a_load_into_a_new_entity() {
    for (saved_before, by_blog) in [(false, false), (false, true), (true, false), (true, true)] {
        for other in [Some(22), None] {
            let db = open_with_posts();
            let mut zig = alone(&db, "Zig");
            zig.posts = vec![Post { author_id: Some(21), blog_id: 12, ..post("New") }];
            let update = |blog: &mut Blog| {
                if by_blog {
                    return update_and_save(&db, blog);
                }
                let new = &mut blog.posts[0];
                if new.id > 0 {
                    return update_and_save_post(&db, new);
                }
                let added = db.post.add(new);
                let written = db.save_changes().unwrap();
                added.assign_key(new);
                written
            };
            let load = |blog: &mut Blog| db.post.entry(&mut blog.posts[0]).reference(|p| p.author).load().unwrap();
            if saved_before {
                // The entity has its key after the save, and the context does not know what it got before.
                if by_blog {
                    db.blog.update(&zig);
                    load(&mut zig);
                } else {
                    load(&mut zig);
                }
                assert_eq!(update(&mut zig), 1);
            } else if by_blog {
                db.blog.update(&zig);
                load(&mut zig);
            } else {
                zig.posts[0].id = db.post.add(&zig.posts[0]).temporary_key();
                load(&mut zig);
            }
            assert_eq!(zig.posts[0].author.as_ref().unwrap().name, "Ann");
            zig.posts[0].author_id = other;
            assert_eq!(update(&mut zig), 1, "{saved_before}, {by_blog}, {other:?}");
            let expected = if other.is_some() { "New in Zig by Bob" } else { "New in Zig by -" };
            assert_eq!(saved(&db).1[4], expected, "{saved_before}, {by_blog}, {other:?}");
        }
    }
    // Another value for the new post has the author beside an empty foreign key, though the one before had that key.
    let db = open_with_posts();
    let mut zig = alone(&db, "Zig");
    zig.posts = vec![Post { author_id: Some(22), ..post("New") }];
    db.blog.update(&zig);
    zig.posts = vec![Post { author: db.author.find(22).execute().unwrap(), ..post("Newer") }];
    assert_eq!(update_and_save(&db, &mut zig), 1);
    assert_eq!((saved(&db).1[4].as_str(), zig.posts[0].author_id), ("Newer in Zig by Bob", Some(22)));
    // The same for a post that got its author from a query. One that the context does not know is another one.
    for (is_tracked, expected) in [(true, "One in Rust by Bob"), (false, "One in Rust by Ann")] {
        let db = open_with_posts();
        let mut one = alone_post(&db, "One");
        let ann = query!(db.author.where_(|a| a.name == "Ann"));
        one.author = Some(if is_tracked { ann } else { ann.as_no_tracking() }.single().execute().unwrap());
        one.author_id = Some(22);
        assert_eq!((update_and_save_post(&db, &mut one), saved(&db).1[0].as_str()), (usize::from(is_tracked), expected));
    }
}

/// A field without `Option` always holds an entity. It follows a foreign key that has changed, and one that only
/// fills the field gives way to the right one.
#[test]
fn a_reference_without_option_follows_its_foreign_key() {
    let db = open_with_posts();
    let mut good = query!(db.comment.where_(|c| c.text == "Good")).single().execute().unwrap();
    let writer = |comment: &mut Comment| count(&db, |db| db.comment.entry(comment).reference(|c| c.writer).load().unwrap());
    assert_eq!((writer(&mut good), good.writer.name.as_str()), (0, "Writer of Good"));
    good.writer_id = 22;
    assert_eq!((writer(&mut good), good.writer.name.as_str()), (1, "Bob"));
    good.writer.name = "Changed".into();
    db.comment.update(&good);
    assert_eq!(db.save_changes().unwrap(), 2);
    let changed = query!(db.comment.where_(|c| c.id == good.id)).as_no_tracking().single().execute().unwrap();
    assert_eq!((changed.writer_id, changed.writer.name.as_str()), (22, "Changed"));

    let mut new = Comment { post_id: 31, writer_id: 21, text: "New".into(), ..Comment::default() };
    assert_eq!((writer(&mut new), new.writer.name.as_str()), (1, "Ann"));
    db.comment.add(&new);
    assert_eq!(db.save_changes().unwrap(), 1, "the writer is there");

    // Nothing can take the place of the writer.
    let before = Comment { writer_id: 99, ..changed };
    let mut lost = before.clone();
    assert!(matches!(db.comment.entry(&mut lost).reference(|c| c.writer).load(), Err(QueryError::NoElements)));
    assert_eq!(lost, before);
}

/// The foreign key of a header is on its side.
#[test]
fn a_reference_can_have_the_foreign_key() {
    let db = open_with_posts();
    let header = |blog: &mut Blog| count(&db, |db| db.blog.entry(blog).reference(|b| b.header).load().unwrap());
    let mut rust = alone(&db, "Rust");
    assert_eq!((header(&mut rust), header(&mut rust), rust.header.as_ref().unwrap().text.as_str()), (1, 0, "Welcome"));
    // Another one in its place deletes it, as when a query included it.
    rust.header = Some(Header { text: "New".into(), ..Header::default() });
    assert_eq!((header(&mut rust), rust.header.as_ref().unwrap().text.as_str()), (0, "New"));
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(query!(db.header.select(|h| h.text)).to_list().unwrap(), ["New"]);
    // A blog without one is looked up each time, since nobody can see that it has none.
    let mut zig = alone(&db, "Zig");
    assert_eq!((header(&mut zig), zig.header.is_none(), header(&mut zig)), (1, true, 1));
    // In a box.
    let mut new = rust.header.take().unwrap();
    db.header.entry(&mut new).reference(|h| h.blog).load().unwrap();
    assert_eq!(new.blog.unwrap().name, "Rust");
}

// Entities that the context does not track, and new ones

/// What an untracked entity gets is not tracked either.
#[test]
fn an_untracked_entity_gets_untracked_ones() {
    let db = open_with_posts();
    let mut rust = query!(db.blog.where_(|b| b.name == "Rust")).as_no_tracking().single().execute().unwrap();
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    db.post.entries(&mut rust.posts).reference(|p| p.author).load().unwrap();
    assert_eq!((titles(&rust), db.source().tracked_count()), (vec!["One", "Two", "Three"], 0));
    assert_eq!(rust.posts[0].author.as_ref().unwrap().name, "Ann");
    assert!(!db.blog.entry(&mut rust).collection(|b| b.posts).is_loaded(), "nobody knows that");
    // Nothing comes twice, unlike in Entity Framework.
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    assert_eq!(rust.posts.len(), 3);
    let mut made = Blog { id: 11, ..blog("Mine", vec![Post { id: 32, ..post("Mine") }, post("New")]) };
    db.blog.entry(&mut made).collection(|b| b.posts).load().unwrap();
    assert_eq!(titles(&made), ["Mine", "New", "One", "Three"]);
    // The foreign key counts when it is set.
    let by = |author_id: Option<i32>, author: Option<Author>| {
        let mut post = Post { id: 31, author_id, author, ..post("One") };
        db.post.entry(&mut post).reference(|p| p.author).load().unwrap();
        post.author.map(|author| author.name)
    };
    let ann = || Some(Author { id: 21, ..author("Mine") });
    assert_eq!((by(Some(22), None), by(Some(22), ann()), by(Some(21), ann())), (Some("Bob".into()), Some("Bob".into()), Some("Mine".into())));
    assert_eq!((by(None, ann()), by(Some(99), ann()), by(Some(22), Some(author("Eve")))), (Some("Mine".into()), None, Some("Eve".into())));

    // A table that is not tracked leaves alone what the context knows.
    let mut zig = alone(&db, "Zig");
    let tracked = db.source().tracked_count();
    db.blog.as_no_tracking().entry(&mut zig).collection(|b| b.posts).load().unwrap();
    assert_eq!((titles(&zig), db.source().tracked_count()), (vec!["Four"], tracked));
    assert!(!db.blog.entry(&mut zig).collection(|b| b.posts).is_loaded());
    // Nor does it ask the context.
    db.blog.entry(&mut zig).collection(|b| b.posts).load().unwrap();
    execute(&db, "INSERT INTO posts (blog_id, title, version) VALUES (12, 'Late', 1)");
    assert!(db.blog.entry(&mut zig).collection(|b| b.posts).is_loaded());
    assert!(!db.blog.as_no_tracking().entry(&mut zig).collection(|b| b.posts).is_loaded());
    db.blog.as_no_tracking().entry(&mut zig).collection(|b| b.posts).load().unwrap();
    assert_eq!(titles(&zig), ["Four", "Late"]);
}

/// Nothing refers to a new entity, but that can refer to others, which are tracked. So `add` does not add them
/// again, as Entity Framework does when the new entity is not tracked yet.
#[test]
fn a_new_entity_gets_those_to_which_it_refers() {
    let db = open_with_posts();
    let mut new = Post { blog_id: 11, author_id: Some(21), comments: vec![comment("New")], ..post("New") };
    assert_eq!(count(&db, |db| db.post.entry(&mut new).collection(|p| p.comments).load().unwrap()), 0);
    db.post.entry(&mut new).reference(|p| p.author).load().unwrap();
    assert_eq!((new.author.as_ref().unwrap().name.as_str(), new.comments.len()), ("Ann", 1));
    new.author.as_mut().unwrap().name = "Changed".into();
    let added = db.post.add(&new);
    // It has a temporary key while it waits.
    new.id = added.temporary_key();
    let find = |post: &mut Post| count(&db, |db| (db.post.entry(&mut *post).collection(|p| p.comments).load().unwrap(), db.post.entry(post).reference(|p| p.blog).load().unwrap()));
    assert_eq!((find(&mut new), new.blog.as_ref().unwrap().name.as_str(), new.comments.len()), (1, "Rust", 1));
    new.title = "Newer".into();
    let added = db.post.add(&new);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert!(added.assign_key(&mut new));
    assert_eq!((all_titles(&db).pop().unwrap(), db.author.find(21).execute().unwrap().unwrap().name), ("Newer".into(), "Ann".into()));
    // Now it has a row, to which others can refer.
    assert_eq!(count(&db, |db| db.post.entry(&mut new).collection(|p| p.comments).load().unwrap()), 1);
    assert_eq!((new.comments.len(), update_and_save_post(&db, &mut new)), (1, 0));
    // The program chooses the key of this one, and that of the tag.
    let mut tagged = PostTag { post_id: 32, tag_name: "rust".into(), rank: 2, tag: None };
    db.post_tag.entry(&mut tagged).reference(|t| t.tag).load().unwrap();
    assert_eq!(tagged.tag.as_ref().unwrap().color, "red");
    db.post_tag.add(&tagged);
    assert_eq!(db.save_changes().unwrap(), 1, "the tag is there");
}

/// A new entity that the program takes out of the list again is not added, whatever has come into the list in between.
#[test]
fn a_new_entity_that_is_taken_out_is_not_added() {
    for (loaded_first, loads_again) in [(false, false), (false, true), (true, false), (true, true)] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        if loaded_first {
            query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title == "Two"))).load().unwrap();
        }
        rust.posts.extend(["New", "Newer"].map(post));
        db.blog.update(&rust);
        assert_eq!(queued(&db).len(), 2);
        rust.posts.retain(|post| post.title != "New");
        if loads_again {
            db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        } else {
            db.blog.entry(&mut rust).reference(|b| b.header).load().unwrap();
        }
        assert_eq!(update_and_save(&db, &mut rust), 1, "{loaded_first}, {loads_again}");
        assert_eq!(all_titles(&db), ["One", "Two", "Three", "Four", "Newer"]);
    }
}

/// A new post waits in the list while the others come. Once it is saved, it can be taken out like them.
#[test]
fn a_new_entity_of_a_loaded_list_can_be_taken_out() {
    for updated_again in [false, true] {
        let db = open_with_posts();
        let mut zig = alone(&db, "Zig");
        zig.posts.push(post("New"));
        let mut updated = db.blog.update(&zig);
        db.blog.entry(&mut zig).collection(|b| b.posts).load().unwrap();
        if updated_again {
            updated = db.blog.update(&zig);
        }
        assert_eq!(db.save_changes().unwrap(), 1);
        assert!(updated.assign_key(&mut zig));
        assert_eq!(titles(&zig), ["New", "Four"]);
        zig.posts.remove(0);
        assert_eq!(update_and_save(&db, &mut zig), 1, "{updated_again}");
        assert_eq!(all_titles(&db), ["One", "Two", "Three", "Four"]);
    }
}

/// What comes with a load counts for the rows as what a query returns, also when a change of one waits.
#[test]
fn a_waiting_change_starts_from_what_a_load_returns() {
    for loads in [false, true] {
        let db = open_with_posts();
        let rust = Blog { name: "Changed".into(), ..alone(&db, "Rust") };
        let mut two = alone_post(&db, "Two");
        db.blog.update(&rust);
        execute(&db, "UPDATE blogs SET owner_id = 22 WHERE name = 'Rust'");
        if loads {
            db.post.entry(&mut two).reference(|p| p.blog).load().unwrap();
        } else {
            two = query!(db.post.include(|p| p.blog).where_(|p| p.title == "Two")).single().execute().unwrap();
        }
        assert_eq!(two.blog.as_ref().unwrap().owner_id, Some(22));
        // The program has it as it was before the other one has changed it.
        db.blog.update(&rust);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).0[0], "Changed of - in -", "{loads}");
    }
}

/// A load only adds to what is in the navigations. The columns are as they were for `update`, also when another copy
/// of the blog has changed them.
#[test]
fn a_load_tells_nothing_of_the_columns() {
    for changes in [false, true] {
        let names = [false, true].map(|loads| {
            let db = open_with_posts();
            let (mut rust, mut other) = (alone(&db, "Rust"), alone(&db, "Rust"));
            if loads {
                db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
            }
            other.name = "Newer".into();
            assert_eq!(update_and_save(&db, &mut other), 1);
            if changes {
                rust.name = "Mine".into();
            }
            update_and_save(&db, &mut rust);
            saved(&db).0
        });
        assert_eq!(names[0], names[1], "{changes}");
    }
}

fn update_and_save_post(db: &Db<Blocking>, post: &mut Post) -> usize {
    let updated = db.post.update(post);
    let written = db.save_changes().unwrap();
    updated.assign_key(post);
    written
}

// Entities in the graph of another one

/// The posts of a blog get their own lists one by one, or all at once, and `update` of the blog finds everything.
#[test]
fn the_entities_of_a_graph_get_more() {
    for at_once in [false, true] {
        for grows in [false, true] {
            let db = open_with_posts();
            let mut rust = alone(&db, "Rust");
            db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
            rust.posts[0].title = "Before".into();
            if at_once {
                db.post.entries(&mut rust.posts).collection(|p| p.comments).load().unwrap();
                db.post.entries(&mut rust.posts).reference(|p| p.author).load().unwrap();
                db.post.entries(&mut rust.posts).collection(|p| p.tags).load().unwrap();
            } else {
                for post in &mut rust.posts {
                    db.post.entry(post).collection(|p| p.comments).load().unwrap();
                    db.post.entry(post).reference(|p| p.author).load().unwrap();
                    db.post.entry(post).collection(|p| p.tags).load().unwrap();
                }
            }
            db.post_tag.entries(rust.posts.iter_mut().flat_map(|post| &mut post.tags)).reference(|t| t.tag).load().unwrap();
            let one = &mut rust.posts[0];
            assert_eq!((one.comments.len(), one.author.as_ref().unwrap().name.as_str(), one.tags[0].tag.as_ref().unwrap().color.as_str()), (2, "Ann", "red"));
            one.author.as_mut().unwrap().name = "Eva".into();
            one.comments.remove(0);
            one.comments[0].text = "Changed".into();
            one.tags[0].tag.as_mut().unwrap().color = "blue".into();
            rust.posts[1].comments.push(Comment { writer_id: 21, text: "New".into(), ..Comment::default() });
            if grows {
                // The posts move to other memory, their lists stay where they are.
                rust.posts.extend((0..40).map(|number| post(&format!("New {number}"))));
            }
            let updated = db.blog.update(&rust);
            // The title, the author, a comment, a tag, the new comment and the deleted one.
            assert_eq!(queued(&db).iter().filter(|sql| !sql.starts_with(NEW_POST)).count(), 6, "{at_once}, {grows}");
            assert_eq!(db.save_changes().unwrap(), if grows { 46 } else { 6 });
            updated.assign_key(&mut rust);
            let saved = stored(&db, "Rust");
            assert_eq!((saved.posts[0].title.as_str(), saved.posts[0].author.as_ref().unwrap().name.as_str(), saved.posts[0].tags[0].tag.as_ref().unwrap().color.as_str()), ("Before", "Eva", "blue"));
            assert_eq!(saved.posts[0].comments.iter().map(|comment| comment.text.as_str()).collect::<Vec<_>>(), ["Changed"]);
            assert_eq!(update_and_save(&db, &mut rust), 0, "{at_once}, {grows}");
            // The lists of the posts are whole from now on.
            rust.posts[0].comments.clear();
            db.blog.update(&rust);
            assert_eq!(queued(&db), [COMMENT], "{at_once}, {grows}");
        }
    }
}

/// The posts have something already when they get more: an author, or lists. Each list deletes what is taken out of
/// it, also in the place of another one when one of its entities is still there.
#[test]
fn the_entities_of_an_include_get_more() {
    type Load = fn(&Db<Blocking>, &mut Post);
    let author: Load = |db, post| db.post.entry(post).reference(|p| p.author).load().unwrap();
    let comments: Load = |db, post| db.post.entry(post).collection(|p| p.comments).load().unwrap();
    let tags: Load = |db, post| db.post.entry(post).collection(|p| p.tags).load().unwrap();
    let orders: [&[Load]; 6] = [&[author, comments, tags], &[comments, author, tags], &[tags, comments, author], &[comments, tags], &[comments], &[comments, comments, author]];
    for included in 0..4 {
        for (order, loads) in orders.into_iter().enumerate() {
            for made_anew in [false, true] {
                let case = format!("{included}, {order}, {made_anew}");
                let db = open_with_posts();
                let posts = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Rust"));
                let mut rust = match included {
                    0 => posts.single().execute().unwrap(),
                    1 => query!(posts.include(|b| b.posts).then_include(|p| p.author)).single().execute().unwrap(),
                    2 => query!(posts.include(|b| b.posts).then_include(|p| p.tags)).single().execute().unwrap(),
                    _ => query!(posts.include(|b| b.posts).then_include(|p| p.tags).include(|b| b.posts).then_include(|p| p.author)).single().execute().unwrap(),
                };
                if CLONES {
                    rust = rust.clone();
                }
                rust.posts[0].title = "Changed".into();
                loads.iter().for_each(|load| load(&db, &mut rust.posts[0]));
                let one = &mut rust.posts[0];
                assert_eq!(one.comments.len(), 2, "{case}");
                if made_anew {
                    one.comments = one.comments[1..].to_vec();
                } else {
                    one.comments.remove(0);
                }
                db.blog.update(&rust);
                assert_eq!(queued(&db).len(), 2, "{case}: {:?}", queued(&db));
                assert_eq!((queued(&db)[1].as_str(), db.save_changes().unwrap()), (COMMENT, 2), "{case}");
                assert_eq!(update_and_save(&db, &mut rust), 0, "{case}");
                if made_anew {
                    continue;
                }
                // The same on its own, and then in the blog again.
                let one = &mut rust.posts[0];
                one.comments.clear();
                one.title = "Once more".into();
                db.post.update(one);
                assert_eq!(db.save_changes().unwrap(), 2, "{case}");
                db.blog.update(&rust);
                assert_eq!(db.save_changes().unwrap(), 0, "{case}");
            }
        }
    }
}

/// A list that starts anew has its posts as they are by now, and each of them once.
#[test]
fn a_list_that_is_loaded_once_more_has_the_last_values() {
    for is_nested in [false, true] {
        let db = open_with_posts();
        execute(&db, "UPDATE blogs SET owner_id = 21 WHERE name = 'Rust'");
        let mut ann = db.author.find(21).execute().unwrap().unwrap();
        let mut rust = alone(&db, "Rust");
        for author_id in [22, 21, 22] {
            rust.posts = Vec::new();
            db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
            assert_eq!(rust.posts.len(), 3);
            if is_nested {
                // The same for the posts of the author, with the comments in them.
                ann.written = Vec::new();
                db.author.entry(&mut ann).collection(|a| a.written).load().unwrap();
                db.post.entries(&mut ann.written).collection(|p| p.comments).load().unwrap();
                assert_eq!(update_and_save_author(&db, &mut ann), 0, "{author_id}");
            }
            assert_eq!(update_and_save(&db, &mut rust), 0, "{author_id}");
            execute(&db, &format!("UPDATE posts SET author_id = {author_id}, version = version + 1 WHERE title = 'Two'"));
        }
        rust.posts.remove(1);
        rust.posts[0].title = "Changed".into();
        execute(&db, "UPDATE posts SET version = version - 1 WHERE title = 'Two'");
        assert_eq!(update_and_save(&db, &mut rust), 2);
        assert_eq!(all_titles(&db), ["Changed", "Three", "Four"]);
    }
    // No row version tells that this one is another one by now.
    let db = open();
    db.node.add(&node("a", vec![node("a1", vec![])]));
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut a = query!(db.node.where_(|n| n.name == "a")).single().execute().unwrap();
    for name in ["a1", "late", "later"] {
        execute(&db, &format!("UPDATE nodes SET name = '{name}' WHERE parent_id IS NOT NULL"));
        a.children = Vec::new();
        db.node.entry(&mut a).collection(|n| n.children).load().unwrap();
        assert_eq!((update_and_save_node(&db, &mut a), a.children[0].name.as_str()), (0, name));
    }
}

fn update_and_save_author(db: &Db<Blocking>, author: &mut Author) -> usize {
    let updated = db.author.update(author);
    let written = db.save_changes().unwrap();
    updated.assign_key(author);
    written
}

/// What a post gets after `update` has seen the blog comes on top of what that has seen.
#[test]
fn the_entities_of_a_graph_get_more_by_and_by() {
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    db.post.entry(&mut rust.posts[0]).collection(|p| p.tags).load().unwrap();
    db.blog.update(&rust);
    db.post_tag.entry(&mut rust.posts[0].tags[0]).reference(|t| t.tag).load().unwrap();
    db.blog.update(&rust);
    db.post.entry(&mut rust.posts[0]).reference(|p| p.author).load().unwrap();
    rust.posts[0].title = "Changed".into();
    rust.posts[0].author.as_mut().unwrap().name = "Eva".into();
    rust.posts[0].tags[0].tag.as_mut().unwrap().color = "blue".into();
    assert_eq!(update_and_save(&db, &mut rust), 3);
    let one = stored(&db, "Rust").posts.remove(0);
    assert_eq!((one.title.as_str(), one.author.unwrap().name.as_str(), one.tags[0].tag.as_ref().unwrap().color.as_str()), ("Changed", "Eva", "blue"));
}

/// The list that a post got stays its own after a save, also when one of the others in it gets more.
#[test]
fn a_list_of_an_entity_of_a_graph_stays_whole() {
    for (gets_tag, new_author, is_twice) in (0..8).map(|case| (case & 1 != 0, case & 2 != 0, case & 4 != 0)) {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        if is_twice {
            // The owner has another copy of the post, without lists.
            rust.owner_id = Some(21);
            db.blog.entry(&mut rust).reference(|b| b.owner).load().unwrap();
            db.author.entry(rust.owner.as_mut().unwrap()).collection(|a| a.written).load().unwrap();
        }
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        let one = &mut rust.posts[0];
        db.post.entry(one).collection(|p| p.comments).load().unwrap();
        db.post.entry(one).collection(|p| p.tags).load().unwrap();
        one.comments[0].text = "Changed".into();
        assert_eq!(update_and_save(&db, &mut rust), 1 + usize::from(is_twice));
        let one = &mut rust.posts[0];
        if gets_tag {
            db.post_tag.entry(&mut one.tags[0]).reference(|t| t.tag).load().unwrap();
        }
        if new_author {
            one.author = Some(author("Eve"));
        }
        one.tags.remove(0);
        db.blog.update(&rust);
        db.save_changes().unwrap();
        assert_eq!(db.post_tag.count().execute().unwrap(), 0, "{gets_tag}, {new_author}, {is_twice}");
    }
    // The post is saved on its own, and then has another place in the list.
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    let one = &mut rust.posts[0];
    db.post.entry(one).collection(|p| p.comments).load().unwrap();
    db.post.entry(one).collection(|p| p.tags).load().unwrap();
    one.comments.remove(0);
    assert_eq!(update_and_save_post(&db, one), 1);
    rust.posts.reverse();
    rust.posts[2].tags.clear();
    rust.posts[2].comments.clear();
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(update_and_save(&db, &mut rust), 0);
    // The blog has it with its comments, and then it changes on its own. A list that the program has made anew is that
    // of the blog, whatever the post was before it got the comments.
    for (is_alone, changes) in [(false, false), (false, true), (true, false), (true, true)] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        if is_alone {
            // The post comes from another query, and so does the comment that is left below.
            let one = query!(db.post.include(|p| p.author).where_(|p| p.title == "One")).single().execute().unwrap();
            rust.posts.extend([one, alone_post(&db, "Two"), alone_post(&db, "Three")]);
            assert_eq!(db.comment.to_list().unwrap().len(), 2);
        } else {
            db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        }
        db.post.entry(&mut rust.posts[0]).collection(|p| p.comments).load().unwrap();
        assert_eq!(update_and_save(&db, &mut rust), 0);
        if changes {
            rust.posts[0].title = "Changed".into();
            assert_eq!(update_and_save_post(&db, &mut rust.posts[0]), 1);
        }
        rust.posts.reverse();
        rust.posts[2].comments = rust.posts[2].comments[1..].to_vec();
        db.blog.update(&rust);
        assert_eq!(queued(&db), [COMMENT], "{is_alone}, {changes}");
    }
}

/// A post of a blog is older than what another copy of it has saved. It takes nothing back, also when it gets
/// more in between.
#[test]
fn an_older_entity_of_a_graph_takes_nothing_back() {
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    let mut one = alone_post(&db, "One");
    one.title = "Newer".into();
    assert_eq!(update_and_save_post(&db, &mut one), 1);
    db.post.entries(&mut rust.posts).reference(|p| p.author).load().unwrap();
    rust.name = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(all_titles(&db)[0], "Newer");
    rust.posts[0].author_id = Some(22);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1[0], "Newer in Changed by Bob");
    // A newer copy gets more, too. Each saves its own changes.
    let mut one = alone_post(&db, "Newer");
    db.post.entry(&mut one).collection(|p| p.comments).load().unwrap();
    db.post.entry(&mut rust.posts[0]).collection(|p| p.tags).load().unwrap();
    one.comments.remove(0);
    rust.posts[0].tags.clear();
    db.post.update(&one);
    db.blog.update(&rust);
    assert_eq!(queued(&db), [COMMENT, r#"DELETE FROM "post_tags" WHERE "post_id" = ? AND "tag_name" = ?"#]);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).1[0], "Newer in Changed by Bob");
}

fn node(name: &str, children: Vec<Node>) -> Node {
    Node { name: name.into(), children, ..Node::default() }
}

/// The nodes with their parents.
fn parents(db: &Db<Blocking>) -> Vec<String> {
    let rows = query!(db.node.order_by(|n| n.id).select(|n| (n.name, Some(n.parent.name)))).to_list().unwrap();
    rows.into_iter().map(|(name, parent)| format!("{name} of {}", parent.unwrap_or_else(|| "-".into()))).collect()
}

/// The context knows an entity of a graph as the graph had it, and not as its row is by now, also when it is as much
/// like that. So it takes nothing back that another copy has saved.
#[test]
fn a_load_into_an_older_entity_of_a_graph_takes_nothing_back() {
    let db = open_with_posts();
    let mut two = query!(db.post.include(|p| p.blog).where_(|p| p.title == "Two")).single().execute().unwrap();
    if CLONES {
        two = two.clone();
    }
    let mut other = query!(db.blog.include(|b| b.header).where_(|b| b.name == "Rust")).single().execute().unwrap();
    (other.owner_id, other.theme) = (Some(22), Some(Theme { name: "dark".into(), color: "black".into() }));
    assert_eq!(update_and_save(&db, &mut other), 2);
    let rust = two.blog.as_deref_mut().unwrap();
    db.blog.entry(rust).collection(|b| b.posts).load().unwrap();
    (rust.name, rust.owner_id) = ("Changed".into(), Some(22));
    db.post.update(&two);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).0[0], "Changed of Bob in dark");
}

/// A tree of nodes comes level by level. A query of each node has its parent and its children.
#[test]
fn a_tree_is_loaded_level_by_level() {
    let db = open();
    db.node.add(&node("root", vec![node("a", vec![node("a1", vec![]), node("a2", vec![])]), node("b", vec![node("b1", vec![])])]));
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut root = query!(db.node.where_(|n| n.parent_id == None)).single().execute().unwrap();
    if CLONES {
        root = root.clone();
    }
    let queries = count(&db, |db| {
        db.node.entry(&mut root).collection(|n| n.children).load().unwrap();
        db.node.entries(&mut root.children).collection(|n| n.children).load().unwrap();
        db.node.entries(root.children.iter_mut().flat_map(|node| &mut node.children)).reference(|n| n.parent).load().unwrap();
    });
    assert_eq!(queries, 3);
    let names = |nodes: &[Node]| nodes.iter().map(|node| node.name.clone()).collect::<Vec<_>>();
    assert_eq!((names(&root.children), names(&root.children[0].children), names(&root.children[1].children)), (texts(&["a", "b"]), texts(&["a1", "a2"]), texts(&["b1"])));
    assert!(root.children.iter().all(|node| node.children.iter().all(|child| child.parent.as_ref().unwrap().name == node.name)));
    // One moves to the other branch, and one leaves its parent, which its key allows.
    let moved = root.children[0].children.remove(0);
    root.children[1].children.push(moved);
    root.children[1].children.remove(0);
    root.children[0].children[0].name = "changed".into();
    let updated = db.node.update(&root);
    assert_eq!(db.save_changes().unwrap(), 3);
    updated.assign_key(&mut root);
    assert_eq!(parents(&db), ["root of -", "a of root", "a1 of b", "changed of a", "b of root", "b1 of -"]);
}

/// The loads into an entity of a graph add up, until one starts anew: a list without memory holds nothing of what came
/// into it before.
#[test]
fn the_loads_of_an_entity_of_a_graph_add_up() {
    for starts_anew in [false, true] {
        let db = open();
        db.node.add(&node("root", vec![node("a", vec![node("a1", vec![]), node("a2", vec![])]), node("b", vec![])]));
        db.save_changes().unwrap();
        db.source().discard_changes();
        let mut root = query!(db.node.include(|n| n.children).where_(|n| n.name == "root")).single().execute().unwrap();
        if CLONES {
            root = root.clone();
        }
        let a = &mut root.children[0];
        query!(db.node.entry(a).collection(|n| n.children.where_(|n| n.name == "a1"))).load().unwrap();
        if starts_anew {
            // Another program has moved that since, and changed the other one.
            db.node.entry(a).collection(|n| n.children).load().unwrap();
            a.children = Vec::new();
            execute(&db, "UPDATE nodes SET parent_id = (SELECT id FROM nodes WHERE name = 'b') WHERE name = 'a1'");
            execute(&db, "UPDATE nodes SET name = 'late' WHERE name = 'a2'");
            db.node.entry(a).collection(|n| n.children).load().unwrap();
            assert_eq!((a.children.len(), update_and_save_node(&db, &mut root)), (1, 0));
            assert_eq!(parents(&db), ["root of -", "a of root", "a1 of b", "late of a", "b of root"]);
        } else {
            query!(db.node.entry(a).collection(|n| n.children.where_(|n| n.name == "a2"))).load().unwrap();
            a.children.remove(0);
            assert_eq!((a.children.len(), update_and_save_node(&db, &mut root)), (1, 1));
            assert_eq!(parents(&db), ["root of -", "a of root", "a1 of -", "a2 of a", "b of root"]);
        }
    }
}

fn update_and_save_node(db: &Db<Blocking>, node: &mut Node) -> usize {
    let updated = db.node.update(node);
    let written = db.save_changes().unwrap();
    updated.assign_key(node);
    written
}

/// Entities of several blogs come with one query for each 500 keys, where Entity Framework runs one for each blog.
#[test]
fn one_query_loads_the_lists_of_all() {
    let db = open();
    db.blog.add_range(&(0..1200).map(|number| blog(&format!("{number}"), vec![post(&format!("a{number}")), post(&format!("b{number}"))])).collect::<Vec<_>>());
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut blogs = db.blog.to_list().unwrap();
    assert_eq!(count(&db, |db| db.blog.entries(&mut blogs).collection(|b| b.posts).load().unwrap()), 3);
    assert!(blogs.iter().all(|blog| blog.posts.len() == 2 && blog.posts.iter().all(|post| post.blog_id == blog.id && post.title.ends_with(&blog.name))));
    assert_eq!(count(&db, |db| db.blog.entries(&mut blogs).collection(|b| b.posts).load().unwrap()), 0);
    // Only for those that lack it.
    blogs[7].posts = Vec::new();
    assert!(!db.blog.entries(&mut blogs).collection(|b| b.posts).is_loaded(), "one of them is not");
    assert_eq!(count(&db, |db| db.blog.entries(&mut blogs).collection(|b| b.posts).load().unwrap()), 1);
    assert!(blogs[7].posts.len() == 2 && db.blog.entries(&mut blogs).collection(|b| b.posts).is_loaded());
    // Two posts share their blog, and each gets its own.
    let mut posts = db.post.to_list().unwrap();
    assert_eq!(count(&db, |db| db.post.entries(&mut posts).reference(|p| p.blog).load().unwrap()), 3);
    assert!(posts.iter().all(|post| post.title.ends_with(&post.blog.as_ref().unwrap().name)));
    assert_eq!(count(&db, |db| db.post.entries([]).reference(|p| p.blog).load().unwrap()), 0);
}

/// A new entity that waits to be saved is found again when it has changed, though the context also knows the blog as
/// it was before each load.
#[test]
fn a_waiting_entity_is_found_after_a_load() {
    for pushed in 0..5 {
        for moved in [false, true] {
            for (loads_first, loads_between) in [(true, false), (false, true), (true, true)] {
                let case = format!("{pushed}, {moved}, {loads_first}, {loads_between}");
                let db = open_with_posts();
                let mut zig = query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Zig")).single().execute().unwrap();
                if CLONES {
                    zig = zig.clone();
                }
                let load = |zig: &mut Blog| {
                    db.blog.entry(zig).reference(|b| b.header).load().unwrap();
                    db.blog.entry(zig).collection(|b| b.visits).load().unwrap();
                    db.post.entry(&mut zig.posts[0]).collection(|p| p.comments).load().unwrap();
                };
                if loads_first {
                    load(&mut zig);
                }
                zig.posts.extend((0..pushed).map(|number| post(&format!("New {number}"))));
                zig.header = Some(Header { text: "New".into(), ..Header::default() });
                db.blog.update(&zig);
                if loads_between {
                    load(&mut zig);
                }
                zig.header.as_mut().unwrap().text = "Newer".into();
                zig.posts.iter_mut().for_each(|post| post.title += "!");
                // Without one of them, a list that was full has room again.
                zig.posts.drain(1..1 + usize::from(pushed > 1));
                let left = zig.posts.len() - 1;
                let mut boxed = moved.then(|| Box::new(std::mem::take(&mut zig)));
                let zig = boxed.as_deref_mut().unwrap_or(&mut zig);
                assert_eq!(update_and_save(&db, zig), left + 2, "{case}");
                assert_eq!(stored(&db, "Zig").posts.iter().filter(|post| post.title.ends_with('!')).count(), left + 1, "{case}");
                assert_eq!(query!(db.header.where_(|h| h.blog_id == 12).select(|h| h.text)).to_list().unwrap(), ["Newer"], "{case}");
                assert_eq!(update_and_save(&db, zig), 0, "{case}");
            }
        }
    }
}

/// The context also knows the post as it was before the last load. When the program changes it back to that, this is a
/// change all the same.
#[test]
fn a_change_back_to_what_was_there_before_a_load_is_saved() {
    type Load = fn(&Db<Blocking>, &mut Post);
    let author: Load = |db, post| db.post.entry(post).reference(|p| p.author).load().unwrap();
    let blog: Load = |db, post| db.post.entry(post).reference(|p| p.blog).load().unwrap();
    let comments: Load = |db, post| db.post.entry(post).collection(|p| p.comments).load().unwrap();
    let tags: Load = |db, post| db.post.entry(post).collection(|p| p.tags).load().unwrap();
    let orders: [&[Load]; 7] = [&[author], &[author, blog], &[blog, author], &[author, comments], &[author, tags, blog], &[comments, author, blog, tags], &[author, blog, comments, tags]];
    for title in ["One", "Two"] {
        for (order, loads) in orders.into_iter().enumerate() {
            for by_key in [false, true] {
                let case = format!("{title}, {order}, {by_key}");
                let db = open_with_posts();
                let mut post = alone_post(&db, title);
                post.author_id = Some(21);
                update_and_save_post(&db, &mut post);
                loads.iter().for_each(|load| load(&db, &mut post));
                let find = |name: &str| query!(db.author.where_(|a| a.name == name)).single().execute().unwrap();
                for name in ["Bob", "Ann", "Bob", "Ann"] {
                    let author = find(name);
                    if by_key {
                        post.author_id = Some(author.id);
                    } else {
                        post.author = Some(author);
                    }
                    assert_eq!(update_and_save_post(&db, &mut post), 1, "{case}: {name}");
                    if by_key {
                        db.post.entry(&mut post).reference(|p| p.author).load().unwrap();
                    }
                    assert_eq!((post.author.as_ref().unwrap().name.as_str(), post.author_id), (name, Some(post.author.as_ref().unwrap().id)), "{case}: {name}");
                    let mut now = String::new();
                    std::mem::swap(&mut now, &mut post.title);
                    post.title = format!("{now}!");
                    assert_eq!(update_and_save_post(&db, &mut post), 1, "{case}: {name}");
                    post.title = now;
                    assert_eq!(update_and_save_post(&db, &mut post), 1, "{case}: {name}");
                    let expected = format!("{title} in Rust by {name}");
                    assert!(saved(&db).1.contains(&expected), "{case}: {name}");
                }
            }
        }
    }
}

/// The author that the foreign key has left is still there until a load. Put back later, it is a change.
#[test]
fn an_entity_that_a_load_has_replaced_can_come_back() {
    for is_nested in [false, true] {
        let db = open_with_posts();
        let mut rust = query!(db.blog.include(|b| b.posts).then_include(|p| p.author).where_(|b| b.name == "Rust")).single().execute().unwrap();
        if CLONES {
            rust = rust.clone();
        }
        let ann = db.author.find(21).execute().unwrap();
        rust.posts[0].author_id = Some(22);
        assert_eq!(update_and_save(&db, &mut rust), 1);
        db.post.entry(&mut rust.posts[0]).reference(|p| p.author).load().unwrap();
        assert_eq!(rust.posts[0].author.as_ref().unwrap().name, "Bob");
        rust.posts[0].author = ann;
        let written = if is_nested { update_and_save(&db, &mut rust) } else { update_and_save_post(&db, &mut rust.posts[0]) };
        assert_eq!((written, saved(&db).1[0].as_str()), (1, "One in Rust by Ann"), "{is_nested}");
    }
    // The key of a new post counts as often as it is loaded.
    let db = open_with_posts();
    let mut new = Post { blog_id: 11, ..post("New") };
    for (author_id, name) in [(21, "Ann"), (22, "Bob"), (21, "Ann")] {
        new.author_id = Some(author_id);
        db.post.entry(&mut new).reference(|p| p.author).load().unwrap();
        assert_eq!(new.author.as_ref().unwrap().name, name);
    }
}

/// The author that the program has put into a new post counts, whatever its foreign key says, and the one that `load`
/// has put there does not. The context tells the new posts apart by what is in them.
#[test]
fn a_load_does_not_replace_what_the_program_has_put_into_a_new_entity() {
    let db = open_with_posts();
    let mut zig = alone(&db, "Zig");
    zig.posts = vec![Post { author_id: Some(22), author: db.author.find(21).execute().unwrap(), ..post("New") }];
    db.blog.update(&zig);
    db.post.entry(&mut zig.posts[0]).reference(|p| p.author).load().unwrap();
    assert_eq!(zig.posts[0].author.as_ref().unwrap().name, "Ann");
    zig.posts[0].title = "Newer".into();
    assert_eq!(update_and_save(&db, &mut zig), 1);
    assert_eq!(saved(&db).1[4], "Newer in Zig by Ann");
    // Another new one comes, which is more like the first one was. The first one gets another author.
    for loaded in [false, true] {
        let db = open_with_posts();
        let mut zig = alone(&db, "Zig");
        zig.posts = vec![Post { author_id: Some(21), ..post("New") }];
        db.blog.update(&zig);
        if loaded {
            db.post.entry(&mut zig.posts[0]).reference(|p| p.author).load().unwrap();
        }
        zig.posts[0].author_id = Some(22);
        zig.posts.push(Post { author: Some(author("Eve")), ..post("Other") });
        assert_eq!(update_and_save(&db, &mut zig), 3);
        assert_eq!(saved(&db).1[4..], ["New in Zig by Bob", "Other in Zig by Eve"], "{loaded}");
    }
}

/// The same for a blog, which has no row version to tell what is older.
#[test]
fn a_blog_that_changes_back_is_saved() {
    type Load = fn(&Db<Blocking>, &mut Blog);
    let owner: Load = |db, blog| db.blog.entry(blog).reference(|b| b.owner).load().unwrap();
    let theme: Load = |db, blog| db.blog.entry(blog).reference(|b| b.theme).load().unwrap();
    let header: Load = |db, blog| db.blog.entry(blog).reference(|b| b.header).load().unwrap();
    let posts: Load = |db, blog| db.blog.entry(blog).collection(|b| b.posts).load().unwrap();
    let orders: [&[Load]; 8] = [&[owner], &[owner, theme], &[theme, owner], &[owner, header], &[owner, posts], &[posts, owner, header], &[owner, theme, header, posts], &[header, posts, theme, owner]];
    for name in ["Rust", "Zig"] {
        for (order, loads) in orders.into_iter().enumerate() {
            for (by_key, is_moved) in [(false, false), (true, false), (false, true), (true, true)] {
                let case = format!("{name}, {order}, {by_key}, {is_moved}");
                let db = open_with_posts();
                let mut blog = alone(&db, name);
                (blog.owner_id, blog.theme) = (Some(21), Some(Theme { name: "dark".into(), color: "black".into() }));
                update_and_save(&db, &mut blog);
                db.source().discard_changes();
                let mut blog = alone(&db, name);
                loads.iter().for_each(|load| load(&db, &mut blog));
                let find = |name: &str| query!(db.author.where_(|a| a.name == name)).single().execute().unwrap();
                for (round, owner) in ["Bob", "Ann", "Bob", "Ann"].into_iter().enumerate() {
                    // A blog that comes from a function, or goes into another value, is elsewhere in memory.
                    let mut boxed = is_moved.then(|| Box::new(std::mem::take(&mut blog)));
                    let now = boxed.as_deref_mut().unwrap_or(&mut blog);
                    let author = find(owner);
                    if by_key {
                        now.owner_id = Some(author.id);
                    } else {
                        now.owner = Some(author);
                    }
                    assert_eq!(update_and_save(&db, now), 1, "{case}: {round}");
                    if by_key {
                        db.blog.entry(now).reference(|b| b.owner).load().unwrap();
                    }
                    now.name = format!("{name} {}", round % 2);
                    assert_eq!(update_and_save(&db, now), 1, "{case}: {round}");
                    let expected = format!("{name} {} of {owner} in dark", round % 2);
                    assert!(saved(&db).0.contains(&expected), "{case}: {round}: {:?}", saved(&db).0);
                    if let Some(now) = boxed {
                        blog = *now;
                    }
                }
            }
        }
    }
}

/// The database still has the posts that the next save deletes, or moves to another blog. They do not come into the
/// list any more.
#[test]
fn what_leaves_with_the_next_save_is_not_loaded() {
    let db = open_with_posts();
    let (mut rust, mut zig) = (alone(&db, "Rust"), alone(&db, "Zig"));
    db.post.remove(&alone_post(&db, "One"));
    let mut two = alone_post(&db, "Two");
    two.blog_id = zig.id;
    db.post.update(&two);
    // A change of something else is none that matters.
    let three = Post { title: "Changed".into(), ..alone_post(&db, "Three") };
    db.post.update(&three);
    db.header.remove(&query!(db.header.where_(|h| h.text == "Welcome")).single().execute().unwrap());
    db.blog.entries([&mut rust, &mut zig]).collection(|b| b.posts).load().unwrap();
    db.blog.entry(&mut rust).reference(|b| b.header).load().unwrap();
    assert_eq!((titles(&rust), titles(&zig), rust.header.is_none()), (vec!["Three"], vec!["Four"], true));
    db.blog.update_range([&rust, &zig]);
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(saved(&db).1, ["Two in Zig by -", "Changed in Rust by -", "Four in Zig by -"]);
    // The same for one that loses its author.
    let mut ann = db.author.find(21).execute().unwrap().unwrap();
    let mut four = alone_post(&db, "Four");
    four.author_id = Some(21);
    assert_eq!(update_and_save_post(&db, &mut four), 1);
    four.author_id = None;
    db.post.update(&four);
    db.author.entry(&mut ann).collection(|a| a.written).load().unwrap();
    assert!(ann.written.is_empty());
}

/// The database still has a post in the list of the blog that it has left, until that is saved. Loaded from there,
/// it stays where the program has put it.
#[test]
fn a_moved_entity_is_not_taken_back_by_a_load() {
    for (gets_more, saved_between, order) in (0..8).map(|case| (case & 1 != 0, case & 2 != 0, case & 4 != 0)) {
        let case = format!("{gets_more}, {saved_between}, {order}");
        let db = open_with_posts();
        let mut rust = query!(db.blog.include(|b| b.posts).then_include(|p| p.comments).where_(|b| b.name == "Rust")).single().execute().unwrap();
        let mut zig = alone(&db, "Zig");
        if CLONES {
            rust = rust.clone();
        }
        let update = |rust: &Blog, zig: &Blog| db.blog.update_range(if order { [rust, zig] } else { [zig, rust] });
        zig.posts.push(rust.posts.remove(0));
        update(&rust, &zig);
        if saved_between {
            assert_eq!(db.save_changes().unwrap(), 1, "{case}");
        }
        rust.posts.push(zig.posts.remove(0));
        update(&rust, &zig);
        db.blog.entry(&mut zig).collection(|b| b.posts).load().unwrap();
        if gets_more {
            db.post.entries(&mut zig.posts).reference(|p| p.author).load().unwrap();
            db.post.entries(&mut zig.posts).collection(|p| p.comments).load().unwrap();
            db.post.entries(&mut zig.posts).collection(|p| p.tags).load().unwrap();
        }
        db.blog.update(&zig);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, ["One in Rust by Ann", "Two in Rust by -", "Three in Rust by -", "Four in Zig by -"], "{case}");
        assert_eq!(db.comment.count().execute().unwrap(), 2, "{case}");
    }
}

/// The lists of a post that the program has added are whole without a load, and stay so when the post gets
/// something else.
#[test]
fn a_list_of_an_added_entity_stays_whole_after_a_load() {
    for (is_nested, loads) in (0..8).map(|case| (case & 1 != 0, case >> 1)) {
        let db = open_with_posts();
        let mut zig = alone(&db, "Zig");
        db.blog.entry(&mut zig).collection(|b| b.posts).load().unwrap();
        zig.posts.push(Post { author_id: Some(21), ..post("New") });
        assert_eq!(update_and_save(&db, &mut zig), 1);
        zig.posts[1].comments.push(Comment { writer_id: 21, text: "New".into(), ..Comment::default() });
        assert_eq!(update_and_save(&db, &mut zig), 1);
        let new = &mut zig.posts[1];
        new.comments.remove(0);
        if loads & 1 != 0 {
            db.post.entry(new).reference(|p| p.author).load().unwrap();
        }
        if loads & 2 != 0 {
            db.post.entry(new).collection(|p| p.tags).load().unwrap();
        }
        let written = if is_nested { update_and_save(&db, &mut zig) } else { update_and_save_post(&db, new) };
        assert_eq!(written, 1, "{is_nested}, {loads}");
        // When the blog was given with it, a post without comments can be a clone of that one.
        if is_nested || loads & 2 == 0 {
            continue;
        }
        // The post gets one on its own, and has another place in the list of the blog then. The list of tags that was
        // loaded tells which one it is.
        let new = &mut zig.posts[1];
        new.comments.push(Comment { writer_id: 21, text: "New".into(), ..Comment::default() });
        assert_eq!(update_and_save_post(&db, new), 1);
        zig.posts.reverse();
        let new = &mut zig.posts[0];
        new.comments.clear();
        if loads & 1 != 0 {
            db.post.entry(new).reference(|p| p.blog).load().unwrap();
        }
        query!(db.post.entry(new).collection(|p| p.tags.where_(|t| t.rank > 0))).load().unwrap();
        assert_eq!(update_and_save(&db, &mut zig), 1, "{is_nested}, {loads}");
    }
}

/// An author from another query gets the posts, and then goes into the blog. Taken out there, a post loses its
/// author, also while other copies of the author are around, with the posts or without.
#[test]
fn a_loaded_list_goes_with_its_entity_into_a_graph() {
    for (before, after) in [(false, false), (false, true), (true, false), (true, true)] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        let written = || query!(db.author.include(|a| a.written).where_(|a| a.name == "Ann")).single().execute().unwrap();
        let ann = || db.author.find(21).execute().unwrap().unwrap();
        let mut others = if before { vec![written(), ann()] } else { Vec::new() };
        let mut owner = ann();
        db.author.entry(&mut owner).collection(|a| a.written).load().unwrap();
        rust.owner = Some(owner);
        assert_eq!(update_and_save(&db, &mut rust), 1);
        if after {
            others.extend([ann(), written()]);
        }
        rust.owner.as_mut().unwrap().written.clear();
        db.blog.update(&rust);
        assert_eq!(queued(&db), [r#"UPDATE "posts" SET "author_id" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#], "{before}, {after}");
        db.save_changes().unwrap();
        assert!(db.author.entry(rust.owner.as_mut().unwrap()).collection(|a| a.written).is_loaded(), "{before}, {after}");
        assert!(others.iter().all(|other| other.written.len() < 2));
    }
}

// Clones and other lists

/// The first copy adds a post to its list, which was not loaded. The second one never had that, so it comes with a
/// load, whatever the list has already.
#[test]
fn a_load_brings_what_another_copy_has_added() {
    for (has_list, clears) in [(false, false), (true, false), (true, true)] {
        let db = open_with_posts();
        let mut first = alone(&db, "Zig");
        let mut second = first.clone();
        first.posts.push(post("New"));
        assert_eq!(update_and_save(&db, &mut first), 1);
        if has_list {
            second.posts.push(post("Other"));
        }
        if clears {
            second.posts.clear();
        }
        db.blog.entry(&mut second).collection(|b| b.posts).load().unwrap();
        assert_eq!(second.posts.len(), if has_list && !clears { 3 } else { 2 }, "{has_list}, {clears}");
        update_and_save(&db, &mut second);
        assert!(all_titles(&db).contains(&"New".to_owned()), "{has_list}, {clears}");
        // Now it has it.
        second.posts.clear();
        update_and_save(&db, &mut second);
        assert_eq!(all_titles(&db), ["One", "Two", "Three"], "{has_list}, {clears}");
    }
    // The list of the first copy was loaded, when there was nothing. The second one gets something else, and is not that
    // copy, though nothing tells yet.
    let db = open_with_posts();
    db.post.remove(&alone_post(&db, "Four"));
    db.save_changes().unwrap();
    let (mut first, mut second) = (alone(&db, "Zig"), alone(&db, "Zig"));
    db.blog.entry(&mut first).collection(|b| b.posts).load().unwrap();
    assert_eq!(update_and_save(&db, &mut first), 0);
    db.blog.entry(&mut second).reference(|b| b.header).load().unwrap();
    first.posts.push(post("New"));
    assert_eq!(update_and_save(&db, &mut first), 1);
    second.posts.push(post("Other"));
    assert_eq!(update_and_save(&db, &mut second), 1);
    assert_eq!(all_titles(&db), ["One", "Two", "Three", "New", "Other"]);
}

/// What a clone gets is not in the one from which it was made, and the other way round. Neither deletes what it never
/// had, also when it is one entity and not a list.
#[test]
fn a_clone_and_its_original_get_their_own() {
    for (is_original, updated, includes) in (0..8).map(|case| (case & 1 != 0, case & 2 != 0, case & 4 != 0)) {
        let case = format!("{is_original}, {updated}, {includes}");
        let db = open_with_posts();
        let mut rust = if includes { query!(db.blog.include(|b| b.posts).where_(|b| b.name == "Rust")).single().execute().unwrap() } else { alone(&db, "Rust") };
        let mut copy = rust.clone();
        let (loaded, other) = if is_original { (&mut rust, &mut copy) } else { (&mut copy, &mut rust) };
        db.blog.entry(loaded).reference(|b| b.header).load().unwrap();
        db.blog.entry(loaded).collection(|b| b.visits).load().unwrap();
        assert_eq!(loaded.header.as_ref().unwrap().text, "Welcome");
        if updated {
            db.blog.update(loaded);
        }
        other.name = "Changed".into();
        if includes {
            other.posts.remove(0);
        }
        db.blog.update(other);
        assert_eq!(db.save_changes().unwrap(), 1 + usize::from(includes), "{case}");
        assert_eq!(db.header.count().execute().unwrap(), 1, "{case}");
        // The one that has the header gets another one in its place.
        loaded.name = "Changed".into();
        loaded.header = Some(Header { text: "New".into(), ..Header::default() });
        db.blog.update(loaded);
        assert_eq!(db.save_changes().unwrap(), 2, "{case}");
        assert_eq!(query!(db.header.select(|h| h.text)).to_list().unwrap(), ["New"], "{case}");
        assert_eq!(all_titles(&db).len(), if includes { 3 } else { 4 }, "{case}");
    }
}

/// `load` needs the entity itself, so a function that borrows it may load the list into a clone. The one from before
/// has none of the posts, and only adds.
#[test]
fn a_clone_from_before_only_adds() {
    for updated in [false, true] {
        let db = open_with_posts();
        let mut rust = alone(&db, "Rust");
        let mut copy = rust.clone();
        db.blog.entry(&mut copy).collection(|b| b.posts).load().unwrap();
        assert_eq!(copy.posts.len(), 3);
        if updated {
            db.blog.update(&copy);
        }
        rust.posts.push(post("New"));
        db.blog.update(&rust);
        assert_eq!(queued(&db), [NEW_POST], "{updated}");
        // The loaded one still deletes.
        copy.posts.remove(0);
        db.blog.update(&copy);
        assert_eq!(queued(&db), [NEW_POST, POST], "{updated}");
        db.save_changes().unwrap();
        assert_eq!(all_titles(&db), ["Two", "Three", "Four", "New"]);
    }
    // In the graph of another one, too.
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    for mut post in rust.posts.clone() {
        db.post.entry(&mut post).collection(|p| p.comments).load().unwrap();
    }
    rust.posts[0].comments.push(Comment { writer_id: 21, text: "New".into(), ..Comment::default() });
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(db.comment.count().execute().unwrap(), 3);
}

/// Each of four copies gets the list for itself. What each was before does not count as one of the four.
#[test]
fn four_copies_get_their_own_lists() {
    for order in [[0, 1, 2, 3], [3, 1, 0, 2], [2, 3, 1, 0]] {
        let db = open_with_posts();
        let mut copies = [(); 4].map(|()| alone(&db, "Rust"));
        for copy in &mut copies {
            db.blog.entry(&mut *copy).reference(|b| b.header).load().unwrap();
            db.blog.entry(copy).collection(|b| b.posts).load().unwrap();
        }
        for (number, title) in order.into_iter().zip(["One", "Two", "Three"]) {
            copies[number].posts.retain(|post| post.title != title);
            db.blog.update(&copies[number]);
            assert_eq!(queued(&db), [POST], "{order:?}, {title}");
            db.save_changes().unwrap();
        }
        assert_eq!(all_titles(&db), ["Four"]);
    }
}

/// Copies of one blog from several queries take turns. Each gets its posts by loads, all or some of them, adds new
/// ones, and takes some out. Only what was taken out is deleted, and all that is new is added.
#[test]
fn random_copies_get_their_posts_by_and_by() {
    let mut deleted = 0;
    for seed in 1..=300u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let db = open();
        let posts = (0..random.below(6)).map(|number| post(&format!("Post {number}"))).collect();
        db.blog.add(&Blog { header: Some(Header { text: "Welcome".into(), ..Header::default() }), ..blog("Rust", posts) });
        db.save_changes().unwrap();
        db.source().discard_changes();
        let mut copies: Vec<Blog> = (0..2 + random.below(2)).map(|_| alone(&db, "Rust")).collect();
        let (mut steps, mut taken) = (Vec::new(), Vec::new());
        for number in 0..4 + random.below(10) {
            let one = random.below(copies.len());
            let copy = &mut copies[one];
            let position = random.below(copy.posts.len().max(1));
            let step = match random.below(9) {
                0 | 1 => {
                    db.blog.entry(copy).collection(|b| b.posts).load().unwrap();
                    "load"
                }
                2 => {
                    let least = 31 + random.below(6) as i64;
                    query!(db.blog.entry(copy).collection(|b| b.posts.where_(|p| p.id >= least))).load().unwrap();
                    "load some"
                }
                3 => {
                    db.blog.entry(copy).reference(|b| b.header).load().unwrap();
                    "load header"
                }
                4 | 5 => {
                    copy.posts.push(post(&format!("New {number}")));
                    "new"
                }
                6 if !copy.posts.is_empty() => {
                    taken.push(copy.posts.remove(position).id);
                    "remove"
                }
                7 if random.below(3) == 0 => {
                    taken.extend(copy.posts.drain(..).map(|post| post.id));
                    "clear"
                }
                8 if !copy.posts.is_empty() => {
                    copy.posts[position].title = format!("Changed {number}");
                    "change"
                }
                _ => continue,
            };
            steps.push(format!("{one}: {step} {:?}", copy.posts.iter().map(|post| post.id).collect::<Vec<_>>()));
            if random.below(3) == 0 {
                continue;
            }
            let read = || query!(db.post.as_no_tracking().select(|p| p.id)).to_list().unwrap();
            let before = read();
            let updated = db.blog.update(copy);
            if db.save_changes().is_err() {
                // It was deleted by another copy.
                break;
            }
            updated.assign_key(copy);
            let after = read();
            let lost: Vec<i64> = before.iter().copied().filter(|id| !after.contains(id)).collect();
            deleted += lost.len();
            assert!(lost.iter().all(|id| taken.contains(id)), "seed {seed}, lost {lost:?}: {}", steps.join(" | "));
            let is_added = copy.posts.iter().map(|post| post.id).filter(|id| !before.contains(id)).all(|id| after.contains(&id) || taken.contains(&id));
            assert!(is_added, "seed {seed}: {}", steps.join(" | "));
        }
    }
    assert!(deleted > 100, "{deleted} posts are deleted");
}

/// One copy of a tree has the leaves by a query, and the other one by a load into a node. That tells them apart no
/// more than it would if both had them by a query, so neither takes back what the other one has saved.
#[test]
fn what_is_loaded_below_does_not_make_another_copy() {
    let db = open();
    db.node.add(&node("root", vec![node("a", ["a1", "a2", "a3"].map(|name| node(name, vec![])).to_vec()), node("b", vec![])]));
    db.save_changes().unwrap();
    db.source().discard_changes();
    let mut first = query!(db.node.include(|n| n.children).where_(|n| n.name == "root")).single().execute().unwrap();
    let mut second = query!(db.node.include(|n| n.children).then_include(|n| n.children).where_(|n| n.name == "root")).single().execute().unwrap();
    if CLONES {
        (first, second) = (first.clone(), second.clone());
    }
    second.children[1].name = "changed".into();
    assert_eq!(update_and_save_node(&db, &mut second), 1);
    db.node.entry(&mut first.children[0]).collection(|n| n.children).load().unwrap();
    // With so many more, the list is in other memory.
    first.children.extend(["c", "d", "e", "f"].map(|name| node(name, vec![])));
    assert_eq!(update_and_save_node(&db, &mut first), 4);
    assert_eq!(parents(&db)[5], "changed of root");
}

/// `load` may be the first to see a clone. The context takes it for the copy that it is most like, but what it lacks
/// of that, it may never have had. So `update` does not say that the program has taken this out.
#[test]
fn a_load_does_not_tell_what_a_clone_lacks() {
    for is_whole in [false, true] {
        let db = open();
        db.node.add(&node("root", vec![node("a", vec![])]));
        db.save_changes().unwrap();
        db.source().discard_changes();
        let mut root = query!(db.node.include(|n| n.children).then_include(|n| n.children).where_(|n| n.name == "root")).single().execute().unwrap();
        execute(&db, "INSERT INTO nodes (name, parent_id) SELECT column1, id FROM nodes, (VALUES ('a1'), ('a2')) WHERE name = 'a'");
        let with_children = || query!(db.node.include(|n| n.children).where_(|n| n.name == "a")).single().execute().unwrap();
        let mut first = with_children();
        let second = if is_whole { with_children() } else { query!(db.node.where_(|n| n.name == "a")).single().execute().unwrap() };
        db.node.update(&second);
        first.name = "changed".into();
        first.children.push(node("new", vec![]));
        assert_eq!(update_and_save_node(&db, &mut first), 2);
        // The second one is changed as the first one was, and has the children that a query has found, but not the new
        // one.
        let children = if is_whole { second.children.clone() } else { query!(db.node.where_(|n| n.name == "a1" || n.name == "a2")).to_list().unwrap() };
        root.children[0] = Node { name: "changed".into(), children: children.clone(), ..second.clone() };
        db.node.entry(&mut root.children[0]).reference(|n| n.parent).load().unwrap();
        db.node.update(&root);
        assert_eq!(queued(&db), [""; 0], "{is_whole}");
        // A list that the program has made only adds.
        root.children[0].children.remove(0);
        assert_eq!(update_and_save_node(&db, &mut root), usize::from(is_whole), "{is_whole}");
        let a1 = if is_whole { "a1 of -" } else { "a1 of changed" };
        assert_eq!(parents(&db), ["root of -", "changed of root", a1, "a2 of changed", "new of changed"], "{is_whole}");
    }
}

/// Another list in the place of the loaded one, with none of its posts, may be that of a clone from before. So
/// nothing is deleted, unlike in Entity Framework, which has one blog.
#[test]
fn a_list_of_new_entities_only_adds() {
    let new = || ["A", "B"].map(post).to_vec();
    type Change = fn(&Db<Blocking>, &mut Blog, Vec<Post>);
    let cases: [(&str, Change, &[&str]); 6] = [
        ("another list", |_, rust, new| rust.posts = new, &["One", "Two", "Three", "Four", "A", "B"]),
        ("another list after an update", |db, rust, new| (db.blog.update(rust), rust.posts = new).1, &["One", "Two", "Three", "Four", "A", "B"]),
        ("another list after a delete", |db, rust, new| (db.post.remove_range(&rust.posts), rust.posts = new).1, &["Four", "A", "B"]),
        ("the same list", |_, rust, new| (rust.posts.clear(), rust.posts.extend(new)).1, &["Four", "A", "B"]),
        ("another list with one of the loaded posts", |_, rust, new| rust.posts = rust.posts.drain(1..2).chain(new).collect(), &["Two", "Four", "A", "B"]),
        ("no list", |_, rust, _| rust.posts = Vec::new(), &["One", "Two", "Three", "Four"]),
    ];
    for ((name, change, expected), has_header) in cases.into_iter().flat_map(|case| [(case, false), (case, true)]) {
        let db = open_with_posts();
        // The context knows a blog that holds something already before the load.
        let mut rust = if has_header { query!(db.blog.include(|b| b.header).where_(|b| b.name == "Rust")).single().execute().unwrap() } else { alone(&db, "Rust") };
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        change(&db, &mut rust, new());
        update_and_save(&db, &mut rust);
        assert_eq!(all_titles(&db), expected, "{name}, {has_header}");
        assert_eq!(update_and_save(&db, &mut rust), 0, "{name}, {has_header}");
        // Another load brings what the list lacks.
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        assert_eq!(rust.posts.len(), expected.len() - 1, "{name}, {has_header}");
        assert_eq!(update_and_save(&db, &mut rust), 0, "{name}, {has_header}");
    }
    // Many of them fit into the memory of the list.
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    rust.posts.clear();
    rust.posts.extend((0..20).map(|number| post(&format!("New {number}"))));
    assert_eq!(update_and_save(&db, &mut rust), 23);
}

// The rest of the context

/// The changes before a load stay changes, and `reload` and a rollback do what they do with an included list.
#[test]
fn what_the_program_did_before_a_load_still_counts() {
    let db = open_with_posts();
    let mut rust = alone(&db, "Rust");
    rust.name = "Changed".into();
    rust.owner_id = Some(21);
    db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
    db.blog.entry(&mut rust).reference(|b| b.owner).load().unwrap();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).0[0], "Changed of Ann in -");
    // The list stays when the blog is read again.
    execute(&db, "UPDATE blogs SET name = 'Other' WHERE id = 11");
    assert!(db.blog.reload(&mut rust).unwrap());
    assert_eq!((rust.name.as_str(), rust.posts.len()), ("Other", 3));
    db.blog.entry(&mut rust).reference(|b| b.header).load().unwrap();
    rust.posts.remove(2);
    rust.name = "Rust".into();
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(all_titles(&db), ["One", "Two", "Four"]);

    let transaction = db.begin_transaction().unwrap();
    rust.posts.remove(1);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    transaction.rollback().unwrap();
    db.blog.entry(&mut rust).collection(|b| b.visits).load().unwrap();
    assert_eq!(update_and_save(&db, &mut rust), 1, "it is still taken out");
    assert_eq!(all_titles(&db), ["One", "Four"]);
    // The same for the columns of an entity in the graph.
    let transaction = db.begin_transaction().unwrap();
    rust.posts[0].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    transaction.rollback().unwrap();
    db.post.entry(&mut rust.posts[0]).reference(|p| p.author).load().unwrap();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(all_titles(&db), ["Changed", "Four"]);
}

/// The foreign key that a post has after `reload` counts, as in Entity Framework, and so does the one that a rollback
/// has put back.
#[test]
fn a_reference_follows_what_the_row_has_again() {
    let db = open_with_posts();
    let mut one = query!(db.post.include(|p| p.author).where_(|p| p.title == "One")).single().execute().unwrap();
    if CLONES {
        one = one.clone();
    }
    execute(&db, "UPDATE posts SET author_id = 22, version = version + 1 WHERE title = 'One'");
    assert!(db.post.reload(&mut one).unwrap());
    let author = |post: &mut Post| {
        db.post.entry(&mut *post).reference(|p| p.author).load().unwrap();
        post.author.as_ref().unwrap().name.clone()
    };
    assert_eq!((one.author_id, author(&mut one).as_str()), (Some(22), "Bob"));
    assert_eq!(update_and_save_post(&db, &mut one), 0);

    let transaction = db.begin_transaction().unwrap();
    one.author_id = Some(21);
    assert_eq!((update_and_save_post(&db, &mut one), author(&mut one).as_str()), (1, "Ann"));
    transaction.rollback().unwrap();
    one.author_id = Some(22);
    assert_eq!(author(&mut one), "Bob");
}

/// A rollback puts the owner back into the row, while the program has taken it out of the blog. When it comes back
/// there, this is a change of the program, whatever the row has.
#[test]
fn an_entity_counts_that_comes_back_after_a_rollback() {
    for name in ["Ann", "Bob"] {
        let db = open_with_posts();
        execute(&db, "UPDATE blogs SET owner_id = 21 WHERE name = 'Rust'");
        let mut rust = query!(db.blog.include(|b| b.owner).where_(|b| b.name == "Rust")).single().execute().unwrap();
        if CLONES {
            rust = rust.clone();
        }
        (rust.owner_id, rust.owner) = (None, None);
        let transaction = db.begin_transaction().unwrap();
        assert_eq!(update_and_save(&db, &mut rust), 1);
        transaction.rollback().unwrap();
        rust.owner = Some(query!(db.author.where_(|a| a.name == name)).single().execute().unwrap());
        update_and_save(&db, &mut rust);
        assert_eq!(saved(&db).0[0], format!("Rust of {name} in -"));
        assert_eq!(rust.owner_id, rust.owner.as_ref().map(|owner| owner.id));
    }
}

/// The place in memory tells that the blog is the one that got the posts, and not one from before that, though
/// nothing of what came is still in it. So the new header was taken out of it.
#[test]
fn an_entity_that_was_loaded_is_known_by_its_place() {
    let db = open();
    db.author.add(&author("Ann"));
    db.blog.add(&Blog { owner: Some(author("Bob")), ..blog("Rust", (0..8).map(|number| post(&format!("{number}"))).collect()) });
    db.save_changes().unwrap();
    for (updated, includes) in [(false, false), (false, true), (true, false), (true, true)] {
        db.source().discard_changes();
        let mut rust = if includes { query!(db.blog.include(|b| b.owner)).single().execute().unwrap() } else { alone(&db, "Rust") };
        db.blog.entry(&mut rust).collection(|b| b.posts).load().unwrap();
        if updated {
            db.blog.update(&rust);
        }
        rust.header = Some(Header { text: "New".into(), ..Header::default() });
        db.blog.update(&rust);
        assert_eq!(queued(&db).len(), 1);
        (rust.header, rust.posts) = (None, Vec::new());
        db.blog.update(&rust);
        assert_eq!(queued(&db), [""; 0], "{updated}, {includes}");
    }
}

/// A query of the related rows reads them without loading them into the entity.
#[test]
fn a_navigation_is_a_query_too() {
    let db = open_with_posts();
    let (mut rust, mut zig) = (alone(&db, "Rust"), alone(&db, "Zig"));
    let posts = query!(db.blog.entry(&mut rust).collection(|b| b.posts).query().order_by_descending(|p| p.title));
    assert_eq!(posts.to_sql(&Sqlite).sql, r#"SELECT "id", "blog_id", "author_id", "title", "version" FROM "posts" WHERE "blog_id" IN (?) ORDER BY "title" DESC"#);
    assert_eq!(posts.to_list().unwrap().iter().map(|post| post.title.as_str()).collect::<Vec<_>>(), ["Two", "Three", "One"]);
    assert!(rust.posts.is_empty());
    let count = query!(db.blog.entry(&mut rust).collection(|b| b.posts.where_(|p| p.title != "Two").order_by(|p| p.id).take(1))).query();
    assert_eq!((count.count().execute().unwrap(), count.first().execute().unwrap().title.as_str()), (1, "One"));
    assert_eq!(db.blog.entries([&mut rust, &mut zig]).collection(|b| b.posts).query().count().execute().unwrap(), 4);
    let mut one = alone_post(&db, "One");
    assert_eq!(query!(db.post.entry(&mut one).reference(|p| p.author).query().select(|a| a.name)).to_list().unwrap(), ["Ann"]);
    one.author_id = None;
    let none = db.post.entry(&mut one).reference(|p| p.author).query();
    assert_eq!((none.to_sql(&Sqlite).sql.as_str(), none.count().execute().unwrap()), (r#"SELECT "id", "name" FROM "authors" WHERE 1 = 0"#, 0));
}

/// Without a context, on a connection.
#[test]
fn a_navigation_is_loaded_on_a_connection() {
    let db = open_with_posts();
    let mut rust = query!(db.blog.where_(|b| b.name == "Rust")).as_no_tracking().single().execute().unwrap();
    let connection = db.source().lock();
    query!(Blog::query().entry(&mut rust).collection(|b| b.posts.order_by_descending(|p| p.id).take(2))).load_on(&*connection).unwrap();
    assert_eq!(titles(&rust), ["Three", "Two"]);
    Blog::query().entry(&mut rust).collection(|b| b.posts).load_on(&*connection).unwrap();
    assert_eq!(titles(&rust), ["Three", "Two", "One"]);
    Post::query().entry(&mut rust.posts[2]).reference(|p| p.author).load_on(&*connection).unwrap();
    assert_eq!(rust.posts[2].author.as_ref().unwrap().name, "Ann");
}

#[tokio::test]
async fn a_navigation_is_loaded_on_a_connection_async() {
    let db = open_async().await;
    db.blog.add(&blog("Rust", vec![post("One")]));
    db.save_changes_async().await.unwrap();
    let mut rust = Blog { id: 11, ..Blog::default() };
    Blog::query().entry(&mut rust).collection(|b| b.posts).load_on_async(db.source()).await.unwrap();
    assert_eq!(titles(&rust), ["One"]);
}
