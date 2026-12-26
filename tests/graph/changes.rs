//! Changes of a graph, which `update` finds as `SaveChanges` of Entity Framework detects them.

use super::*;

/// The query of the blog with this name and all that it holds.
macro_rules! whole {
    ($db:expr, $name:expr) => {{
        let include = query!($db.blog.include(|b| b.owner).include(|b| b.theme).include(|b| b.header).include(|b| b.visits).include(|b| b.posts).then_include(|p| p.tags).then_include(|t| t.tag).then_include(|t| t.names));
        let include = query!(include.include(|b| b.posts).then_include(|p| p.author).then_include(|a| a.profile).include(|b| b.posts).then_include(|p| p.comments));
        let name = $name;
        query!(include.where_(|b| b.name == name))
    }};
}

/// The blog with all that it holds, as the query returns it.
pub(super) fn loaded(db: &Db<Blocking>, name: &str) -> Blog {
    whole!(db, name).single().execute().unwrap()
}

/// The same, or a clone of it.
pub(super) fn load(db: &Db<Blocking>, name: &str) -> Blog {
    let blog = loaded(db, name);
    if CLONES { blog.clone() } else { blog }
}

/// The same, which the context does not see.
pub(super) fn stored(db: &Db<Blocking>, name: &str) -> Blog {
    whole!(db, name).as_no_tracking().single().execute().unwrap()
}

/// The blog with its lists in the order of the database.
pub(super) fn sorted(blog: &Blog) -> Blog {
    let mut blog = blog.clone();
    blog.posts.sort_by_key(|post| post.id);
    blog.visits.sort_by(|one, other| one.page.cmp(&other.page));
    for post in &mut blog.posts {
        post.comments.sort_by_key(|comment| comment.id);
        post.tags.sort_by(|one, other| one.tag_name.cmp(&other.tag_name));
    }
    blog
}

/// A database with `blogs`, in a context that knows nothing of them.
pub(super) fn open_with(blogs: &[Blog]) -> Db<Blocking> {
    let db = open();
    db.blog.add_range(blogs);
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

pub(super) fn comment(text: &str) -> Comment {
    Comment { text: text.into(), writer: author(&format!("Writer of {text}")), ..Comment::default() }
}

pub(super) fn update_and_save(db: &Db<Blocking>, blog: &mut Blog) -> usize {
    let updated = db.blog.update(blog);
    let written = db.save_changes().unwrap();
    updated.assign_key(blog);
    written
}

/// Changes the blog of `whole_blog` on every level, and adds to all of them.
fn change_everything(blog: &mut Blog) {
    blog.name = "Changed".into();
    blog.owner.as_mut().unwrap().name = "Eva".into();
    blog.theme.as_mut().unwrap().color = "gray".into();
    blog.header.as_mut().unwrap().text = "Hello".into();
    blog.visits.push(Visit { page: "/new".into(), ..Visit::default() });
    let first = &mut blog.posts[0];
    first.title = "Once more".into();
    first.author.as_mut().unwrap().profile.as_mut().unwrap().bio = "reads".into();
    first.comments[0].writer.name = "Gino".into();
    first.comments[1].text = "Not bad".into();
    first.comments.push(comment("New"));
    first.tags[0].rank = 9;
    let rust = first.tags[0].tag.as_mut().unwrap();
    (rust.color, rust.names[0].text) = ("blue".into(), "Rust".into());
    first.tags[1].tag.as_mut().unwrap().names.push(TagName { text: "SQL".into(), ..TagName::default() });
    first.tags.push(PostTag { rank: 3, tag: Some(tag("zig")), ..PostTag::default() });
    blog.posts.push(Post { author: Some(author("Kim")), comments: vec![comment("Below")], ..post("Third") });
}

/// Ten that changed, and twelve new ones.
const ALL_CHANGES: usize = 22;

#[test]
fn changes_on_every_level_are_saved() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let before = blog.clone();
    db.blog.update(&blog);
    assert!(!db.source().has_changes(), "nothing has changed");
    change_everything(&mut blog);
    let updated = db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), ALL_CHANGES);
    assert!(updated.assign_key(&mut blog));
    assert_eq!(stored(&db, "Changed"), blog);
    let (first, third) = (&blog.posts[0], &blog.posts[2]);
    assert_eq!((first.version, before.posts[0].version, blog.posts[1].version), (2, 1, 1), "only what has changed is written");
    assert_eq!((third.id, third.blog_id, third.author_id, third.comments[0].post_id), (33, 11, third.author.as_ref().map(|kim| kim.id), 33));
    // The program and the context have the same now.
    db.blog.update(&blog);
    assert!(!db.source().has_changes());
}

#[tokio::test]
async fn changes_on_every_level_are_saved_async() {
    let db = open_async().await;
    db.blog.add(&whole_blog());
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    let mut blog = whole!(&db, "Rust").single_async().await.unwrap();
    change_everything(&mut blog);
    let updated = db.blog.update(&blog);
    assert_eq!(db.save_changes_async().await.unwrap(), ALL_CHANGES);
    assert!(updated.assign_key(&mut blog));
    db.source().discard_changes();
    assert_eq!(whole!(&db, "Changed").single_async().await.unwrap(), blog);
}

/// Only the columns that have changed are written.
#[test]
fn an_update_of_a_graph_writes_the_changed_columns() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    blog.posts[0].title = "Changed".into();
    blog.posts[1].comments.push(Comment { writer_id: blog.owner_id.unwrap(), text: "New".into(), ..Comment::default() });
    db.blog.update(&blog);
    let queued: Vec<String> = db.source().pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect();
    let expected = [
        r#"UPDATE "posts" SET "title" = ?, "version" = "version" + 1 WHERE "id" = ? AND "version" = ? RETURNING "version""#,
        r#"INSERT INTO "comments" ("post_id", "writer_id", "text") VALUES (?, ?, ?) RETURNING "id""#,
    ];
    assert_eq!(queued, expected);
}

// Foreign keys and navigations

/// As in Entity Framework, what has changed counts: the navigation, or the foreign key beside it.
#[test]
fn the_side_of_a_relation_that_has_changed_counts() {
    type Change = fn(&mut Post, &dyn Fn(&str) -> Author);
    let cases: [(&str, Change, &str); 8] = [
        ("the foreign key", |post, _| post.author_id = Some(22), "Bob"),
        ("the navigation", |post, find| post.author = Some(find("Bob")), "Bob"),
        ("both", |post, find| (post.author_id, post.author) = (Some(22), Some(find("Bob"))), "Bob"),
        ("both, to different ones", |post, find| (post.author_id, post.author) = (Some(23), Some(find("Bob"))), "Bob"),
        ("a new one, and the foreign key", |post, _| (post.author_id, post.author) = (Some(22), Some(author("Eve"))), "Eve"),
        ("the foreign key, to none", |post, _| post.author_id = None, "-"),
        ("both, to none", |post, _| (post.author_id, post.author) = (None, None), "-"),
        // It may only not have been loaded.
        ("the navigation, to none", |post, _| post.author = None, "Ann"),
    ];
    for (name, change, expected) in cases {
        for alone in [false, true] {
            let db = open();
            db.author.add_range(&["Ann", "Bob", "Cyd"].map(author));
            db.blog.add(&blog("Rust", vec![Post { author_id: Some(21), ..post("First") }]));
            db.save_changes().unwrap();
            db.source().discard_changes();
            let mut rust = load(&db, "Rust");
            assert_eq!(rust.posts[0].author.as_ref().unwrap().name, "Ann");
            let find = |name: &str| query!(db.author.where_(|a| a.name == name)).single().execute().unwrap();
            change(&mut rust.posts[0], &find);
            for round in 0..2 {
                // Another call changes nothing, whether the program has got the keys or not.
                if alone {
                    let updated = db.post.update(&rust.posts[0]);
                    db.save_changes().unwrap();
                    if round == 0 && name.starts_with("a new one") {
                        updated.assign_key(&mut rust.posts[0]);
                    }
                } else {
                    let updated = db.blog.update(&rust);
                    db.save_changes().unwrap();
                    if round == 0 && name.starts_with("a new one") {
                        updated.assign_key(&mut rust);
                    }
                }
                assert_eq!(saved(&db).1, [format!("First in Rust by {expected}")], "{name}, {alone}, {round}");
            }
            assert_eq!(db.author.count().execute().unwrap(), if expected == "Eve" { 4 } else { 3 }, "{name}");
        }
    }
}

#[test]
fn an_entity_moves_with_its_list_or_its_foreign_key() {
    let blogs = [blog("Rust", vec![post("One"), Post { comments: vec![comment("On two")], ..post("Two") }, post("Three")]), blog("Zig", vec![post("Four")])];
    let titles = |db: &Db<Blocking>| saved(db).1;
    // The list of the other blog has it, or both, or only its foreign key says so.
    let moves: [fn(&mut Blog, &mut Blog); 4] = [
        |rust, zig| zig.posts.push(rust.posts.remove(1)),
        |rust, zig| zig.posts.push(rust.posts[1].clone()),
        |rust, _| rust.posts[1].blog_id = 12,
        |rust, zig| rust.posts[1].blog = Some(Box::new(Blog { posts: Vec::new(), ..zig.clone() })),
    ];
    // The order in which the blogs are given does not matter.
    for (index, (of_rust, moves)) in moves.into_iter().flat_map(|moves| [(0, moves), (1, moves)]).enumerate() {
        let db = open_with(&blogs);
        let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
        moves(&mut rust, &mut zig);
        for post in rust.posts.iter_mut().chain(&mut zig.posts).filter(|post| post.title == "Two") {
            post.comments.push(comment(&format!("New {index}")));
        }
        for round in 0..2 {
            let updated = db.blog.update_range(if of_rust == 0 { [&rust, &zig] } else { [&zig, &rust] });
            db.save_changes().unwrap();
            let expected = ["One in Rust by -", "Two in Zig by -", "Three in Rust by -", "Four in Zig by -"];
            assert_eq!(titles(&db), expected, "move {index}, round {round}");
            assert_eq!(query!(db.comment.count()).execute().unwrap(), 2, "move {index}, round {round}");
            updated[of_rust].assign_key(&mut rust);
            updated[1 - of_rust].assign_key(&mut zig);
        }
    }
    // The list counts, whatever the foreign key says.
    let db = open_with(&blogs);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    let go = db.blog.add(&blog("Go", Vec::new()));
    db.save_changes().unwrap();
    zig.posts.push(Post { blog_id: go.key().unwrap(), title: "Moved".into(), ..rust.posts.remove(0) });
    db.blog.update_range([&rust, &zig]);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(titles(&db)[0], "Moved in Zig by -");
}

/// A new post says that it belongs to another blog than the one that has it in its list. The list counts,
/// also when the program passes the same graph again, until the post says something else.
#[test]
fn a_navigation_back_counts_once_it_has_changed() {
    let zig = |id: i64| Some(Box::new(Blog { id, ..blog("Zig", Vec::new()) }));
    for id in [0, 12] {
        for again in [false, true] {
            let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", Vec::new())]);
            let mut rust = load(&db, "Rust");
            rust.posts.push(Post { blog: zig(id), ..post("First") });
            db.blog.update(&rust);
            if again {
                rust.posts[0].title = "Changed".into();
                db.blog.update(&rust);
            }
            assert_eq!(update_and_save(&db, &mut rust), 1);
            assert_eq!(update_and_save(&db, &mut rust), 0);
            assert_eq!(saved(&db), (texts(&["Rust of - in -", "Zig of - in -"]), vec![format!("{} in Rust by -", if again { "Changed" } else { "First" })]));
            rust.posts[0].blog = Some(Box::new(db.blog.find(if id == 0 { 12 } else { 11 }).execute().unwrap().unwrap()));
            assert_eq!(update_and_save(&db, &mut rust), usize::from(id == 0));
            assert_eq!(saved(&db).1[0].contains("in Zig"), id == 0);
        }
    }
    // A new blog is added once more, and what its post says stands for it in any case: a copy, or another one.
    for back in [blog("Go", Vec::new()), Blog { id: 99, ..blog("Other", Vec::new()) }] {
        let db = open();
        let mut go = blog("Go", vec![Post { blog: Some(Box::new(back.clone())), ..post("First") }]);
        go.id = db.blog.add(&go).temporary_key();
        go.posts[0].title = "Changed".into();
        let added = db.blog.add(&go);
        assert_eq!(db.save_changes().unwrap(), 2);
        added.assign_key(&mut go);
        assert_eq!(saved(&db), (texts(&["Go of - in -"]), texts(&["Changed in Go by -"])));
        assert_eq!(go.posts[0].blog.as_ref().unwrap().id, if back.id == 0 { 11 } else { 99 });
        // A post that is there moves to the new blog, and says the same.
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let mut go = blog("Go", load(&db, "Rust").posts);
        go.posts[0].blog = Some(Box::new(back));
        go.id = db.blog.add(&go).temporary_key();
        db.blog.add(&go);
        assert_eq!(db.save_changes().unwrap(), 2);
        assert_eq!(saved(&db), (texts(&["Rust of - in -", "Go of - in -"]), texts(&["First in Go by -"])));
    }
    // The other one is new.
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].blog = Some(Box::new(blog("Go", vec![post("Second")])));
    assert_eq!(update_and_save(&db, &mut rust), 3);
    assert_eq!(saved(&db).1, ["First in Go by -", "Second in Go by -"]);
}

/// The foreign key counts when only that has changed since the last call, also beside an author that waits
/// to be added.
#[test]
fn a_foreign_key_counts_beside_a_waiting_entity() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }]), blog("Zig", vec![Post { author: Some(author("Bob")), ..post("Second") }])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].author = Some(author("Eve"));
    db.blog.update(&rust);
    rust.posts[0].author_id = Some(22);
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["First in Rust by Bob", "Second in Zig by Bob"]);
    // Without the author, the post has the one that it says, or none.
    let mut rust = load(&db, "Rust");
    rust.posts[0].author = Some(author("Lea"));
    rust.posts[0].author_id = None;
    db.blog.update(&rust);
    rust.posts[0].author = None;
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1[0], "First in Rust by -");
}

/// The same for a new post, which still waits: the list counts when it is new there, and then the foreign
/// key when the program changes that.
#[test]
fn a_foreign_key_counts_for_a_waiting_entity() {
    let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", Vec::new())]);
    let mut rust = load(&db, "Rust");
    // At first, the list counts, whatever the post says.
    rust.posts = vec![Post { blog_id: 12, ..post("First") }, post("Second")];
    db.blog.update(&rust);
    assert_eq!(db.source().pending_changes().len(), 2);
    rust.posts[1].blog_id = 12;
    for title in ["Second", "Changed"] {
        rust.posts[1].title = title.into();
        db.blog.update(&rust);
    }
    // Without one, it is in the list again.
    rust.posts.push(Post { blog_id: 0, ..rust.posts[1].clone() });
    for blog_id in [12, 0] {
        rust.posts[2].title = "Third".into();
        rust.posts[2].blog_id = blog_id;
        db.blog.update(&rust);
    }
    assert_eq!(update_and_save(&db, &mut rust), 3);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Changed in Zig by -", "Third in Rust by -"]);
    assert_eq!(rust.posts.iter().map(|post| post.blog_id).collect::<Vec<_>>(), [11, 12, 11]);
    assert_eq!(update_and_save(&db, &mut rust), 0);
}

/// The foreign key of a post changes when that is updated on its own. The blog still has the post in its
/// list, which says nothing new.
#[test]
fn a_foreign_key_counts_after_an_update_on_its_own() {
    for comments in [Vec::new(), vec![comment("Old")]] {
        let db = open_with(&[blog("Rust", vec![Post { comments, ..post("First") }]), blog("Zig", Vec::new())]);
        let mut rust = load(&db, "Rust");
        rust.posts[0].blog_id = 12;
        db.post.update(&rust.posts[0]);
        db.blog.update(&rust);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, ["First in Zig by -"]);
    }
}

/// The program need not write the keys into an entity to pass it on: what it does not have yet is no
/// change.
#[test]
fn a_foreign_key_that_the_program_has_not_received_stays() {
    let db = open_with(&[blog("Rust", vec![post("One")]), blog("Zig", Vec::new())]);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    zig.posts.push(rust.posts.remove(0));
    db.blog.update(&zig);
    // Its `blog_id` is the one of the other blog still.
    assert_eq!(zig.posts[0].blog_id, rust.id);
    for _ in 0..2 {
        zig.posts[0].title += "!";
        db.post.update(&zig.posts[0]);
        db.blog.update(&zig);
        db.save_changes().unwrap();
    }
    assert_eq!(saved(&db).1, ["One!! in Zig by -"]);
    // It has the right one now, which is no change either.
    zig.posts[0].blog_id = zig.id;
    db.post.update(&zig.posts[0]);
    assert!(!db.source().has_changes());

    // Another context moves it back to where the program has it, and `reload` says so.
    let mut zig = load(&db, "Zig");
    let mut rust = load(&db, "Rust");
    rust.posts.push(zig.posts.remove(0));
    db.blog.update(&rust);
    db.save_changes().unwrap();
    db.source().lock().execute_batch("UPDATE posts SET blog_id = 12, version = version + 1").unwrap();
    assert!(db.post.reload(&mut rust.posts[0]).unwrap());
    rust.posts[0].title = "Moved back".into();
    db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    db.blog.update(&rust);
    assert!(!db.source().has_changes());
    assert_eq!(saved(&db).1, ["Moved back in Zig by -"]);
}

/// A post moves to another blog, and back to the one that had it before. The context finds that out when it
/// has seen the first blog without the post, or when the post has got the key of the other one meanwhile.
#[test]
fn an_entity_moves_there_and_back() {
    for case in 0..32 {
        let [both, receives, loads, has_other, saves] = std::array::from_fn(|bit| case >> bit & 1 == 1);
        let context = format!("both: {both}, receives: {receives}, loads: {loads}, has other: {has_other}, saves: {saves}");
        let others = if has_other { vec![post("First"), post("Other")] } else { vec![post("First")] };
        let db = open_with(&[blog("Rust", others), blog("Zig", Vec::new())]);
        let mut blogs = ["Rust", "Zig"].map(|name| load(&db, name));
        let mut in_blogs = Vec::new();
        for (from, to) in [(0, 1), (1, 0), (0, 1), (1, 0)] {
            if loads {
                blogs = ["Rust", "Zig"].map(|name| load(&db, name));
            }
            let position = blogs[from].posts.iter().position(|post| post.title == "First").unwrap();
            let moving = blogs[from].posts.remove(position);
            blogs[to].posts.insert(0, moving);
            let updated = db.blog.update(&blogs[to]);
            if both {
                db.blog.update(&blogs[from]);
            }
            if saves || loads {
                db.save_changes().unwrap();
                if receives {
                    updated.assign_key(&mut blogs[to]);
                }
            }
            in_blogs.push(saved(&db).1[0].clone());
        }
        db.save_changes().unwrap();
        in_blogs.push(saved(&db).1[0].clone());
        let [rust, zig] = ["First in Rust by -", "First in Zig by -"];
        let expected = match (saves || loads, both || loads || (receives && saves)) {
            (true, true) => [zig, rust, zig, rust, rust],
            (false, true) => [rust; 5],
            // The first blog is as it was before, like an old copy of it, which takes nothing back.
            (true, false) => [zig; 5],
            (false, false) => [rust, rust, rust, rust, zig],
        };
        assert_eq!(in_blogs, expected, "{context}");
    }
}

/// A comment moves from one post of a blog to the other, and back. The first post is given on its own then.
#[test]
fn an_entity_moves_within_a_graph_and_back() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }, post("Second")])]);
    let mut rust = load(&db, "Rust");
    for (from, to) in [(0, 1), (1, 0)] {
        let moving = rust.posts[from].comments.remove(0);
        rust.posts[to].comments.push(moving);
        if to == 1 {
            db.blog.update(&rust);
        } else {
            db.post.update(&rust.posts[0]);
        }
    }
    db.save_changes().unwrap();
    assert_eq!(query!(db.comment.select(|c| c.post_id)).to_list().unwrap(), [31]);
}

/// A new tag comes with the first of the posts that have it. It stays as long as another one has it, and
/// leaves with the last.
#[test]
fn a_new_entity_leaves_with_the_last_one_that_needs_it() {
    let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", Vec::new())]);
    let mut blogs = ["Rust", "Zig"].map(|name| load(&db, name));
    blogs[0].posts.push(tagged("First", &["new"]));
    db.blog.update(&blogs[0]);
    let moving = blogs[0].posts.remove(0);
    blogs[1].posts.push(moving);
    db.blog.update(&blogs[1]);
    db.blog.update(&blogs[0]);
    assert_eq!(db.source().pending_changes().len(), 4);
    blogs[1].posts.clear();
    db.blog.update(&blogs[1]);
    assert!(!db.source().has_changes(), "{:?}", db.source().pending_changes());

    // The same in a new blog, next to a change that holds nothing.
    db.author.add(&author("Eve"));
    db.save_changes().unwrap();
    let mut eve = db.author.find(21).execute().unwrap().unwrap();
    eve.name = "Eva".into();
    db.author.update(&eve);
    let mut go = blog("Go", vec![tagged("First", &["new"]), tagged("Second", &["new"])]);
    for expected in [8, 6, 2] {
        go.id = db.blog.add(&go).temporary_key();
        assert_eq!(db.source().pending_changes().len(), expected);
        // The first one goes, which brought the tag.
        go.posts = go.posts.split_off(go.posts.len().min(1));
    }
}

/// Nothing says whether an entity that a navigation lacks was taken out of it, or was never loaded.
#[test]
fn an_entity_that_is_missing_stays_in_the_database() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    (blog.owner, blog.theme, blog.header) = (None, None, None);
    blog.posts[0].comments = Vec::new();
    let posts = std::mem::take(&mut blog.posts);
    db.blog.update(&blog);
    assert!(!db.source().has_changes());
    db.post.update(&posts[0]);
    assert!(!db.source().has_changes());
}

// Copies

/// An author is at two places, in two graphs. What has changed at one of them is not taken back by the copy
/// at the other, though a change makes that more like the first one.
#[test]
fn copies_are_told_apart_by_their_places() {
    let db = open();
    db.author.add(&author("Eve"));
    let by_eve = |title: &str| Post { author_id: Some(21), ..post(title) };
    db.blog.add_range(&[Blog { owner_id: Some(21), ..blog("Rust", Vec::new()) }, blog("Zig", vec![by_eve("First")])]);
    db.save_changes().unwrap();
    db.source().discard_changes();
    let read = |name: &str| query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts).then_include(|p| p.author).where_(|b| b.name == name));
    let (mut rust, mut zig) = (read("Rust").single().execute().unwrap(), read("Zig").single().execute().unwrap());
    let owner = rust.owner.as_mut().unwrap();
    owner.name = "Eva".into();
    owner.written.push(Post { blog_id: 11, ..post("Second") });
    db.blog.update(&rust);
    zig.posts[0].author.as_mut().unwrap().written.push(Post { blog_id: 11, ..post("Third") });
    db.blog.update(&zig);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(saved(&db), (texts(&["Rust of Eva in -", "Zig of - in -"]), texts(&["First in Zig by Eva", "Second in Rust by Eva", "Third in Rust by Eva"])));
}

/// Two blogs have a copy of a new tag each. The context inserts one of them, and the other one does not get
/// the keys of what it holds, also when the first one has left before the save.
#[test]
fn a_copy_of_a_new_entity_needs_no_keys() {
    let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", vec![post("First")])]);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    rust.posts.push(tagged("Second", &["new"]));
    zig.posts[0].tags = tagged("", &["new"]).tags;
    db.blog.update(&rust);
    let updated = db.blog.update(&zig);
    db.blog.update(&rust);
    rust.posts.clear();
    db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 3);
    updated.assign_key(&mut zig);
    assert_eq!(zig.posts[0].tags[0].tag.as_ref().unwrap().names[0].id, 0);
    assert_eq!(update_and_save(&db, &mut zig), 0);
    assert_eq!(query!(db.tag_name.count()).execute().unwrap(), 1);
}

/// An entity that the program loaded before another copy changed the row does not take that back.
#[test]
fn an_old_copy_in_a_graph_takes_back_no_change() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let mut post = db.post.find(31).execute().unwrap().unwrap();
    post.title = "Changed elsewhere".into();
    db.post.update(&post);
    let mut gina = query!(db.author.where_(|a| a.name == "Gina")).single().execute().unwrap();
    gina.name = "Gina B.".into();
    db.author.update(&gina);
    db.save_changes().unwrap();
    // The program may need the posts for something else meanwhile, and put them back in another order.
    let mut posts = std::mem::take(&mut blog.posts);
    blog.name = "Between".into();
    assert_eq!(update_and_save(&db, &mut blog), 1);
    posts.reverse();
    blog.posts = posts;
    assert_eq!(update_and_save(&db, &mut blog), 0);
    blog.posts.reverse();
    blog.name = "Changed".into();
    blog.posts[0].comments[0].text = "Changed".into();
    assert_eq!(update_and_save(&db, &mut blog), 2);
    assert_eq!((blog.posts[0].title.as_str(), stored(&db, "Changed").posts[0].title.as_str()), ("First", "Changed elsewhere"));
    assert_eq!(stored(&db, "Changed").posts[0].comments[0].writer.name, "Gina B.");
    // Its own change counts, and the others of the row stay.
    blog.posts[0].author_id = None;
    assert_eq!(update_and_save(&db, &mut blog), 1);
    let first = &stored(&db, "Changed").posts[0];
    assert_eq!((first.title.as_str(), first.author_id, first.version), ("Changed elsewhere", None, 3));
}

/// The program takes the posts out of one copy of the blog and puts them into another one, which a query
/// returned without them, or lacks an author for a while. They are compared with what they were.
#[test]
fn entities_are_known_after_they_were_missing() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }, post("Second")])]);
    let mut graph = load(&db, "Rust");
    let mut first = db.post.find(31).execute().unwrap().unwrap();
    first.title = "Changed elsewhere".into();
    db.post.update(&first);
    db.save_changes().unwrap();
    let mut rust = db.blog.find(11).execute().unwrap().unwrap();
    rust.posts = std::mem::take(&mut graph.posts);
    rust.posts[1].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["Changed elsewhere in Rust by Ann", "Changed in Rust by -"]);
    let mut ann = rust.posts[0].author.take().unwrap();
    assert_eq!(update_and_save(&db, &mut rust), 0);
    ann.name = "Anna".into();
    rust.posts[0].author = Some(ann);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1[0], "Changed elsewhere in Rust by Anna");
}

/// Other queries return the blog again and again, without its posts. The graph is still known, also with an
/// old copy of a post.
#[test]
fn a_graph_is_known_after_many_other_queries() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    for number in 0..6 {
        let mut found = db.blog.find(11).execute().unwrap().unwrap();
        found.name = format!("Name {number}");
        db.blog.update(&found);
        let mut first = db.post.find(31).execute().unwrap().unwrap();
        first.title = format!("Title {number}");
        db.post.update(&first);
        db.save_changes().unwrap();
    }
    rust.posts[1].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(saved(&db), (texts(&["Rust of - in -"]), texts(&["Title 5 in Rust by -", "Changed in Rust by -"])));
}

/// Posts leave the list for a while, and others change them meanwhile. They take nothing back when they come
/// back, and neither does a handle from the time without them.
#[test]
fn entities_are_known_when_they_come_back() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second"), post("Third")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[1].title = "Second, too".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    let away = std::mem::take(&mut rust.posts);
    let updated = db.blog.update(&rust);
    for (id, title) in [(32, "Second one"), (33, "Third one"), (32, "Second post"), (33, "Third post")] {
        let mut found = db.post.find(id).execute().unwrap().unwrap();
        found.title = title.into();
        db.post.update(&found);
        db.save_changes().unwrap();
    }
    rust.posts.extend(away);
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Second post in Rust by -", "Third post in Rust by -"]);
    // The program has got the new version, and the title is as it was.
    let post = &mut rust.posts[1];
    for title in ["Changed", "Second, too"] {
        assert!(db.post.reload(post).unwrap());
        post.title = title.into();
        db.post.update(post);
        db.save_changes().unwrap();
    }
    assert!(db.post.reload(post).unwrap());
    updated.assign_key(&mut rust);
    assert_eq!(rust.posts[1].version, 6);
}

/// A later query returned the blog without the author of its post, and with another header. When the author
/// changes in the older copy, that is not taken for the later one, whose header it does not have.
#[test]
fn a_copy_is_known_when_an_author_changes() {
    for new_author in [Some("Bob"), None] {
        let header = Header { text: "Old".into(), ..Header::default() };
        let db = open_with(&[Blog { header: Some(header), ..blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }]) }]);
        db.author.add(&author("Bob"));
        db.save_changes().unwrap();
        let mut rust = load(&db, "Rust");
        db.source().lock().execute_batch("UPDATE headers SET text = 'Changed elsewhere'").unwrap();
        query!(db.blog.include(|b| b.posts).include(|b| b.header)).to_list().unwrap();
        rust.posts[0].author = query!(db.author.where_(|a| Some(a.name) == new_author)).first_or_default().execute().unwrap();
        if new_author.is_none() {
            rust.posts[0].author_id = None;
        }
        assert_eq!(update_and_save(&db, &mut rust), 1);
        assert_eq!(saved(&db).1, [format!("First in Rust by {}", new_author.unwrap_or("-"))]);
        assert_eq!(stored(&db, "Rust").header.unwrap().text, "Changed elsewhere");
    }
}

/// The program adds posts to the older copy of the blog, and takes them out before the save. It is the same
/// copy still, although it is as it was before the header changed in the later one.
#[test]
fn a_copy_is_known_when_new_entities_leave_it() {
    let header = Header { text: "Old".into(), ..Header::default() };
    let db = open_with(&[Blog { header: Some(header), ..blog("Rust", vec![post("First")]) }]);
    let mut rust = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE headers SET text = 'Changed elsewhere'").unwrap();
    load(&db, "Rust");
    rust.posts.extend([post("Second"), post("Third")]);
    db.blog.update(&rust);
    rust.posts.truncate(1);
    assert_eq!(update_and_save(&db, &mut rust), 0);
    assert_eq!(stored(&db, "Rust").header.unwrap().text, "Changed elsewhere");
}

/// The blog of a post is given on its own, and then another copy of it with a new owner. The one that is
/// still in the post never had that one, and does not take it away.
#[test]
fn a_copy_does_not_lose_what_another_one_got() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut first = query!(db.post.include(|p| p.blog)).single().execute().unwrap();
    first.blog.as_mut().unwrap().name = "Changed".into();
    db.blog.update(first.blog.as_ref().unwrap());
    db.save_changes().unwrap();
    let mut copy = db.blog.find(11).execute().unwrap().unwrap();
    copy.owner = Some(author("Eve"));
    db.blog.update(&copy);
    db.post.update(&first);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).0, ["Changed of Eve in -"]);
}

/// Two copies of the blog are given in turns, and only the older one has a post that has moved since.
#[test]
fn copies_are_given_in_turns() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")]), blog("Zig", Vec::new())]);
    let old = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE posts SET blog_id = 12 WHERE id = 32").unwrap();
    let new = load(&db, "Rust");
    assert_eq!(load(&db, "Zig").posts.len(), 1);
    for blog in [&old, &new, &old, &new, &old] {
        db.blog.update(blog);
        assert_eq!(db.save_changes().unwrap(), 0);
    }
    assert_eq!(saved(&db).1, ["First in Rust by -", "Second in Zig by -"]);
}

/// A post is updated on its own with a new comment, which it lacks when the blog is updated. It is the same
/// post, and gets its new version from there.
#[test]
fn a_new_entity_that_leaves_makes_no_other_copy() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].title = "Changed".into();
    rust.posts[0].comments.push(comment("New"));
    db.post.update(&rust.posts[0]);
    rust.posts[0].comments.clear();
    update_and_save(&db, &mut rust);
    assert_eq!((saved(&db).1, rust.posts[0].version), (texts(&["Changed in Rust by -"]), 2));
}

/// One copy of the blog has lost a post to another blog. A copy from before that still has it, which takes
/// it back no more than it takes back a title.
#[test]
fn an_old_list_takes_no_entity_back() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")]), blog("Zig", Vec::new())]);
    let mut old = load(&db, "Rust");
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    zig.posts.push(rust.posts.remove(0));
    db.blog.update_range([&zig, &rust]);
    db.save_changes().unwrap();
    old.name = "Changed".into();
    assert_eq!(update_and_save(&db, &mut old), 1);
    assert_eq!(saved(&db).1, ["First in Zig by -", "Second in Changed by -"]);
}

/// A post changes in another blog before it comes back. The first blog is still the same copy, and not one
/// from before the post was there.
#[test]
fn a_changed_entity_comes_back_to_the_same_copy() {
    let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new())]);
    load(&db, "Rust");
    db.source().lock().execute_batch("INSERT INTO posts (blog_id, title, version) VALUES (11, 'Second', 1); INSERT INTO visits VALUES (11, '/')").unwrap();
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    zig.posts.push(rust.posts.remove(1));
    db.blog.update(&rust);
    assert_eq!(update_and_save(&db, &mut zig), 1);
    zig.posts[0].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut zig), 1);
    rust.posts.push(zig.posts.remove(0));
    db.blog.update(&zig);
    // The visit is no new one.
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Changed in Rust by -"]);
}

/// Another copy of a post has a new comment like the one that this copy gets later. That does not make it
/// the same one, since they have other titles.
#[test]
fn copies_are_told_apart_though_they_get_the_same() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    let mut found = db.post.find(31).execute().unwrap().unwrap();
    found.title = "Changed elsewhere".into();
    found.comments.push(comment("New"));
    db.post.update(&found);
    rust.posts[0].comments.push(comment("New"));
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["Changed elsewhere in Rust by -"]);
}

/// The program loads the graph twice, and passes on the copy from before the changes of others. The blog
/// itself counts as it is given.
#[test]
fn an_old_graph_takes_back_no_change_of_its_entities() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut old = load(&db, "Rust");
    let mut other = db.blog.find(11).execute().unwrap().unwrap();
    other.name = "Renamed".into();
    db.blog.update(&other);
    let mut first = db.post.find(31).execute().unwrap().unwrap();
    first.title = "Changed elsewhere".into();
    db.post.update(&first);
    db.save_changes().unwrap();
    let new = load(&db, "Renamed");
    old.posts[1].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut old), 2);
    assert_eq!(saved(&db), (texts(&["Rust of - in -"]), texts(&["Changed elsewhere in Rust by -", "Changed in Rust by -"])));
    // The new copy says the same as before, and so it takes back the name alone.
    db.blog.update(&new);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1[1], "Changed in Renamed by -");
}

/// The entities of a graph are updated in it and on their own, in any order.
#[test]
fn an_entity_is_updated_in_its_graph_and_on_its_own() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let rows = |db: &Db<Blocking>| {
        let first = stored(db, "Rust").posts.remove(0);
        (first.title, first.author.map(|author| author.name), first.comments.iter().map(|comment| comment.text.clone()).collect::<Vec<_>>())
    };
    let expected = |title: &str, author: &str, comments: &[&str]| (title.to_owned(), Some(author.to_owned()), texts(comments));

    blog.posts[0].title = "Alone".into();
    blog.posts[0].author = Some(author("Eve"));
    blog.posts[0].comments.push(comment("New"));
    let updated = db.post.update(&blog.posts[0]);
    db.save_changes().unwrap();
    updated.assign_key(&mut blog.posts[0]);
    assert_eq!(rows(&db), expected("Alone", "Eve", &["Good", "Bad", "New"]));
    // The graph was loaded before that.
    blog.posts[0].author.as_mut().unwrap().name = "Eva".into();
    blog.posts[0].comments[2].text = "Newer".into();
    assert_eq!(update_and_save(&db, &mut blog), 2);
    assert_eq!(rows(&db), expected("Alone", "Eva", &["Good", "Bad", "Newer"]));
    // Another copy of the post, and the graph after it.
    let mut copy = query!(db.post.include(|p| p.comments).where_(|p| p.id == 31)).single().execute().unwrap();
    copy.comments[0].text = "Better".into();
    db.post.update(&copy);
    db.save_changes().unwrap();
    blog.posts[0].title = "Together".into();
    assert_eq!(update_and_save(&db, &mut blog), 1);
    assert_eq!(rows(&db), expected("Together", "Eva", &["Better", "Bad", "Newer"]));
}

/// A post is updated on its own, and one of its values is set back in the blog. That is as near to what the
/// blog had as to the last update, which is what counts.
#[test]
fn an_entity_goes_on_from_its_last_update() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    (rust.posts[0].title, rust.posts[0].author_id) = ("Changed".into(), Some(22));
    db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    rust.posts[0].title = "First".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Ann"]);
}

/// The same, when the blog has been given in between, which changed nothing then.
#[test]
fn a_value_is_set_back_after_an_update_without_a_change() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts[0].author_id = Some(22);
    db.post.update(&rust.posts[0]);
    db.blog.update(&rust);
    rust.posts[0].author_id = None;
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["First in Rust by -"]);
}

/// The same post is updated on its own and in its blog, before it moves to another one. The context knows
/// it as one copy, and not as two of which the first one never moved.
#[test]
fn an_entity_is_one_copy_on_its_own_and_in_its_graph() {
    // At first, it has another author, or nothing has changed.
    for author_id in [Some(21), None] {
        let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", vec![post("First")])]);
        db.author.add_range(&["Ann", "Bob"].map(author));
        db.save_changes().unwrap();
        let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
        zig.posts[0].author_id = author_id;
        db.post.update(&zig.posts[0]);
        db.blog.update(&zig);
        zig.posts[0].title = "Changed".into();
        db.blog.update(&zig);
        rust.posts.push(zig.posts.remove(0));
        rust.posts[0].comments.push(comment("New"));
        db.blog.update_range([&rust, &zig]);
        rust.posts[0].comments.clear();
        (rust.posts[0].title, rust.posts[0].author_id) = ("First".into(), Some(22));
        db.post.update(&rust.posts[0]);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, ["First in Rust by Bob"], "{author_id:?}");
    }
}

/// The same for a post that has been in another blog before it came back.
#[test]
fn an_entity_is_one_copy_when_it_has_come_back() {
    let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new())]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut blogs = ["Rust", "Zig"].map(|name| load(&db, name));
    for (from, to) in [(0, 1), (1, 0)] {
        let moving = blogs[from].posts.remove(0);
        blogs[to].posts.push(moving);
        db.blog.update_range([&blogs[to], &blogs[from]]);
    }
    blogs[0].posts[0].author_id = Some(21);
    db.blog.update(&blogs[0]);
    (blogs[0].posts[0].author_id, blogs[0].posts[0].title) = (None, "Changed".into());
    db.post.update(&blogs[0].posts[0]);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["Changed in Rust by -"]);
}

/// Two copies of a post have the same columns, but only one was loaded with its comments. That tells which
/// one is updated.
#[test]
fn a_copy_is_known_by_what_it_holds() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Eve")), comments: vec![comment("Old")], ..post("First") }])]);
    let mut rust = load(&db, "Rust");
    assert_eq!(query!(db.author.include(|a| a.written)).to_list().unwrap()[0].written.len(), 1);
    rust.posts[0].author = Some(author("Ann"));
    let updated = db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust.posts[0]);
    // The author came with the post, so its changes count.
    rust.posts[0].author.as_mut().unwrap().name = "Anna".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Anna"]);
}

/// The program has three copies of the post: the one in the blog, which it has updated on its own, and
/// another one that it found later.
#[test]
fn an_entity_of_a_graph_is_known_by_its_last_update() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].title = "Alone".into();
    db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    let mut found = db.post.find(31).execute().unwrap().unwrap();
    found.title = "Found".into();
    db.post.update(&found);
    db.save_changes().unwrap();
    rust.posts[1].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["Found in Rust by -", "Changed in Rust by -"]);
}

/// One graph has a post twice: in the list of the blog, and in the one of its owner.
#[test]
fn a_graph_can_have_two_copies_of_an_entity() {
    let db = open();
    db.author.add(&author("Eve"));
    db.blog.add(&Blog { owner_id: Some(21), ..blog("Rust", vec![Post { author_id: Some(21), ..post("First") }]) });
    db.save_changes().unwrap();
    db.source().discard_changes();
    let read = || query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts)).single().execute().unwrap();
    let mut rust = read();
    rust.posts[0].comments.push(comment("In the blog"));
    db.blog.update(&rust);
    // The copy of the author has no comment, and it takes none back.
    db.author.update(rust.owner.as_ref().unwrap());
    assert_eq!(db.source().pending_changes().len(), 2);
    rust.owner.as_mut().unwrap().written[0].title = "Changed".into();
    db.blog.update(&rust);
    let updated = db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 3);
    updated.assign_key(&mut rust);
    assert_eq!((rust.posts[0].comments[0].id, saved(&db).1), (41, texts(&["Changed in Rust by Eve"])));
    // The other copy still says "First".
    db.blog.update(&rust);
    assert!(!db.source().has_changes());
    let copy = rust.posts[0].clone();
    rust.owner.as_mut().unwrap().written[0].comments.extend(copy.comments);
    db.blog.update(&rust);
    assert!(!db.source().has_changes());
}

#[test]
fn a_value_can_be_set_back() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let author = blog.posts[0].author_id;
    for (title, author_id) in [("Changed", None), ("First", author), ("Changed", None), ("First", author)] {
        (blog.posts[0].title, blog.posts[0].author_id) = (title.into(), author_id);
        assert_eq!(update_and_save(&db, &mut blog), 1);
        let first = &stored(&db, "Rust").posts[0];
        assert_eq!((first.title.as_str(), first.author_id), (title, author_id));
    }
    // Before the save, too.
    for title in ["Changed", "First"] {
        blog.posts[0].title = title.into();
        db.blog.update(&blog);
    }
    db.save_changes().unwrap();
    assert_eq!(stored(&db, "Rust").posts[0].title, "First");
}

/// An entity that the program takes from elsewhere only gives its key. What it changes there later counts.
#[test]
fn an_entity_from_elsewhere_only_gives_its_key() {
    let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
    let mut zig = load(&db, "Zig");
    let mut finn = query!(db.author.where_(|a| a.name == "Finn")).single().execute().unwrap();
    finn.name = "Not saved".into();
    finn.written = vec![Post { blog_id: zig.id, ..post("Not added") }];
    zig.posts[0].author = Some(finn);
    zig.owner = Some(Author { id: 99, ..author("Nobody") });
    db.blog.update(&zig);
    assert_eq!(db.source().pending_changes().iter().map(|change| change.table()).collect::<Vec<_>>(), ["blogs", "posts"]);
    // The author with the key 99 is not there.
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    zig.owner = None;
    zig.owner_id = None;
    assert_eq!(update_and_save(&db, &mut zig), 1);
    assert_eq!(stored(&db, "Zig").posts[0].author.as_ref().unwrap().name, "Finn");
    assert_eq!(update_and_save(&db, &mut zig), 0);

    let finn = zig.posts[0].author.as_mut().unwrap();
    finn.name = "Saved".into();
    finn.written.push(Post { blog_id: 11, ..post("Added") });
    assert_eq!(update_and_save(&db, &mut zig), 2);
    assert_eq!((stored(&db, "Zig").posts[0].author.as_ref().unwrap().name.as_str(), db.post.count().execute().unwrap()), ("Saved", 4));
}

// Unknown graphs

/// As in Entity Framework, an entity with a generated key that the context does not know has a row, and
/// one with a key of the program is new.
#[test]
fn an_unknown_graph_is_written_as_a_whole() {
    let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
    let mut blog = stored(&db, "Rust");
    (blog.name, blog.posts[1].title) = ("Changed".into(), "Changed".into());
    blog.posts[0].tags.clear();
    (blog.theme, blog.visits) = (None, Vec::new());
    // It says that it belongs to another blog.
    let mut third = stored(&db, "Zig").posts.remove(0);
    third.title = "Moved".into();
    blog.posts.extend([third, Post { tags: vec![PostTag { rank: 4, tag: Some(tag("go")), ..PostTag::default() }], ..post("New") }]);
    // An entity that others refer to is only written on its own.
    blog.owner.as_mut().unwrap().name = "Not saved".into();
    let updated = db.blog.update(&blog);
    let queued = db.source().pending_changes();
    let written = |sql: &str, table: &str| queued.iter().filter(|change| change.table() == table && change.to_sql(&Sqlite).sql.starts_with(sql)).count();
    let counts = ["blogs", "posts", "comments", "headers"].map(|table| written("UPDATE", table));
    assert_eq!((counts, written("INSERT", "posts"), written("INSERT", "post_tags"), queued.len()), ([1, 3, 2, 1], 1, 1, 11));
    assert_eq!(db.save_changes().unwrap(), 11);
    updated.assign_key(&mut blog);
    let read = stored(&db, "Changed");
    assert_eq!(read.posts.iter().map(|post| (post.id, post.title.as_str())).collect::<Vec<_>>(), [(31, "First"), (32, "Changed"), (33, "Moved"), (34, "New")]);
    assert_eq!((read.owner.unwrap().name.as_str(), &read.posts[3], read.posts[2].version), ("Eve", &blog.posts[3], 2));

    // A key that the program chose may be there.
    db.source().discard_changes();
    let mut first = stored(&db, "Changed").posts.remove(0);
    first.tags[0].tag = None;
    db.post.update(&first);
    assert!(violates(db.save_changes(), "UNIQUE"));
}

/// Below a new entity of a graph that is there, too: only `add` takes a generated key for a new one.
#[test]
fn an_unknown_entity_moves_to_a_new_one() {
    let db = open_with(&[whole_blog(), blog("Zig", Vec::new())]);
    let mut zig = load(&db, "Zig");
    zig.posts.push(Post { comments: vec![Comment { id: 42, writer_id: 21, text: "Moved".into(), ..Comment::default() }], ..post("New") });
    assert_eq!(update_and_save(&db, &mut zig), 2);
    assert_eq!(query!(db.comment.order_by(|c| c.id).select(|c| (c.text, c.post_id))).to_list().unwrap(), [("Good".to_owned(), 31), ("Moved".to_owned(), 33)]);
}

/// The one with the key does not exist.
#[test]
fn an_unknown_entity_without_a_row_is_a_conflict() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(Post { id: 99, ..post("Nowhere") });
    db.blog.update(&rust);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { sql }) if sql.starts_with(r#"UPDATE "posts" SET"#)));
    // As a part of a new entity, it is new.
    db.source().discard_changes();
    db.blog.add(&Blog { id: 0, name: "Zig".into(), ..rust });
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).1, ["Nowhere in Zig by -"]);
}

// More than one call before the save

/// A new post takes the place of another one that waits, whose foreign key was set beside another author.
/// That it has none itself is no change, and so its own author counts.
#[test]
fn a_new_entity_in_the_place_of_another_keeps_its_navigation() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts = vec![Post { author: Some(author("Bob")), author_id: Some(21), ..post("First") }];
    db.blog.update(&rust);
    rust.posts = vec![Post { author: Some(author("Cyd")), ..post("Second") }];
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(saved(&db).1, ["Second in Rust by Cyd"]);
}

/// Of two new posts, the second one comes first now, and the other one has another title and no comment.
/// Each is found by what it was, so that the navigation of the new one is no change of the other's.
#[test]
fn new_entities_are_found_by_what_they_were() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    let first = Post { author: Some(author("Bob")), author_id: Some(21), comments: vec![comment("New")], ..post("First") };
    rust.posts = vec![first];
    db.blog.update(&rust);
    rust.posts[0].title = "Second".into();
    rust.posts[0].comments.clear();
    rust.posts.insert(0, Post { author: Some(author("Cyd")), ..post("First") });
    assert_eq!(update_and_save(&db, &mut rust), 4);
    assert_eq!(saved(&db).1, ["First in Rust by Cyd", "Second in Rust by Bob"]);
}

/// The same in the list of an author, where one post that waits has got the foreign key of another author.
/// The new one before it still belongs to the author of the list.
#[test]
fn a_new_entity_does_not_get_the_foreign_key_of_another() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    db.author.add_range(&["Ann", "Bob"].map(author));
    db.save_changes().unwrap();
    let mut ann = db.author.find(21).execute().unwrap().unwrap();
    ann.written.push(Post { blog_id: 11, ..post("First") });
    db.author.update(&ann);
    ann.written[0].author_id = Some(22);
    db.author.update(&ann);
    ann.written[0].title = "Changed".into();
    ann.written.insert(0, Post { blog_id: 11, ..post("Second") });
    db.author.update(&ann);
    assert_eq!(db.save_changes().unwrap(), 2);
    let mut posts = saved(&db).1;
    posts.sort_unstable();
    assert_eq!(posts, ["Changed in Rust by Bob", "Second in Rust by Ann"]);
}

/// The same with a new one behind it, which is as much like what the first one was. A list mostly keeps its
/// order, and that the first one now refers to another author does not make it a new one.
#[test]
fn a_new_entity_leaves_the_author_whose_list_it_is_in() {
    let give: [fn(&mut Post); 3] = [|post| post.author_id = Some(22), |post| post.author = Some(author("Cyd")), |post| post.author = Some(Author { id: 22, ..author("Bob") })];
    for (index, give) in give.into_iter().enumerate() {
        let db = open_with(&[blog("Rust", Vec::new())]);
        db.author.add_range(&["Ann", "Bob"].map(author));
        db.save_changes().unwrap();
        let mut ann = db.author.find(21).execute().unwrap().unwrap();
        ann.written.push(Post { blog_id: 11, ..post("First") });
        db.author.update(&ann);
        ann.written[0].title = "Changed".into();
        give(&mut ann.written[0]);
        ann.written.push(Post { blog_id: 11, ..post("Second") });
        db.author.update(&ann);
        db.save_changes().unwrap();
        let author = if index == 1 { "Cyd" } else { "Bob" };
        assert_eq!(saved(&db).1, [format!("Changed in Rust by {author}"), "Second in Rust by Ann".into()], "author {index}");
    }
}

/// A copy of a comment of another post comes into the list, before or behind one that waits and has changed.
/// The copy is new there, so that it belongs to this post, whatever its foreign key says.
#[test]
fn a_copy_of_another_entity_is_new_in_a_list() {
    for position in [0, 1] {
        let db = open_with(&[blog("Rust", vec![post("First"), Post { comments: vec![comment("Old")], ..post("Second") }])]);
        db.author.add(&author("Bob"));
        db.save_changes().unwrap();
        let mut rust = load(&db, "Rust");
        rust.posts[0].comments.push(Comment { writer_id: 22, text: "New".into(), ..Comment::default() });
        db.blog.update(&rust);
        rust.posts[0].comments[0].text = "Changed".into();
        let copy = Comment { id: 0, writer: Author::default(), ..rust.posts[1].comments[0].clone() };
        rust.posts[0].comments.insert(position, copy);
        assert_eq!(update_and_save(&db, &mut rust), 2);
        assert_eq!(query!(db.comment.order_by(|c| c.id).select(|c| c.post_id)).to_list().unwrap(), [32, 31, 31], "position {position}");
    }
}

/// A new post gets an author, loses that one again, gets the foreign key of another one, and then the first
/// author once more. That is a change of the navigation, so it counts.
#[test]
fn a_new_entity_gets_the_same_author_again() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    db.author.add_range(&["Ann", "Bob"].map(author));
    db.save_changes().unwrap();
    let ann = db.author.find(21).execute().unwrap().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts.push(post("First"));
    for (author_id, author) in [(None, Some(ann.clone())), (None, None), (Some(22), None), (Some(22), Some(ann))] {
        (rust.posts[0].author_id, rust.posts[0].author) = (author_id, author);
        db.blog.update(&rust);
    }
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Ann"]);
}

/// A new comment is just what the one before it was, which now has the foreign key of another post.
#[test]
fn a_new_entity_is_what_another_one_was() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    let same = Comment { writer_id: 21, text: "Same".into(), ..Comment::default() };
    rust.posts[0].comments.push(same.clone());
    db.blog.update(&rust);
    rust.posts[0].comments[0].post_id = 32;
    rust.posts[0].comments.push(same);
    assert_eq!(update_and_save(&db, &mut rust), 2);
    assert_eq!(query!(db.comment.order_by(|c| c.id).select(|c| c.post_id)).to_list().unwrap(), [32, 31]);
}

/// New nodes have no keys, so the context finds out which one each is: as little as possible has changed.
#[test]
fn a_new_entity_is_known_by_what_it_was() {
    /// Its name, its foreign key, the name of a new node in its navigation, and that of a new one below it.
    type Child = (&'static str, Option<i64>, Option<&'static str>, Option<&'static str>);
    /// The lists of the calls, and the parents after the save.
    type Case = (&'static str, Vec<Vec<Child>>, &'static [Option<&'static str>]);
    let one = |name: &'static str| -> Child { (name, None, None, None) };
    let with = |name: &'static str, parent_id: i64| -> Child { (name, Some(parent_id), None, None) };
    let new = |name: &'static str, parent_id: Option<i64>| -> Child { (name, parent_id, Some("New"), None) };
    let above = |name: &'static str, parent_id: Option<i64>| -> Child { (name, parent_id, None, Some("Below")) };
    let cases: [Case; 9] = [
        ("the name tells more than the foreign key", vec![vec![with("a", 1)], vec![with("b", 1), one("a")]], &[Some("Root"), None]),
        ("without a parent, it gets another name", vec![vec![with("a", 1)], vec![one("a")], vec![one("b")]], &[None]),
        ("another one for one with a foreign key", vec![vec![one("a")], vec![with("a", 2)], vec![one("b")]], &[Some("Root")]),
        ("another one for one with a navigation", vec![vec![one("a")], vec![new("a", None)], vec![one("b")]], &[Some("Root")]),
        ("one leaves, and the other one gets another name", vec![vec![one("a"), with("b", 1)], vec![with("a", 2), one("b")], vec![one("c")]], &[None]),
        ("only the navigation tells the two apart", vec![vec![with("a", 2), one("a")], vec![with("a", 2), new("a", None)], vec![with("a", 2), new("a", Some(2))], vec![new("a", Some(2))]], &[Some("Second")]),
        ("only the order tells the two apart", vec![vec![with("a", 1), one("a")], vec![one("a"), one("a")], vec![one("c"), one("a"), one("b")]], &[None, Some("Root"), Some("Root")]),
        ("a new one comes behind", vec![vec![one("a")], vec![with("a", 2)], vec![with("b", 2), one("c")]], &[Some("Second"), Some("Root")]),
        ("a new one comes before one with another below it", vec![vec![above("a", Some(1))], vec![above("a", None)], vec![one("c"), above("b", None)]], &[Some("Root"), None]),
    ];
    for (case, calls, expected) in cases {
        let db = open();
        let node = |name: &str| Node { name: name.into(), ..Node::default() };
        db.node.add_range(&["Root", "Second"].map(node));
        db.save_changes().unwrap();
        let mut root = Node { id: 1, ..node("Root") };
        let updated = calls.iter().map(|children| {
            let child = |&(name, parent_id, parent, below): &Child| Node { parent_id, parent: parent.map(|parent| Box::new(node(parent))), children: below.into_iter().map(node).collect(), ..node(name) };
            root.children = children.iter().map(child).collect();
            db.node.update(&root)
        });
        let updated = updated.last().unwrap();
        db.save_changes().unwrap();
        updated.assign_key(&mut root);
        let parent = |child: &Node| query!(db.node.where_(|n| n.id == child.id).select(|n| Some(n.parent.name))).single().execute().unwrap();
        assert_eq!(root.children.iter().map(parent).collect::<Vec<_>>(), expected.iter().map(|name| name.map(str::to_owned)).collect::<Vec<_>>(), "{case}");
    }
}

/// The same in a long list, where not each is compared with each: they turn around, and then all get other
/// names.
#[test]
fn new_entities_are_known_in_a_long_list() {
    let db = open();
    let node = |name: &str| Node { name: name.into(), ..Node::default() };
    db.node.add_range(&["Root", "Second"].map(node));
    db.save_changes().unwrap();
    let mut root = Node { id: 1, ..node("Root") };
    root.children = (0..60).map(|number| Node { parent_id: Some(1), ..node(&format!("{number}")) }).collect();
    db.node.update(&root);
    for (number, child) in root.children.iter_mut().enumerate() {
        child.parent_id = [Some(1), Some(2), None][number % 3];
    }
    db.node.update(&root);
    root.children.reverse();
    db.node.update(&root);
    root.children.iter_mut().for_each(|child| child.name = format!("{} again", child.name));
    let updated = db.node.update(&root);
    assert_eq!(db.save_changes().unwrap(), 60);
    updated.assign_key(&mut root);
    for (number, child) in root.children.iter().rev().enumerate() {
        let read = query!(db.node.where_(|n| n.id == child.id).select(|n| (n.name, n.parent_id))).single().execute().unwrap();
        assert_eq!(read, (format!("{number} again"), [Some(1), Some(2), None][number % 3]));
    }
}

/// The last call counts: it takes the place of the new entities that the one before it added.
#[test]
fn an_update_takes_the_place_of_the_last_one() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    change_everything(&mut blog);
    let first = db.blog.update(&blog);
    let queued = db.source().pending_changes().len();
    assert_eq!(queued, ALL_CHANGES);
    for _ in 0..2 {
        db.blog.update(&blog);
        assert_eq!(db.source().pending_changes().len(), queued, "the same graph");
    }
    // One of each kind goes, one changes, and one comes.
    blog.visits.pop();
    blog.posts[0].comments[2].text = "Newer".into();
    blog.posts[0].tags[2].tag = Some(tag("go"));
    let third = blog.posts.pop().unwrap();
    blog.posts.extend([post("Fourth"), Post { title: "Still third".into(), author: Some(author("Lea")), ..third }]);
    let mut last = db.blog.update(&blog);
    let updated = last;
    last = db.blog.update(&blog);
    assert_eq!(db.save_changes().unwrap(), ALL_CHANGES);
    // Every call gives the entities the same keys.
    let mut others = [blog.clone(), blog.clone()];
    assert!(updated.assign_key(&mut others[0]) && last.assign_key(&mut others[1]) && last.assign_key(&mut blog));
    assert_eq!(others, [blog.clone(), blog.clone()]);
    assert_eq!(stored(&db, "Changed"), sorted(&blog));
    let names = query!(db.author.where_(|a| a.name == "Kim" || a.name == "Lea").select(|a| a.name)).to_list().unwrap();
    assert_eq!((names, db.tag.count().execute().unwrap(), db.visit.count().execute().unwrap()), (texts(&["Lea"]), 3, 2));
    drop(first);
}

/// A post that moved to a new blog stays there when the blog is given again, unless that lacks it by then.
#[test]
fn an_entity_moves_to_a_new_one_as_long_as_that_has_it() {
    for (stays, expected) in [(true, "First in New by -"), (false, "First in Old by -")] {
        for update in [false, true] {
            let db = open_with(&[blog("Old", vec![post("First")])]);
            let mut new = blog("New", load(&db, "Old").posts);
            new.id = db.blog.add(&new).temporary_key();
            if !stays {
                new.posts.clear();
            }
            if update {
                db.blog.update(&new);
            } else {
                db.blog.add(&new);
            }
            db.save_changes().unwrap();
            assert_eq!(saved(&db).1, [expected], "update: {update}");
        }
    }
}

/// An entity with its temporary key is that one, and takes no other place in the list.
#[test]
fn a_temporary_key_finds_an_entity_of_a_list() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    let in_rust = |title: &str| Post { blog_id: 11, ..post(title) };
    let mut first = in_rust("First");
    first.id = db.post.add(&first).temporary_key();
    let mut eve = Author { written: vec![first, in_rust("Second")], ..author("Eve") };
    eve.id = db.author.add(&eve).temporary_key();
    // The second one is like the first one was.
    (eve.written[0].title, eve.written[1].title) = ("Changed".into(), "First".into());
    let added = db.author.add(&eve);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert!(added.assign_key(&mut eve));
    let mut posts = saved(&db).1;
    posts.sort_unstable();
    assert_eq!(posts, ["Changed in Rust by Eve", "First in Rust by Eve"]);
    let keys = eve.written.iter().map(|post| db.post.find(post.id).execute().unwrap().unwrap().title).collect::<Vec<_>>();
    assert_eq!(keys, ["Changed", "First"]);
}

/// What an earlier call queued stays when it was given another copy, one new post or many.
#[test]
fn another_copy_does_not_take_out_what_waits() {
    for count in [1, 40] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let new = |title: &str| (0..count).map(|number| post(&format!("{title} {number}"))).collect::<Vec<_>>();
        let mut rust = load(&db, "Rust");
        rust.posts.extend(new("Second"));
        rust.posts[0].comments.push(comment("New"));
        rust.visits.push(Visit { page: "/".into(), ..Visit::default() });
        let updated = db.blog.update(&rust);
        // A query returns the blog as the database has it, and the post.
        let mut found = query!(db.blog.include(|b| b.posts)).single().execute().unwrap();
        found.name = "Changed".into();
        found.posts.extend(new("Third"));
        db.blog.update(&found);
        let mut first = db.post.find(31).execute().unwrap().unwrap();
        first.title = "First again".into();
        db.post.update(&first);
        // The first copy still has its own new entities, behind another one.
        let mut again = Blog { name: "Changed".into(), ..rust.clone() };
        again.posts.insert(1, post("Fourth"));
        db.blog.update(&again);
        assert_eq!(db.save_changes().unwrap(), 6 + 2 * count);
        assert!(updated.assign_key(&mut rust));
        let (_, mut posts) = saved(&db);
        posts.sort_unstable();
        let titles = ["First again", "Fourth"].map(str::to_owned).into_iter().chain([new("Second"), new("Third")].into_iter().flatten().map(|post| post.title));
        let mut titles: Vec<String> = titles.map(|title| format!("{title} in Changed by -")).collect();
        titles.sort_unstable();
        assert_eq!(posts, titles);
        assert_eq!((rust.posts[1].id > 31, rust.posts[0].comments[0].id), (true, 41));
    }
}

/// Two copies of the blog get a new post each. Both posts are added, whether the second copy was there before
/// the first one was given or not.
#[test]
fn new_entities_of_two_copies_are_added() {
    for is_there in [true, false] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let mut one = load(&db, "Rust");
        let before = is_there.then(|| load(&db, "Rust"));
        one.posts.push(post("Second"));
        db.blog.update(&one);
        let mut other = before.unwrap_or_else(|| load(&db, "Rust"));
        other.posts.push(post("Third"));
        db.blog.update(&other);
        db.save_changes().unwrap();
        let mut posts = saved(&db).1;
        posts.sort_unstable();
        assert_eq!(posts, ["First in Rust by -", "Second in Rust by -", "Third in Rust by -"], "there before: {is_there}");
    }
}

/// A handler loads the blog, without its posts. A function that it calls loads the blog too, and adds a post.
/// Then the handler changes its own copy. That never had the post, so the post stays.
#[test]
fn a_plain_copy_takes_out_no_new_entity() {
    for posts in [Vec::new(), vec![post("First")]] {
        for name in ["Rust", "Changed"] {
            let db = open_with(&[blog("Rust", posts.clone())]);
            let mut plain = db.blog.find(11).execute().unwrap().unwrap();
            let mut whole = load(&db, "Rust");
            whole.posts.push(post("Second"));
            db.blog.update(&whole);
            plain.name = name.into();
            db.blog.update(&plain);
            db.save_changes().unwrap();
            let titles: Vec<String> = stored(&db, name).posts.into_iter().map(|post| post.title).collect();
            assert_eq!(titles.last().map(String::as_str), Some("Second"), "{} posts, {name}", posts.len());
        }
    }
}

/// Another copy of a post gets a comment, and then the post in the blog another author, title and tag. That
/// post never had the comment, and does not take it out, however much it has changed.
#[test]
fn a_changed_copy_takes_out_no_new_entity() {
    let changes: [fn(&mut Post); 3] = [|post| post.author = Some(author("Eve")), |post| post.title = "Changed".into(), |post| post.tags = tagged("", &["new"]).tags];
    for (in_blog, comments) in [(true, 0), (true, 1), (false, 0), (false, 1)] {
        for number in 1..8 {
            let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), comments: vec![comment("Old"); comments], ..tagged("First", &["rust"]) }])]);
            let mut rust = load(&db, "Rust");
            let mut found = query!(db.post.include(|p| p.comments)).single().execute().unwrap();
            found.comments.push(comment("New"));
            db.post.update(&found);
            let post = &mut rust.posts[0];
            changes.iter().enumerate().filter(|(index, _)| number >> index & 1 == 1).for_each(|(_, change)| change(post));
            if in_blog {
                db.blog.update(&rust);
            } else {
                db.post.update(&rust.posts[0]);
            }
            db.save_changes().unwrap();
            let texts = query!(db.comment.order_by(|c| c.id).select(|c| c.text)).to_list().unwrap();
            assert_eq!(texts.last().map(String::as_str), Some("New"), "{comments} comments, changes {number:b}, in the blog: {in_blog}");
        }
    }
}

/// A post of the blog gets a comment on its own, and is saved. Another copy of it gets an author then. The one
/// in the blog never had that, and does not take it away.
#[test]
fn a_copy_does_not_lose_the_author_of_another_one() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts[0].comments.push(Comment { writer_id: 21, text: "New".into(), ..Comment::default() });
    let updated = db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust.posts[0]);
    let mut found = query!(db.post.include(|p| p.comments)).single().execute().unwrap();
    found.author = db.author.find(21).execute().unwrap();
    db.post.update(&found);
    db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Ann"]);
}

/// A post of the blog is given on its own, with the blog, and on its own again. It is the same one each time,
/// so the comment that it had in between is taken out.
#[test]
fn an_entity_is_the_same_on_its_own_and_in_its_graph() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[1].title = "One".into();
    let updated = db.post.update(&rust.posts[1]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust.posts[1]);
    rust.posts[1].title = "Two".into();
    rust.posts[1].comments.push(comment("New"));
    db.blog.update(&rust);
    rust.posts[1].title = "Three".into();
    rust.posts[1].comments.clear();
    db.post.update(&rust.posts[1]);
    db.save_changes().unwrap();
    assert_eq!((saved(&db).1, db.comment.count().execute().unwrap()), (texts(&["First in Rust by -", "Three in Rust by -"]), 0));
}

/// A post gets the foreign key of another author on its own, and moves to another blog. It is not the same
/// place in memory, and yet the same post, whose navigation still has the author from before.
#[test]
fn an_entity_moves_with_what_it_got_on_its_own() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }]), blog("Zig", vec![post("Second")])]);
    db.author.add(&author("Bob"));
    db.save_changes().unwrap();
    let [mut rust, mut zig] = ["Rust", "Zig"].map(|name| load(&db, name));
    db.post.find(31).execute().unwrap();
    (rust.posts[0].author_id, rust.posts[0].title) = (Some(22), "Changed".into());
    let updated = db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    updated.assign_key(&mut rust.posts[0]);
    zig.posts.push(rust.posts.remove(0));
    db.blog.update_range([&rust, &zig]);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["Changed in Zig by Bob", "Second in Zig by -"]);
}

/// A post gets a new author with its blog, and then that has another name when the post is given on its own.
/// It is the same author, although the context has another copy of the post.
#[test]
fn an_entity_of_a_graph_goes_on_alone() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    db.post.find(31).execute().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts[0].author = Some(author("Eve"));
    db.blog.update(&rust);
    rust.posts[0].author = Some(author("Eva"));
    db.post.update(&rust.posts[0]);
    db.save_changes().unwrap();
    assert_eq!((saved(&db).1, db.author.count().execute().unwrap()), (texts(&["First in Rust by Eva"]), 1));
}

/// The list turns around after a save, so that a post is somewhere else in memory when it is given on its
/// own. It is the same one, of which nothing has changed since.
#[test]
fn an_entity_of_a_list_moves_and_goes_on_alone() {
    let texts = ["A", "B", "C", "D"];
    let db = open_with(&[blog("Rust", vec![Post { comments: texts.map(comment).to_vec(), ..post("First") }, post("Second")])]);
    let [mut rust, _other] = [load(&db, "Rust"), load(&db, "Rust")];
    rust.posts[0].comments.iter_mut().for_each(|comment| comment.text += " again");
    assert_eq!(update_and_save(&db, &mut rust), 4);
    rust.posts.reverse();
    db.post.update(&rust.posts[1]);
    assert_eq!(db.save_changes().unwrap(), 0);
}

/// The blog of a post gets a name on its own, and is somewhere else in memory then. Another copy of the blog
/// gets an owner or a header. The one of the post never had these, and does not take them away.
#[test]
fn an_entity_moves_and_takes_nothing_away() {
    for gets_owner in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        db.author.add(&author("Ann"));
        db.save_changes().unwrap();
        let mut first = query!(db.post.include(|p| p.blog)).single().execute().unwrap();
        let mut rust = first.blog.take().unwrap();
        rust.name = "Changed".into();
        db.blog.update(&*rust);
        db.save_changes().unwrap();
        let mut found = db.blog.find(11).execute().unwrap().unwrap();
        if gets_owner {
            found.owner = db.author.find(21).execute().unwrap();
        } else {
            found.header = Some(Header { text: "New".into(), ..Header::default() });
        }
        db.blog.update(&found);
        first.blog = Some(rust.clone());
        db.post.update(&first);
        assert_eq!(db.save_changes().unwrap(), 1);
        let owner = if gets_owner { "Ann" } else { "-" };
        assert_eq!((saved(&db).0, db.header.count().execute().unwrap()), (vec![format!("Changed of {owner} in -")], usize::from(!gets_owner)));
    }
}

/// A post of the blog gets a title and a comment on its own. The comment is taken out again and the list
/// turns around before the blog is given. The title tells that it is the same post.
#[test]
fn an_entity_of_a_list_moves_without_its_new_one() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].title = "Changed".into();
    rust.posts[0].comments.push(comment("New"));
    db.post.update(&rust.posts[0]);
    rust.posts[0].comments.clear();
    rust.posts.reverse();
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((saved(&db).1, db.comment.count().execute().unwrap()), (texts(&["Changed in Rust by -", "Second in Rust by -"]), 0));
}

/// The blog of a post gets a header, which is saved. The blog goes to another variable then, without the key
/// of the header. That is known all the same, although the context has another copy of the blog.
#[test]
fn an_entity_of_a_graph_moves_without_its_keys() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let [mut first, _other] = [(); 2].map(|()| query!(db.post.include(|p| p.blog).then_include(|b| b.posts)).single().execute().unwrap());
    first.blog.as_mut().unwrap().header = Some(Header { text: "New".into(), ..Header::default() });
    db.post.update(&first);
    db.save_changes().unwrap();
    let blog = *first.blog.unwrap();
    db.blog.update(&blog);
    assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "headers" })));
}

/// A blog gets the foreign key of another owner, and goes to another variable. It is still that one and not
/// the one that `find` has returned, so that the foreign key counts and not the owner from before.
#[test]
fn an_entity_moves_to_another_variable() {
    for finds_owner in [false, true] {
        let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", Vec::new()) }]);
        db.author.add(&author("Bob"));
        db.save_changes().unwrap();
        if finds_owner {
            // The program may have put her into the other blog.
            db.author.find(21).execute().unwrap();
        }
        db.blog.find(11).execute().unwrap();
        let mut rust = query!(db.blog.include(|b| b.owner)).single().execute().unwrap();
        rust.owner_id = Some(22);
        db.blog.update(&rust);
        db.save_changes().unwrap();
        let mut moved = Box::new(rust);
        moved.name = "Changed".into();
        db.blog.update(&*moved);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).0, ["Changed of Bob in -"], "{finds_owner}");
    }
}

/// The same for a blog that came with a post, together with its owner. Another one came with a post before or
/// after it, but without the owner, so that this is not the one that the program has.
#[test]
fn what_only_came_with_an_entity_tells_which_one_it_is() {
    for is_last in [false, true] {
        let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", vec![post("First")]) }]);
        db.author.add(&author("Bob"));
        db.save_changes().unwrap();
        db.source().discard_changes();
        let with_blog = || query!(db.post.include(|p| p.blog)).single().execute().unwrap();
        let with_owner = || query!(db.post.include(|p| p.blog).then_include(|b| b.owner)).single().execute().unwrap();
        let other = is_last.then(with_blog);
        let mut first = with_owner();
        let other = other.unwrap_or_else(with_blog);
        let rust = first.blog.as_mut().unwrap();
        rust.owner_id = Some(22);
        db.blog.update(rust);
        db.save_changes().unwrap();
        let mut moved = Box::new(*first.blog.take().unwrap());
        moved.name = "Changed".into();
        db.blog.update(&*moved);
        db.save_changes().unwrap();
        assert_eq!((other.id, saved(&db).0), (31, texts(&["Changed of Bob in -"])), "{is_last}");
    }
}

/// The blog moves in memory, as from a list to a variable, and its owner gets another name. That came with it,
/// so that this is not the blog without others that the program has found.
#[test]
fn an_owner_with_another_name_tells_which_blog_it_is() {
    for is_first in [false, true] {
        let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", Vec::new()) }]);
        let find = || db.blog.find(11).execute().unwrap().unwrap();
        let mut other = is_first.then(find);
        let rust = query!(db.blog.include(|b| b.owner)).single().execute().unwrap();
        let other = other.get_or_insert_with(find);
        db.blog.update(&rust);
        let mut moved = Box::new(rust);
        moved.owner.as_mut().unwrap().name = "Changed".into();
        db.blog.update(&*moved);
        assert_eq!((db.save_changes().unwrap(), other.id, saved(&db).0), (1, 11, texts(&["Rust of Changed in -"])), "{is_first}");
    }
}

/// A post is given alone, and then with its blog, which moves in memory. Its author gets another name before it is
/// given alone once more. That is still this post, and not the one without an author that a query has returned.
#[test]
fn an_entity_is_known_after_its_holder_has_moved() {
    for (is_first, lists_authors) in [(false, false), (false, true), (true, false), (true, true)] {
        let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }])]);
        let find = || db.post.find(31).execute().unwrap().unwrap();
        let mut other = is_first.then(find);
        let mut rust = load(&db, "Rust");
        if lists_authors {
            // The program may have put her into any post.
            db.author.to_list().unwrap();
        }
        db.post.update(&rust.posts[0]);
        rust.posts = rust.posts.clone();
        db.blog.update(&rust);
        rust.posts.reserve(20);
        let other = other.get_or_insert_with(find);
        rust.posts[0].author.as_mut().unwrap().name = "Anna".into();
        db.post.update(&rust.posts[0]);
        assert_eq!((db.save_changes().unwrap(), other.id), (1, 31), "{is_first}, {lists_authors}");
        assert_eq!(saved(&db).1, ["First in Rust by Anna"], "{is_first}, {lists_authors}");
    }
}

/// A post is given alone, and gets its new row version. The blog that holds it is still the same, and not the
/// one without posts that the program has found.
#[test]
fn a_new_row_version_makes_no_other_copy() {
    for number in 0..8 {
        let [is_first, has_visit, lists_posts] = [1, 2, 4].map(|bit| number & bit != 0);
        let context = format!("{is_first}, {has_visit}, {lists_posts}");
        let visits = Vec::from_iter(has_visit.then(|| Visit { page: "/".into(), ..Visit::default() }));
        let db = open_with(&[Blog { visits, ..blog("Rust", vec![post("First")]) }]);
        let find = || db.blog.find(11).execute().unwrap().unwrap();
        let mut other = is_first.then(find);
        let mut rust = load(&db, "Rust");
        let other = other.get_or_insert_with(find);
        rust.posts[0].title = "Changed".into();
        let updated = db.post.update(&rust.posts[0]);
        db.save_changes().unwrap();
        rust.posts[0].version = updated.row_version().unwrap();
        if lists_posts {
            // The program may have put it into any blog.
            db.post.to_list().unwrap();
        }
        // The visit is no new one.
        rust.name = "Other".into();
        assert_eq!((update_and_save(&db, &mut rust), other.id), (1, 11), "{context}");
        assert_eq!(saved(&db).1, ["Changed in Other by -"], "{context}");
    }
}

/// Another program has changed the titles and one row version, and added a post, before the later copy was loaded.
/// The older one gets the same titles, and still has the old version. So it is not the later one, and lacks
/// nothing.
#[test]
fn an_old_row_version_tells_which_copy_it_is() {
    let titles: Vec<String> = (0..7).map(|number| format!("Post {number}")).collect();
    let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
    let mut rust = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE posts SET title = title || '!' WHERE id > 31; UPDATE posts SET version = 2 WHERE id = 31; INSERT INTO posts (blog_id, title, version) VALUES (11, 'New', 1)").unwrap();
    let later = load(&db, "Rust");
    rust.posts = rust.posts.iter().cloned().map(|post| Post { title: if post.id > 31 { post.title.clone() + "!" } else { post.title.clone() }, ..post }).collect();
    db.blog.update(&rust);
    db.save_changes().unwrap();
    assert_eq!((later.posts.len(), db.post.count().execute().unwrap()), (8, 8));
}

/// The program changes the foreign key of a post in the list, while a query has returned another copy of the blog
/// without its posts since. The post goes to the other blog all the same.
#[test]
fn a_foreign_key_counts_beside_another_copy() {
    let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new())]);
    let mut rust = load(&db, "Rust");
    db.post.to_list().unwrap();
    let other = db.blog.find(11).execute().unwrap().unwrap();
    rust.posts[0].blog_id = 12;
    assert_eq!((update_and_save(&db, &mut rust), other.posts.len()), (1, 0));
    assert_eq!(saved(&db).1, ["First in Zig by -"]);
}

/// Another program has moved the post to the other blog, which is loaded then. The program puts the post of that
/// into the first blog, in the place of its own one, which had the right foreign key.
#[test]
fn a_post_comes_in_the_place_of_its_older_copy() {
    for is_reversed in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new())]);
        let mut rust = load(&db, "Rust");
        db.source().lock().execute_batch("UPDATE posts SET blog_id = 12, version = version + 1").unwrap();
        let mut zig = load(&db, "Zig");
        rust.posts[0] = zig.posts.remove(0);
        db.blog.update_range(if is_reversed { [&zig, &rust] } else { [&rust, &zig] });
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, ["First in Rust by -"], "{is_reversed}");
    }
}

/// The program has found one of the posts itself, and puts it into a blog that it has loaded without them. The
/// other blog keeps its new post.
#[test]
fn what_came_alone_does_not_tell_which_one_it_is() {
    let titles: Vec<String> = (0..8).map(|number| format!("Post {number}")).collect();
    let db = open_with(&[blog("Rust", titles.iter().map(|title| post(title)).collect())]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(post("New"));
    db.blog.update(&rust);
    let mut other = db.blog.find(11).execute().unwrap().unwrap();
    other.posts.push(db.post.find(31).execute().unwrap().unwrap());
    db.blog.update(&other);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!((rust.posts.len(), db.post.count().execute().unwrap()), (9, 9));
}

/// A post goes to another blog, and is given alone before that is saved, with something else in it. The owner
/// of that blog has another copy of it, which holds nothing. That cannot have come to its place, and it is no
/// more like a post with another author.
#[test]
fn an_entity_is_not_the_copy_that_holds_nothing() {
    type Change = fn(&mut Post);
    let changes: [(bool, Change, &str); 5] = [
        (true, |post| post.author = Some(author("Bob")), "First in Rust by Bob"),
        (false, |post| post.author = Some(author("Bob")), "First in Rust by Bob"),
        (true, |post| (post.author, post.title) = (None, "Changed".into()), "Changed in Rust by Ann"),
        (true, |post| (post.author, post.author_id) = (None, None), "First in Rust by -"),
        (true, |post| (post.author, post.comments, post.title) = (None, Vec::new(), "Changed".into()), "Changed in Rust by Ann"),
    ];
    for (is_in_its_place, change, expected) in changes {
        // Comments would tell which one it is, wherever it is.
        let comments = if is_in_its_place { vec![comment("One"), comment("Two")] } else { Vec::new() };
        let first = Post { author_id: Some(21), comments, ..post("First") };
        let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", Vec::new()) }]);
        db.blog.add(&blog("Zig", vec![first, post("Second")]));
        db.save_changes().unwrap();
        db.source().discard_changes();
        let mut rust = query!(db.blog.include(|b| b.owner).then_include(|a| a.written).include(|b| b.posts).where_(|b| b.name == "Rust")).single().execute().unwrap();
        assert_eq!(rust.owner.as_ref().unwrap().written.len(), 1);
        let mut zig = load(&db, "Zig");
        rust.posts.push(zig.posts.remove(0));
        db.blog.update(&rust);
        db.blog.update(&zig);
        let mut first = if is_in_its_place { Post::default() } else { rust.posts.remove(0) };
        let post = if is_in_its_place { &mut rust.posts[0] } else { &mut first };
        change(post);
        db.post.update(post);
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, [expected, "Second in Zig by -"], "{is_in_its_place}");
    }
}

/// An author from elsewhere becomes the owner of the blog, and another copy of it the author of a post. One
/// of them gets a new post, and the other one another name. They are two copies, and both changes are saved.
#[test]
fn two_copies_from_elsewhere_are_not_one() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    db.author.add(&author("Ann"));
    db.save_changes().unwrap();
    let ann = db.author.find(21).execute().unwrap().unwrap();
    let mut rust = load(&db, "Rust");
    (rust.owner, rust.posts[0].author) = (Some(ann.clone()), Some(ann));
    update_and_save(&db, &mut rust);
    rust.owner.as_mut().unwrap().written.push(Post { blog_id: 11, ..post("Second") });
    db.blog.update(&rust);
    rust.posts[0].author.as_mut().unwrap().name = "Changed".into();
    db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(saved(&db).1, ["First in Rust by Changed", "Second in Rust by Changed"]);
}

/// Two blogs have a copy of their owner each, and are in the same variable one after the other. So both copies
/// have been at the same address, and the second one does not take out what the first one has got, whether
/// each is given with its blog or on its own.
#[test]
fn copies_take_turns_in_one_variable() {
    for (alone, name) in [[false, false], [false, true], [true, false], [true, true]].into_iter().flat_map(|alone| [(alone, "Ann"), (alone, "Changed")]).filter(|(alone, _)| *alone != [true, true]) {
        let db = open_with(&[Blog { owner: Some(author("Ann")), ..blog("Rust", Vec::new()) }, blog("Zig", Vec::new())]);
        db.source().lock().execute_batch("UPDATE blogs SET owner_id = 21").unwrap();
        let blogs = query!(db.blog.include(|b| b.owner).then_include(|a| a.written).order_by(|b| b.id)).to_list().unwrap();
        for mut blog in blogs {
            let owner = blog.owner.as_mut().unwrap();
            if blog.id == 11 {
                owner.written.push(Post { blog_id: 11, ..post("First") });
            } else {
                owner.name = name.into();
            }
            if alone[usize::from(blog.id != 11)] {
                db.author.update(owner);
            } else {
                db.blog.update(&blog);
            }
        }
        db.save_changes().unwrap();
        assert_eq!(saved(&db).1, [format!("First in Rust by {name}")], "alone: {alone:?}");
    }
}

/// The first of two copies changes a comment, adds a post, and goes. The posts of the other one come to where
/// those of the first one were in memory, as they can when lists grow. It is another copy all the same, and
/// takes nothing back.
#[test]
fn a_copy_may_come_to_the_address_of_another_one() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }, post("Second")])]);
    let [mut one, mut other] = [load(&db, "Rust"), load(&db, "Rust")];
    one.posts[0].comments[0].text = "Changed".into();
    one.posts[1].comments.push(comment("New"));
    one.posts.reserve(10);
    one.posts.push(post("Third"));
    db.blog.update(&one);
    let mut place = std::mem::take(&mut one.posts);
    let address = place.as_ptr();
    place.clear();
    place.append(&mut other.posts);
    other.posts = place;
    other.posts.push(post("Fourth"));
    assert_eq!(other.posts.as_ptr(), address);
    db.blog.update(&other);
    db.save_changes().unwrap();
    let read = stored(&db, "Rust");
    let titles: Vec<&str> = read.posts.iter().map(|post| post.title.as_str()).collect();
    assert_eq!((titles, read.posts[0].comments[0].text.as_str()), (vec!["First", "Second", "Third", "Fourth"], "Changed"));
    assert_eq!(read.posts[1].comments.len(), 1);
}

/// One copy of the blog gets a name, and another one a post. A query returns a third one before the first
/// one gets another name. The first one is not mistaken for that, which gets a post then.
#[test]
fn a_copy_is_not_mistaken_for_one_that_came_later() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let [mut one, mut other] = [load(&db, "Rust"), load(&db, "Rust")];
    one.name = "One".into();
    db.blog.update(&one);
    other.posts.push(post("Second"));
    db.blog.update(&other);
    let mut third = load(&db, "Rust");
    one.name = "Two".into();
    db.blog.update(&one);
    third.posts.push(post("Third"));
    db.blog.update(&third);
    db.save_changes().unwrap();
    let titles: Vec<String> = stored(&db, "Rust").posts.into_iter().map(|post| post.title).collect();
    assert_eq!(titles, ["First", "Second", "Third"]);
}

/// The program changes the same blog in steps, and passes it on after each. Another copy that it has does not
/// matter, though that is as much like the blog without its new post.
#[test]
fn another_copy_does_not_keep_what_is_taken_out() {
    for loads in 1..=3 {
        let db = open_with(&[blog("Rust", Vec::new())]);
        let copies: Vec<Blog> = (1..loads).map(|_| db.blog.find(11).execute().unwrap().unwrap()).collect();
        let mut rust = load(&db, "Rust");
        rust.posts.push(post("First"));
        db.blog.update(&rust);
        rust.posts[0].title = "Changed".into();
        db.blog.update(&rust);
        assert_eq!(update_and_save(&db, &mut rust), 1, "{loads} loads");
        rust.posts.push(post("Second"));
        db.blog.update(&rust);
        rust.posts.pop();
        assert_eq!(update_and_save(&db, &mut rust), 0, "{loads} loads");
        assert_eq!((copies.len(), saved(&db).1), (loads - 1, texts(&["Changed in Rust by -"])));
    }
}

/// Each function loads the blog itself, and may have it at the same address as the one before.
#[test]
fn functions_with_copies_of_their_own_add_to_one_list() {
    #[inline(never)]
    fn add(db: &Db<Blocking>, title: &str) {
        let mut rust = load(db, "Rust");
        rust.posts.push(post(title));
        db.blog.update(&rust);
    }

    for posts in [Vec::new(), vec![post("First")]] {
        let db = open_with(&[blog("Rust", posts.clone())]);
        for title in ["Second", "Third", "Fourth"] {
            add(&db, title);
        }
        assert_eq!(db.save_changes().unwrap(), 3, "{} posts", posts.len());
    }
}

/// Two copies of the blog get the same new post, and another one before it. It is one for the context, also
/// when that sees that they are two copies, as the first post is another one by then.
#[test]
fn the_same_new_entity_of_two_copies_is_one() {
    for change in ["", "UPDATE posts SET title = 'Changed', version = 2 WHERE id = 31"] {
        let db = open_with(&[blog("Rust", vec![post("First")])]);
        let mut one = load(&db, "Rust");
        one.posts.push(post("Second"));
        db.blog.update(&one);
        db.source().lock().execute_batch(change).unwrap();
        let mut other = load(&db, "Rust");
        other.posts.extend([post("Third"), post("Second")]);
        db.blog.update(&other);
        assert_eq!(db.save_changes().unwrap(), 2);
        let mut posts = saved(&db).1;
        posts.sort_unstable();
        assert_eq!(posts[1..], ["Second in Rust by -", "Third in Rust by -"]);
    }
}

/// It belongs to the entity that holds it, whether that is updated with others or on its own.
#[test]
fn a_new_entity_is_found_from_every_side() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    rust.posts[0].comments.push(comment("New"));
    db.post.update(&rust.posts[0]);
    rust.posts.push(post("Second"));
    db.blog.update(&rust);
    db.post.update(&rust.posts[0]);
    assert_eq!(update_and_save(&db, &mut rust), 3);
    assert_eq!(stored(&db, "Rust"), rust);
    // The post alone takes it back, too.
    rust.posts[0].comments.push(comment("Wrong"));
    db.blog.update(&rust);
    rust.posts[0].comments.pop();
    db.post.update(&rust.posts[0]);
    assert!(!db.source().has_changes());
}

// Entities that are deleted, detached or removed

/// The list of the program still has an entity that it deleted.
#[test]
fn a_deleted_entity_stays_deleted() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let first = &blog.posts[0];
    db.post_tag.remove(&first.tags[0]);
    db.comment.remove(&first.comments[0]);
    db.post.remove(&blog.posts[1]);
    blog.name = "Changed".into();
    for _ in 0..2 {
        db.blog.update(&blog);
        db.save_changes().unwrap();
        let read = stored(&db, "Changed");
        assert_eq!((read.posts.len(), read.posts[0].tags.len(), read.posts[0].comments.len()), (1, 1, 1));
    }
    // The same for one that the context has added.
    blog.posts[0].tags = vec![PostTag { tag_name: "rust".into(), rank: 3, ..PostTag::default() }];
    let updated = db.blog.update(&blog);
    db.save_changes().unwrap();
    updated.assign_key(&mut blog);
    db.post_tag.remove(&blog.posts[0].tags[0]);
    for _ in 0..3 {
        db.save_changes().unwrap();
        db.blog.update(&blog);
        assert!(!db.source().has_changes());
    }
    // It has no row that a change could be written to.
    blog.posts[1].title = "Changed".into();
    db.blog.update(&blog);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    // On its own, it is new.
    db.source().discard_changes();
    db.post.add(&blog.posts[1]);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db, "Changed").posts.len(), 2);
}

/// What a graph added to an entity with a row goes with it. The others keep their changes.
#[test]
fn what_an_update_added_is_taken_back_with_its_entity() {
    for remove in [false, true] {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
        let mut rust = load(&db, "Rust");
        rust.posts[1].title = "Changed".into();
        rust.posts[1].comments.push(comment("New"));
        rust.posts.push(Post { author: Some(author("Eve")), ..tagged("Third", &["rust"]) });
        db.blog.update(&rust);
        assert_eq!(db.source().pending_changes().len(), 8);
        if remove {
            db.source().queue(Change::delete(&rust.posts[0]));
            db.post.detach(&rust.posts[1]);
            db.blog.remove(&rust);
            let queued: Vec<_> = db.source().pending_changes().iter().map(|change| change.table()).collect();
            assert_eq!(queued, ["posts", "blogs"]);
        } else {
            db.blog.detach(&rust);
            assert_eq!(db.save_changes().unwrap(), 3);
            assert_eq!(saved(&db).1, ["First in Rust by -", "Changed in Rust by -"]);
            // It is as if the program had just given it to the context.
            db.blog.update(&rust);
            assert_eq!(db.save_changes().unwrap(), 6);
        }
    }
}

/// A detached entity stays out of the context, also as a part of a graph.
#[test]
fn a_detached_entity_is_not_updated_with_its_graph() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    (rust.name, rust.posts[1].title) = ("Changed".into(), "First".into());
    db.blog.update(&rust);
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.post.detach(&rust.posts[1]);
    db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1, ["First in Changed by -", "Second in Changed by -"]);
    // One with a key of the program is not new because of that.
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    blog.posts[0].tags[0].rank = 9;
    db.blog.update(&blog);
    db.post_tag.detach(&blog.posts[0].tags[0]);
    db.blog.update(&blog);
    assert!(!db.source().has_changes());
}

// Saves that fail

#[test]
fn a_failed_update_can_be_corrected_in_the_graph() {
    let taken = |blog: &mut Blog| blog.posts.push(Post { comments: vec![comment("New")], ..post("Taken") });
    type Correct = fn(&mut Blog);
    let corrections: [(&str, Correct, &[&str]); 5] = [
        ("changed", |blog| blog.posts[2].title = "Free".into(), &["Changed", "Second", "Taken", "Free"]),
        ("removed", |blog| drop(blog.posts.pop()), &["Changed", "Second", "Taken"]),
        ("replaced", |blog| blog.posts[2] = post("Other"), &["Changed", "Second", "Taken", "Other"]),
        ("in front of another one", |blog| blog.posts[2..].iter_mut().for_each(|post| post.title += " too"), &["Changed", "Second", "Taken", "Taken too"]),
        ("set back", |blog| (blog.posts[0].title, blog.posts[2].title) = ("First".into(), "Free".into()), &["First", "Second", "Taken", "Free"]),
    ];
    for (name, correct, expected) in corrections {
        let db = open_with(&[blog("Rust", vec![post("First"), post("Second")]), blog("Zig", vec![post("Taken")])]);
        let mut rust = load(&db, "Rust");
        rust.posts[0].title = "Changed".into();
        taken(&mut rust);
        for _ in 0..2 {
            db.blog.update(&rust);
            assert!(violates(db.save_changes(), "UNIQUE"), "{name}");
        }
        correct(&mut rust);
        update_and_save(&db, &mut rust);
        let mut titles = query!(db.post.order_by(|p| p.id).select(|p| p.title)).to_list().unwrap();
        titles.sort_by_key(|title| expected.iter().position(|expected| expected == title));
        assert_eq!(titles, expected, "{name}");
        assert_eq!(stored(&db, "Rust"), rust, "{name}");
        assert_eq!(db.comment.count().execute().unwrap(), usize::from(!["removed", "replaced"].contains(&name)), "{name}");
    }
}

/// A change of an entity that the database refuses, with the others that were right.
#[test]
fn a_failed_change_in_a_graph_can_be_corrected() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }, post("Second")])]);
    let mut rust = load(&db, "Rust");
    (rust.posts[0].author_id, rust.posts[0].title) = (None, "Second".into());
    db.blog.update(&rust);
    assert!(violates(db.save_changes(), "UNIQUE"));
    rust.posts[0].title = "Free".into();
    db.blog.update(&rust);
    assert_eq!(db.source().pending_changes().len(), 1, "the changes of the post are one");
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1, ["Free in Rust by -", "Second in Rust by -"]);
}

/// Another context has changed a post of the graph.
#[test]
fn a_conflict_in_a_graph_is_found_and_solved() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    let other = "UPDATE posts SET title = title || ' of another', author_id = NULL, version = version + 1 WHERE id = 32";
    db.source().lock().execute_batch(other).unwrap();
    // The post itself has not changed here, so its version does not matter.
    rust.posts[0].title = "Changed".into();
    assert_eq!(update_and_save(&db, &mut rust), 1);
    rust.posts[0].title = "Changed again".into();
    rust.posts[1].title = "Second, changed".into();
    db.blog.update(&rust);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    assert!(db.post.reload(&mut rust.posts[1]).unwrap());
    assert_eq!((rust.posts[1].title.as_str(), rust.posts[1].version), ("Second of another", 2));
    // The same change once more, and one that is what the post has.
    rust.posts[1].title = "Second, changed".into();
    let updated = db.blog.update(&rust);
    assert_eq!(db.save_changes().unwrap(), 2);
    updated.assign_key(&mut rust);
    assert_eq!(rust.posts.iter().map(|post| post.version).collect::<Vec<_>>(), [3, 3]);
    assert_eq!(saved(&db).1, ["Changed again in Rust by -", "Second, changed in Rust by -"]);
    // A reload counts for every graph that has the post.
    db.source().lock().execute_batch("UPDATE posts SET blog_id = blog_id, title = 'Third', version = version + 1 WHERE id = 32").unwrap();
    let mut copy = rust.posts[1].clone();
    assert!(db.post.reload(&mut copy).unwrap());
    rust.posts[1] = copy;
    db.blog.update(&rust);
    assert!(!db.source().has_changes());
}

/// What a transaction wrote is written again after its rollback, wherever it is in the graph.
#[test]
fn a_rolled_back_update_is_written_again() {
    // The changes are given to the context before the transaction begins, or in it.
    for before in [false, true] {
        for assign in [false, true] {
            let db = open_with(&[whole_blog(), blog("Zig", vec![Post { comments: vec![comment("Moves")], ..post("Moved") }])]);
            let (mut blog, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
            change_everything(&mut blog);
            blog.posts[1].author = blog.owner.clone();
            blog.posts.push(zig.posts.remove(0));
            let changed = blog.clone();
            if before {
                db.blog.update(&blog);
            }
            let transaction = db.begin_transaction().unwrap();
            let updated = db.blog.update(&blog);
            assert_eq!(db.save_changes().unwrap(), ALL_CHANGES + 2);
            // In the transaction, the program goes on from there.
            db.blog.update(&blog);
            assert!(assign || !db.source().has_changes() || db.save_changes().is_err());
            if assign {
                updated.assign_key(&mut blog);
                blog.posts[1].title = "In the transaction".into();
                db.blog.update(&blog);
                db.save_changes().unwrap();
            }
            transaction.rollback().unwrap();
            assert_eq!(saved(&db).1, ["First in Rust by Finn", "Second in Rust by -", "Moved in Zig by -"]);
            // The new entities are new again, as the program had them.
            blog = changed;
            assert_eq!(update_and_save(&db, &mut blog), ALL_CHANGES + 2, "{before}, {assign}");
            assert_eq!(stored(&db, "Changed"), sorted(&blog), "{before}, {assign}");
        }
    }
}

// Entities that lack their keys

/// A post has moved to another blog in a transaction that is rolled back. It still belongs to that when it
/// is given on its own.
#[test]
fn a_moved_entity_stays_where_it_is_after_a_rollback() {
    let db = open_with(&[blog("Rust", vec![post("First")]), blog("Zig", Vec::new())]);
    let (mut rust, mut zig) = (load(&db, "Rust"), load(&db, "Zig"));
    zig.posts.push(rust.posts.remove(0));
    let transaction = db.begin_transaction().unwrap();
    db.blog.update_range([&rust, &zig]);
    db.save_changes().unwrap();
    transaction.rollback().unwrap();
    assert_eq!(saved(&db).1, ["First in Rust by -"]);
    zig.posts[0].title = "Changed".into();
    db.post.update(&zig.posts[0]);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1, ["Changed in Zig by -"]);
}

/// The rollback of a transaction takes back the key of a post, and the next post gets it.
#[test]
fn a_key_goes_to_another_entity_after_a_rollback() {
    let db = open_with(&[blog("Rust", Vec::new()), blog("Zig", Vec::new())]);
    let mut blogs = ["Rust", "Zig"].map(|name| load(&db, name));
    blogs[0].posts = vec![Post { comments: vec![comment("Of the first")], ..post("First") }, post("Second")];
    let transaction = db.begin_transaction().unwrap();
    db.blog.update(&blogs[0]);
    db.save_changes().unwrap();
    transaction.rollback().unwrap();
    blogs[0].posts.remove(0);
    assert_eq!(update_and_save(&db, &mut blogs[0]), 1);
    assert_eq!(blogs[0].posts[0].id, 31);
    // It is not taken for the first one, though it becomes like that.
    let moving = blogs[0].posts.remove(0);
    blogs[1].posts.push(moving);
    db.blog.update(&blogs[1]);
    blogs[1].posts[0].title = "First".into();
    blogs[1].posts[0].comments.push(comment("Of the first"));
    db.post.update(&blogs[1].posts[0]);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["First in Zig by -"]);
}

/// Rust has no hold on the entities of the program, so that `assign_key` gives them their keys. One that
/// comes again without its key would be added once more.
#[test]
fn a_saved_entity_needs_its_key() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(Post { comments: vec![comment("New")], ..post("Second") });
    let updated = db.blog.update(&rust);
    db.save_changes().unwrap();
    rust.name = "Changed".into();
    db.blog.update(&rust);
    let error = db.save_changes().unwrap_err();
    assert!(matches!(error, QueryError::KeyNotAssigned { table: "posts" }));
    assert!(error.to_string().starts_with("an entity of `posts` was saved, but it has not got its key"), "{error}");
    assert_eq!(saved(&db).0, ["Rust of - in -"], "nothing was written");
    // Now it has its key, and the next call is right.
    assert!(updated.assign_key(&mut rust));
    assert_eq!(update_and_save(&db, &mut rust), 1);
    rust.posts[1].comments.push(comment("Newer"));
    db.post.update(&rust.posts[1]);
    db.save_changes().unwrap();
    db.blog.update(&rust);
    assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "comments" })));
    db.source().discard_changes();
    assert_eq!(db.save_changes().unwrap(), 0);
    assert_eq!((db.post.count().execute().unwrap(), db.comment.count().execute().unwrap()), (2, 2));
}

/// An author gets a copy of a post from before `assign_key`, which has written the keys into the original.
/// What it holds is not new because of that, on any level.
#[test]
fn a_copy_from_before_the_keys_adds_nothing() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut eve = Author { id: db.author.add(&author("Eve")).temporary_key(), ..author("Eve") };
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    rust.posts[0].tags = tagged("", &["new"]).tags;
    rust.posts[0].comments.push(comment("New"));
    let updated = db.blog.update(&rust);
    db.save_changes().unwrap();
    let copy = rust.posts[0].clone();
    updated.assign_key(&mut rust);
    db.blog.update(&rust);
    eve.written.push(copy);
    db.author.update(&eve);
    db.save_changes().unwrap();
    assert_eq!(saved(&db).1, ["First in Rust by Eve"]);
    assert_eq!((db.comment.count().execute().unwrap(), db.tag_name.count().execute().unwrap()), (1, 1));
}

/// Before the save there is no key to assign, and what has none does not count as one that has.
#[test]
fn a_key_that_is_assigned_too_early_is_missing() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(post("First"));
    let updated = db.blog.update(&rust);
    assert!(!updated.assign_key(&mut rust));
    db.save_changes().unwrap();
    db.blog.update(&rust);
    assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "posts" })));
    assert!(updated.assign_key(&mut rust));
    assert_eq!(update_and_save(&db, &mut rust), 0);
}

/// Another new entity is no such one, also when the last one never got its key.
#[test]
fn new_entities_can_come_one_after_another() {
    let db = open_with(&[blog("Rust", Vec::new())]);
    for title in ["One", "Two", "Three"] {
        db.blog.update(&Blog { id: 11, ..blog("Rust", vec![Post { comments: vec![comment(title)], ..post(title) }]) });
        assert_eq!(db.save_changes().unwrap(), if title == "One" { 4 } else { 3 }, "{title}");
    }
    assert_eq!(saved(&db).1, ["One in Rust by -", "Two in Rust by -", "Three in Rust by -"]);
    // The same one again, once the last one has its key.
    for _ in 0..3 {
        let mut visit = Blog { id: 11, ..blog("Rust", vec![Post { comments: vec![Comment { writer_id: 21, text: "Same".into(), ..Comment::default() }], ..post("Four") }]) };
        visit.posts[0].id = 31;
        visit.posts[0].title = "One".into();
        let updated = db.blog.update(&visit);

        assert_eq!(db.save_changes().unwrap(), 1);
        updated.assign_key(&mut visit);
    }
    assert_eq!(query!(db.comment.where_(|c| c.text == "Same")).count().execute().unwrap(), 3);
}

/// A field without `Option` has an entity in any case. An empty one is none beside the foreign key.
#[test]
fn an_empty_entity_beside_a_foreign_key_is_none() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    let other = db.author.add(&author("Other"));
    db.save_changes().unwrap();
    let other = other.key().unwrap() as i32;
    let without = |text: &str| Comment { writer_id: other, text: text.into(), ..Comment::default() };
    db.comment.add(&Comment { post_id: 31, ..without("Added") });
    let mut rust = load(&db, "Rust");
    (rust.posts[0].comments[0].writer_id, rust.posts[0].comments[0].writer) = (other, Author::default());
    rust.posts[0].comments.push(without("Pushed"));
    assert_eq!(update_and_save(&db, &mut rust), 3);
    let read = query!(db.comment.order_by(|c| c.id).select(|c| (c.text, c.writer.name))).to_list().unwrap();
    let names: Vec<(&str, &str)> = read.iter().map(|(text, name)| (text.as_str(), name.as_str())).collect();
    assert_eq!(names, [("Old", "Other"), ("Added", "Other"), ("Pushed", "Other")]);
    assert_eq!(db.author.count().execute().unwrap(), 2);
    // Without the foreign key, it is an entity that is empty.
    db.comment.add(&Comment { post_id: 31, text: "Empty".into(), ..Comment::default() });
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(db.author.count().execute().unwrap(), 3);
}

/// One without a key is what its values are, so another value is another entity.
#[test]
fn entities_without_a_key_are_added_once() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    let visit = |page: &str| Visit { page: page.into(), ..Visit::default() };
    blog.visits.push(visit("/new"));
    blog.visits.push(visit("/"));
    for _ in 0..2 {
        db.blog.update(&blog);
    }
    assert_eq!(update_and_save(&db, &mut blog), 2);
    assert_eq!(update_and_save(&db, &mut blog), 0);
    blog.visits.push(visit("/newer"));
    db.blog.update(&blog);
    blog.visits.pop();
    db.blog.update(&blog);
    assert!(!db.source().has_changes());
    let mut pages = query!(db.visit.select(|v| v.page)).to_list().unwrap();
    pages.sort_unstable();
    assert_eq!((pages, blog.visits.iter().all(|visit| visit.blog_id == 11)), (texts(&["/", "/", "/", "/new"]), true));
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "pages")]
struct Page {
    id: i64,
    views: Vec<View>,
}

/// It has no key, and refers to two others.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "views")]
struct View {
    #[entity(foreign_key = Page)]
    page_id: i64,
    #[entity(foreign_key = Author)]
    reader_id: Option<i32>,
    reader: Option<Author>,
}

#[derive(DbContext)]
struct Site<S: DataSource> {
    author: Table<Author, S>,
    page: Table<Page, S>,
    view: Table<View, S>,
}

fn read_by(reader_id: i32) -> View {
    View { reader_id: Some(reader_id), ..View::default() }
}

/// One without a key that waits gets another foreign key, or another entity in its navigation.
#[test]
fn an_entity_without_a_key_refers_to_another_one() {
    let db = Site::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.author.add_range(&["Ann", "Bob"].map(author));
    let mut page = Page::default();
    let added = db.page.add(&page);
    db.save_changes().unwrap();
    added.assign_key(&mut page);
    let read_by_new = |name: &str| View { reader: Some(author(name)), ..View::default() };
    for view in [read_by(1), read_by(2), read_by_new("Cyd"), read_by_new("Dan"), View::default()] {
        page.views = vec![view];
        db.page.update(&page);
    }
    page.views.insert(0, read_by(2));
    db.page.update(&page);
    page.views[0] = read_by_new("Eve");
    let updated = db.page.update(&page);
    assert_eq!(db.save_changes().unwrap(), 3);
    updated.assign_key(&mut page);
    assert_eq!(query!(db.author.order_by(|a| a.id).select(|a| a.name)).to_list().unwrap(), ["Ann", "Bob", "Eve"]);
    assert_eq!(page.views.iter().map(|view| (view.page_id, view.reader_id)).collect::<Vec<_>>(), [(1, Some(3)), (1, None)]);
    db.page.update(&page);
    assert_eq!(db.save_changes().unwrap(), 0);
}

/// While a save writes it, it is still the same one, also when the entity in its navigation changes. With
/// another foreign key, it is another one.
#[tokio::test]
async fn an_entity_without_a_key_is_written_once() {
    at_every_wait(async |polls| {
        let db = Site::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
        db.ensure_created_async().await.unwrap();
        db.author.add_range(&["Ann", "Bob"].map(author));
        let mut page = Page::default();
        let added = db.page.add(&page);
        db.save_changes_async().await.unwrap();
        added.assign_key(&mut page);
        page.views = vec![read_by(1), View { reader: Some(author("Cyd")), ..View::default() }];
        db.page.update(&page);
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        if !ended {
            page.views[1].reader.as_mut().unwrap().name = "Dan".into();
            page.views.insert(0, read_by(2));
            db.page.update(&page);
            save.await.unwrap();
            db.save_changes_async().await.unwrap();
            let readers = query!(db.view.order_by(|v| v.reader_id).select(|v| v.reader_id)).to_list_async().await.unwrap();
            assert_eq!(readers, [Some(1), Some(2), Some(3)], "after {polls} polls");
        }
        ended
    })
    .await;
}

/// A graph has the blog twice, and both have the new visit. It is one visit, however often they are given.
#[test]
fn an_entity_without_a_key_is_one_in_two_copies_of_its_holder() {
    let db = open_with(&[blog("Rust", vec![Post { author: Some(author("Ann")), ..post("First") }, post("Second")])]);
    db.source().lock().execute_batch("UPDATE posts SET author_id = 21").unwrap();
    let mut ann = query!(db.author.include(|a| a.written).then_include(|p| p.blog).where_(|a| a.id == 21)).single().execute().unwrap();
    for calls in 1..=3 {
        for post in &mut ann.written {
            post.blog.as_mut().unwrap().visits.push(Visit { page: format!("/{calls}"), ..Visit::default() });
        }
        for _ in 0..calls {
            db.author.update(&ann);
        }
        assert_eq!(db.save_changes().unwrap(), 1, "{calls} calls");
    }
}

/// Its key is made of those of two others, which may be new.
#[test]
fn an_entity_gets_its_key_from_those_it_refers_to() {
    #[derive(Entity, Debug, Clone, PartialEq, Default)]
    #[entity(table = "students")]
    struct Student {
        id: i64,
        name: String,
        seats: Vec<Seat>,
    }

    #[derive(Entity, Debug, Clone, PartialEq, Default)]
    #[entity(table = "courses")]
    struct Course {
        id: i64,
        title: String,
    }

    #[derive(Entity, Debug, Clone, PartialEq, Default)]
    #[entity(table = "seats")]
    struct Seat {
        #[entity(key, foreign_key = Student)]
        student_id: i64,
        #[entity(key, foreign_key = Course)]
        course_id: i64,
        row: i32,
        #[entity(auto_include)]
        course: Course,
    }

    #[derive(DbContext)]
    struct School<S: DataSource> {
        student: Table<Student, S>,
        course: Table<Course, S>,
        seat: Table<Seat, S>,
    }

    let db = School::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.source().lock().execute_batch("INSERT INTO sqlite_sequence (name, seq) VALUES ('courses', 50)").unwrap();
    let seat = |title: &str, row: i32| Seat { row, course: Course { title: title.into(), ..Course::default() }, ..Seat::default() };
    let mut ann = Student { name: "Ann".into(), seats: vec![seat("Rust", 1)], ..Student::default() };
    let added = db.student.add(&ann);
    db.save_changes().unwrap();
    added.assign_key(&mut ann);
    ann.seats.push(seat("Zig", 2));
    db.student.update(&ann);
    // It is the same seat with other values, before the save and after it.
    ann.seats[1].row = 3;
    ann.seats[1].course.title = "Go".into();
    db.student.update(&ann);
    ann.seats.push(Seat { course: db.course.find(51).execute().unwrap().unwrap(), row: 9, ..Seat::default() });
    ann.seats.remove(0);
    let updated = db.student.update(&ann);
    db.save_changes().unwrap();
    updated.assign_key(&mut ann);
    let read = || query!(db.seat.order_by(|s| s.course_id).select(|s| (s.student_id, s.course.title, s.row))).to_list().unwrap();
    assert_eq!(read(), [(1, "Rust".into(), 9), (1, "Go".into(), 3)]);
    ann.seats[0].row = 4;
    ann.seats[0].course.title = "Golang".into();
    db.student.update(&ann);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(read(), [(1, "Rust".into(), 9), (1, "Golang".into(), 4)]);
    // Without the key of its course, it is one that was saved and lacks its key.
    ann.seats.push(seat("C", 5));
    let updated = db.student.update(&ann);
    db.save_changes().unwrap();
    db.student.update(&ann);
    assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "seats" })));
    updated.assign_key(&mut ann);
    db.student.update(&ann);
    assert_eq!(db.save_changes().unwrap(), 0);
    assert_eq!((db.course.count().execute().unwrap(), db.seat.count().execute().unwrap()), (3, 3));
    // On its own, it is found by its course too, and stays the same once it has the key of that.
    db.source().discard_changes();
    let course = db.course.find(51).execute().unwrap().unwrap();
    let mut seat = Seat { student_id: 1, course_id: 0, row: 10, course };
    db.seat.update(&seat);
    assert_eq!(db.save_changes().unwrap(), 1);
    seat.course_id = 51;
    seat.course.title = "Rust 2024".into();
    db.seat.update(&seat);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(read()[0], (1, "Rust 2024".into(), 10));
}

/// `assign_key` only writes a foreign key where the entity still has the one that it was given with.
#[test]
fn a_foreign_key_that_has_changed_since_stays() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let bob = db.author.add(&author("Bob"));
    db.save_changes().unwrap();
    let mut rust = load(&db, "Rust");
    for post in &mut rust.posts {
        post.author = Some(author("Eve"));
    }
    let updated = db.blog.update(&rust);
    db.save_changes().unwrap();
    (rust.posts[0].author, rust.posts[0].author_id) = (None, bob.key().map(|key| key as i32));
    assert!(updated.assign_key(&mut rust));
    let keys: Vec<_> = rust.posts.iter().map(|post| (post.author_id, post.author.as_ref().map(|author| author.id))).collect();
    assert_eq!(keys, [(Some(21), None), (Some(23), Some(23))]);
    assert_eq!(update_and_save(&db, &mut rust), 1);
    assert_eq!(saved(&db).1, ["First in Rust by Bob", "Second in Rust by Eve"]);
}

/// The entities get the versions of all saves since their last ones.
#[test]
fn the_last_call_has_every_row_version() {
    let db = open_with(&[blog("Rust", vec![post("First"), post("Second")])]);
    let mut rust = load(&db, "Rust");
    let mut handles = Vec::new();
    for title in ["Changed", "Changed again"] {
        rust.posts[0].title = title.into();
        handles.push(db.blog.update(&rust));
        db.save_changes().unwrap();
    }
    rust.posts[1].title = "Changed, too".into();
    db.post.update(&rust.posts[1]);
    rust.posts[0].comments.push(comment("New"));
    handles.push(db.blog.update(&rust));
    db.save_changes().unwrap();
    // Or all of them, one after another: a post that has a new version already is still found.
    let mut other = rust.clone();
    for updated in &handles {
        updated.assign_key(&mut other);
    }
    handles[2].assign_key(&mut rust);
    assert_eq!(rust.posts.iter().map(|post| post.version).collect::<Vec<_>>(), [3, 2]);
    assert_eq!((&stored(&db, "Rust"), &other), (&rust, &rust));
}

/// A query has found a comment with other values than the ones that the context knew first. What the
/// program has not changed stays as the database has it.
#[test]
fn a_graph_writes_no_column_that_another_context_has_changed() {
    let db = open_with(&[blog("Rust", vec![Post { comments: vec![comment("Old")], ..post("First") }])]);
    let mut rust = load(&db, "Rust");
    db.source().lock().execute_batch("UPDATE comments SET text = 'Of another'").unwrap();
    assert_eq!(db.comment.find(41).execute().unwrap().unwrap().text, "Of another");
    rust.posts[0].comments[0].writer = author("Eve");
    db.blog.update(&rust);
    db.save_changes().unwrap();
    let read = query!(db.comment.select(|c| (c.text, c.writer.name))).to_list().unwrap();
    assert_eq!(read, [("Of another".to_owned(), "Eve".to_owned())]);
}

#[test]
fn a_tree_is_updated_on_all_its_levels() {
    let db = open();
    let node = |name: &str, children: Vec<Node>| Node { name: name.into(), children, ..Node::default() };
    let mut root = node("a", vec![node("b", vec![node("c", Vec::new())]), node("d", Vec::new())]);
    let added = db.node.add(&root);
    db.save_changes().unwrap();
    added.assign_key(&mut root);
    // `c` moves up, `d` below it, and `b` gets another child.
    let mut c = root.children[0].children.remove(0);
    let d = root.children.remove(1);
    c.name = "C".into();
    c.children.push(d);
    root.children.push(c);
    root.children[0].children.push(node("e", vec![node("f", Vec::new())]));
    let updated = db.node.update(&root);
    assert_eq!(db.save_changes().unwrap(), 4);
    updated.assign_key(&mut root);
    let read = query!(db.node.order_by(|n| n.id).select(|n| (n.name, n.parent_id))).to_list().unwrap();
    assert_eq!(read, [("a", None), ("b", Some(1)), ("C", Some(1)), ("d", Some(3)), ("e", Some(2)), ("f", Some(5))].map(|(name, parent)| (name.to_owned(), parent)));
    db.node.update(&root);
    assert!(!db.source().has_changes());
}

// Other sources and saves that are running

#[test]
fn a_source_of_ones_own_queues_a_changed_graph() {
    let outbox = Outbox::default();
    let blogs: Table<Blog, Outbox> = Table::from_source(outbox.clone());
    let mut seven = Blog { id: 7, owner: Some(Author { id: 3, ..author("Eve") }), ..blog("Seven", vec![post("New"), Post { id: 9, blog_id: 1, ..tagged("Old", &["rust"]) }]) };
    let updated = blogs.update(&seven);
    let queued: Vec<String> = outbox.0.borrow().iter().map(|change| change.to_sql(&Sqlite).sql.split_once("\" ").unwrap().0.to_owned()).collect();
    let expected = ["UPDATE \"blogs", "INSERT INTO \"posts", "UPDATE \"posts", "INSERT INTO \"tags", "INSERT INTO \"tag_names", "INSERT INTO \"post_tags"];
    assert_eq!(queued, expected);
    assert!(!updated.assign_key(&mut seven));
    assert_eq!((seven.owner_id, seven.posts.iter().map(|post| post.blog_id).collect::<Vec<_>>()), (Some(3), vec![7, 7]));
}

/// A cancelled save keeps the graph, and the next call takes the place of the last one.
#[tokio::test]
async fn a_cancelled_save_keeps_a_changed_graph() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        rust.posts[0].title = "Changed".into();
        rust.posts.push(post("Second"));
        db.blog.update(&rust);
        let ended = cancel_after(polls, db.save_changes_async()).await;
        if !ended {
            rust.posts[1].title = "Changed, too".into();
            rust.posts[1].comments.push(comment("New"));
            let updated = db.blog.update(&rust);
            db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
            updated.assign_key(&mut rust);
            assert_eq!(whole!(&db, "Rust").as_no_tracking().single_async().await.unwrap(), rust, "after {polls} polls");
        }
        ended
    })
    .await;
}

/// The program drops the transaction while the save writes in it, so that nothing stays of the graph.
#[tokio::test]
async fn a_graph_is_written_again_after_a_dropped_transaction() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        rust.posts[0].title = "Changed".into();
        rust.posts.push(tagged("Second", &["rust"]));
        rust.visits.push(Visit { page: "/".into(), ..Visit::default() });
        db.blog.update(&rust);
        let transaction = db.begin_transaction_async().await.unwrap();
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        drop(transaction);
        if !ended {
            // What the save does then is not of interest here.
            let _ = save.await;
        }
        let updated = db.blog.update(&rust);
        db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        updated.assign_key(&mut rust);
        assert_eq!(whole!(&db, "Rust").as_no_tracking().single_async().await.unwrap(), rust, "after {polls} polls");
        ended
    })
    .await;
}

/// While a save writes the graph, what has changed since is an update of it.
#[tokio::test]
async fn a_graph_changes_while_a_save_writes_it() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        db.blog.add(&blog("Rust", vec![post("First")]));
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let mut rust = whole!(&db, "Rust").single_async().await.unwrap();
        rust.posts[0].title = "Changed".into();
        rust.posts.push(Post { author: Some(author("Eve")), ..tagged("Second", &["rust"]) });
        db.blog.update(&rust);
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        if !ended {
            rust.posts[0].title = "Changed again".into();
            rust.posts[1].title = "Changed, too".into();
            rust.posts[1].author.as_mut().unwrap().name = "Eva".into();
            rust.posts[1].comments.push(comment("New"));
            rust.posts.push(post("Third"));
            let updated = db.blog.update(&rust);
            save.await.unwrap();
            // The first new post has its key now. What came later still waits, and changes once more.
            updated.assign_key(&mut rust);
            assert_eq!((rust.posts[1].id, rust.posts[1].comments[0].id, rust.posts[2].id), (32, 0, 0), "after {polls} polls");
            rust.posts[1].comments[0].text = "Newer".into();
            rust.posts[2].title = "Third, changed".into();
            let updated = db.blog.update(&rust);
            db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
            updated.assign_key(&mut rust);
            assert_eq!(whole!(&db, "Rust").as_no_tracking().single_async().await.unwrap(), rust, "after {polls} polls");
            db.blog.update(&rust);
            assert!(!db.source().has_changes(), "after {polls} polls");
        }
        ended
    })
    .await;
}

// Random changes

/// Changes a blog at random. Of each entity that it changes, there is one copy.
struct Editor {
    random: Random,
    names: usize,
    known: Vec<Author>,
    /// Whether it takes entities with a row out of the lists.
    deletes: bool,
}

impl Editor {
    fn one_in(&mut self, number: usize) -> bool {
        self.random.below(number) == 0
    }

    fn name(&mut self, kind: &str) -> String {
        self.names += 1;
        format!("{kind} {}", self.names)
    }

    /// Changes the author in a navigation, or the one that the foreign key beside it says.
    fn author(&mut self, key: &mut Option<i32>, held: &mut Option<Author>) {
        let known = self.known[self.random.below(self.known.len())].clone();
        match self.random.below(9) {
            0 => *held = Some(author(&self.name("author"))),
            1 => *held = Some(known),
            2 => (*key, *held) = (Some(known.id), None),
            3 => (*key, *held) = (None, None),
            4 => {
                if let Some(author) = held.as_mut().filter(|author| author.name.starts_with("author")) {
                    author.name = self.name("author");
                }
            }
            _ => {}
        }
    }

    fn comment(&mut self) -> Comment {
        Comment { text: self.name("comment"), writer: author(&self.name("author")), ..Comment::default() }
    }

    /// Takes one out of `list`, or all of them. `is_new` tells which ones have no row.
    fn take_out<T>(&mut self, list: &mut Vec<T>, is_new: fn(&T) -> bool) {
        let position = self.random.below(list.len().max(1));
        if self.one_in(6) && list.get(position).is_some_and(|entity| self.deletes || is_new(entity)) {
            list.remove(position);
        } else if self.one_in(20) && (self.deletes || list.iter().all(is_new)) {
            list.clear();
        }
    }

    fn post(&mut self, post: &mut Post) {
        if self.one_in(3) {
            post.title = self.name("post");
        }
        self.author(&mut post.author_id, &mut post.author);
        for comment in &mut post.comments {
            if self.one_in(4) {
                comment.text = self.name("comment");
            }
            if self.one_in(5) {
                comment.writer = if self.one_in(2) { author(&self.name("author")) } else { Author { name: self.name("author"), ..comment.writer.clone() } };
            }
        }
        if self.one_in(3) {
            post.comments.push(self.comment());
        }
        self.take_out(&mut post.comments, |comment| comment.id == 0);
        for tag in &mut post.tags {
            if self.one_in(4) {
                tag.rank += 1;
            }
        }
        self.take_out(&mut post.tags, |tag| tag.post_id == 0);
        let name = ["a", "b", "c", "d"][self.random.below(4)];
        if self.one_in(3) && post.tags.iter().all(|tag| tag.tag_name != name && tag.tag.as_ref().is_none_or(|tag| tag.name != name)) {
            post.tags.push(PostTag { rank: 1, tag: Some(tag(name)), ..PostTag::default() });
        }
    }

    fn blog(&mut self, blog: &mut Blog) {
        self.author(&mut blog.owner_id, &mut blog.owner);
        if self.one_in(4) {
            let name = self.name("theme");
            blog.theme = Some(Theme { name, color: "red".into() });
        }
        let text = self.name("header");
        if self.one_in(3) {
            blog.header.get_or_insert_default().text = text;
        } else if self.one_in(6) && self.deletes {
            blog.header = Some(Header { text, ..Header::default() });
        }
        if self.one_in(4) {
            blog.visits.push(Visit { page: format!("{}", self.random.below(2)), ..Visit::default() });
        }
        for post in &mut blog.posts {
            if self.one_in(2) {
                self.post(post);
            }
        }
        if self.one_in(3) {
            let mut new = post(&self.name("post"));
            self.post(&mut new);
            blog.posts.push(new);
        }
        self.take_out(&mut blog.posts, |post| post.id == 0);
        if self.one_in(6) {
            blog.posts.reverse();
        }
    }
}

/// Whether the database has what the program has. The program lacks an entity where it only set the foreign
/// key, and the names of a tag that was there.
fn check(db: &Db<Blocking>, blog: &Blog, context: &str) {
    let (mut read, mut blog) = (sorted(&stored(db, &blog.name)), sorted(blog));
    read.owner = read.owner.filter(|_| blog.owner.is_some());
    for (read, post) in read.posts.iter_mut().zip(&mut blog.posts) {
        read.author = read.author.take().filter(|_| post.author.is_some());
        read.tags.iter_mut().chain(&mut post.tags).for_each(|tag| tag.tag.as_mut().unwrap().names.clear());
    }
    assert_eq!(read, blog, "{context}");
}

/// After each save, the database has what the two blogs have in memory. The calls are one or more for each
/// save, on a blog or a post alone, and posts go from one blog to the other and back. Some saves fail, and
/// some are rolled back. Now and then the context starts anew.
#[test]
fn random_changes_of_a_graph_are_saved() {
    for seed in 1..=100u64 {
        let random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")]), blog("Go", vec![post("Taken")])]);
        db.author.add_range(&["Ann", "Bob", "Cyd"].map(author));
        db.save_changes().unwrap();
        let known = query!(db.author.where_(|a| a.name == "Ann" || a.name == "Bob" || a.name == "Cyd")).to_list().unwrap();
        assert_eq!(known.len(), 3);
        let mut editor = Editor { random, names: 0, known, deletes: true };
        let mut blogs = ["Rust", "Zig"].map(|name| load(&db, name));
        for round in 0..6 {
            let context = format!("seed {seed}, round {round}");
            let mut updated = [None, None];
            for _ in 0..1 + editor.random.below(3) {
                let changed = editor.random.below(2);
                if editor.one_in(3) && !blogs[changed].posts.is_empty() {
                    let position = editor.random.below(blogs[changed].posts.len());
                    let post = blogs[changed].posts.remove(position);
                    blogs[1 - changed].posts.push(post);
                    updated[1 - changed] = Some(db.blog.update(&blogs[1 - changed]));
                }
                let blog = &mut blogs[changed];
                editor.blog(blog);
                updated[changed] = Some(db.blog.update(blog));
                if editor.one_in(3)
                    && let Some(post) = blog.posts.iter_mut().find(|post| post.id != 0)
                {
                    editor.post(post);
                    db.post.update(post);
                    updated[changed] = Some(db.blog.update(blog));
                }
            }
            let changed = editor.random.below(2);
            if editor.one_in(4) {
                let blog = &mut blogs[changed];
                blog.posts.push(Post { comments: vec![editor.comment()], ..post("Taken") });
                db.blog.update(blog);
                assert!(violates(db.save_changes(), "UNIQUE"), "{context}");
                editor.blog(blog);
                if let Some(taken) = blog.posts.iter_mut().find(|post| post.title == "Taken") {
                    taken.title = editor.name("post");
                }
                updated[changed] = Some(db.blog.update(blog));
            }
            if editor.one_in(3) {
                let transaction = db.begin_transaction().unwrap();
                db.save_changes().unwrap_or_else(|error| panic!("{context}: {error}"));
                transaction.rollback().unwrap();
                if editor.one_in(2) {
                    editor.blog(&mut blogs[changed]);
                }
                updated = [0, 1].map(|number| Some(db.blog.update(&blogs[number])));
            }
            db.save_changes().unwrap_or_else(|error| panic!("{context}: {error}"));
            for (blog, updated) in blogs.iter_mut().zip(updated) {
                if let Some(updated) = updated {
                    updated.assign_key(blog);
                }
                check(&db, blog, &context);
            }
            db.blog.update_range(&blogs);
            assert!(!db.source().has_changes(), "{context}: {:?}", db.source().pending_changes());
            if editor.one_in(4) {
                db.source().discard_changes();
                blogs = blogs.map(|blog| load(&db, &blog.name));
                // One that no post has any more is no new one when it comes back.
                db.tag.to_list().unwrap();
            }
        }
    }
}

/// A new node that waits, as Entity Framework knows it: by the object that it is.
struct Waiting {
    node: Node,
    /// What it was when the context last saw it, and the name of its parent then.
    seen: Option<(Node, Option<String>)>,
}

impl Waiting {
    /// What the context makes of it.
    fn see(&mut self, names: &[&str]) {
        let by_key = || self.node.parent_id.map(|id| names[id as usize - 1].to_owned());
        let parent = match self.seen.take() {
            // It is new, and belongs to the node in whose list it is.
            None => Some(names[0].to_owned()),
            Some((seen, _)) if seen.parent != self.node.parent => self.node.parent.as_ref().map(|parent| parent.name.clone()).or_else(by_key),
            Some((seen, _)) if seen.parent_id != self.node.parent_id => by_key(),
            Some((_, parent)) => parent,
        };
        self.seen = Some((self.node.clone(), parent));
    }

    /// Whether the two were the same, but have other parents: nobody can tell which one is left when the other
    /// one goes.
    fn is_mistaken_for(&self, other: &Waiting) -> bool {
        self.seen.as_ref().zip(other.seen.as_ref()).is_some_and(|(seen, other)| seen.0 == other.0 && seen.1 != other.1)
    }
}

/// Between two calls, new nodes in a list get another name or another parent, and others come. Or some leave,
/// or their order changes. All belong to the right parent after the save. Either they have few names, so that
/// many are alike, and one of them changes at a time. Or each has a name of its own, and many change at once.
#[test]
fn random_changes_of_new_entities_are_saved() {
    let node = |id: i64, name: &str| Node { id, name: name.into(), ..Node::default() };
    for (seed, are_alike) in (1..=200u64).flat_map(|seed| [(seed, true), (seed, false)]) {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let db = open();
        let names = ["Root", "Second", "Third"];
        db.node.add_range(&names.map(|name| node(0, name)));
        db.save_changes().unwrap();
        let mut children: Vec<Waiting> = Vec::new();
        let (mut root, mut updated) = (node(1, "Root"), None);
        let (mut steps, mut number) = (Vec::new(), 0);
        for _ in 0..2 + random.below(5) {
            let mut name = |random: &mut Random| {
                number += 1;
                if are_alike { ["a", "b"][random.below(2)].to_owned() } else { format!("n{number}") }
            };
            let (kind, one) = (random.below(4), random.below(children.len().max(1)));
            if kind == 0 && !children.is_empty() {
                if !children.iter().any(|child| child.is_mistaken_for(&children[one])) {
                    children.remove(one);
                }
                if !are_alike && random.below(2) == 0 {
                    children.reverse();
                }
            } else if kind == 1 || children.is_empty() || !are_alike {
                for _ in 0..1 + random.below(2) {
                    let parent_id = (random.below(4) == 0).then_some(1);
                    children.push(Waiting { node: Node { parent_id, ..node(0, &name(&mut random)) }, seen: None });
                }
            }
            for child in children.iter_mut().enumerate().filter(|(position, child)| child.seen.is_some() && if are_alike { kind > 1 && *position == one } else { kind > 0 }).map(|(_, child)| &mut child.node) {
                let id = 2 + random.below(2) as i64;
                match random.below(if are_alike { 6 } else { 12 }) {
                    0 => child.name = name(&mut random),
                    1 => child.parent_id = Some(id),
                    2 => child.parent_id = None,
                    3 => child.parent = Some(Box::new(node(id, names[id as usize - 1]))),
                    4 => child.parent = Some(Box::new(node(0, &format!("new {}", name(&mut random))))),
                    5 => child.parent = None,
                    _ => {}
                }
            }
            let parent = |node: &Node| node.parent.as_ref().map_or_else(String::new, |parent| format!(" in {}", parent.name));
            steps.push(children.iter().map(|child| format!("{} {:?}{}", child.node.name, child.node.parent_id, parent(&child.node))).collect::<Vec<_>>().join(", "));
            root.children = children.iter().map(|child| child.node.clone()).collect();
            updated = Some(db.node.update(&root));
            children.iter_mut().for_each(|child| child.see(&names));
        }
        db.save_changes().unwrap();
        updated.unwrap().assign_key(&mut root);
        let mut read = query!(db.node.select(|n| (n.id, n.name, Some(n.parent.name)))).to_list().unwrap();
        read.retain(|(_, name, _)| !names.contains(&name.as_str()) && !name.starts_with("new"));
        let expected = root.children.iter().zip(children).map(|(node, child)| (node.id, child.node.name, child.seen.unwrap().1));
        let mut expected: Vec<(i64, String, Option<String>)> = expected.collect();
        // Which one of those that are alike has which key does not matter.
        read.iter_mut().chain(&mut expected).filter(|_| are_alike).for_each(|(id, ..)| *id = 0);
        read.sort_unstable();
        expected.sort_unstable();
        assert_eq!(read, expected, "seed {seed}, alike: {are_alike}: {}", steps.join(" | "));
    }
}

/// Three copies of the blog add new posts, change and take out their own, and change the name, in turns. All
/// posts are there after the save, as if there was one list. One of the copies has no list. Another one comes
/// from a query in between: since then, nobody can tell whether one of the others has lost its new post, or
/// is just the one from the query, so they only add.
#[test]
fn random_changes_of_three_copies_are_saved() {
    for seed in 1..=300u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let posts = if random.below(2) == 0 { Vec::new() } else { vec![post("Old")] };
        let db = open_with(&[blog("Rust", posts.clone())]);
        let mut copies = [db.blog.find(11).execute().unwrap().unwrap(), load(&db, "Rust"), load(&db, "Rust")];
        let (mut steps, last) = (Vec::new(), random.below(6));
        for number in 0..2 + random.below(6) {
            if number == last {
                let before = std::mem::replace(&mut copies[2], load(&db, "Rust"));
                // What the one before brought is no longer in the hands of the program.
                steps.push(format!("load, without {}", before.posts.len()));
                copies[2].visits.extend(before.posts.iter().filter(|post| post.id == 0).map(|post| Visit { page: post.title.clone(), ..Visit::default() }));
            }
            let position = random.below(3);
            let copy = &mut copies[position];
            let new = copy.posts.iter().position(|post| post.id == 0).filter(|_| number < last || position == 2);
            match (random.below(4), new) {
                (0, Some(new)) => copy.posts[new].title = format!("Changed {number}"),
                (1, Some(new)) => drop(copy.posts.remove(new)),
                (2, _) => copy.name = format!("Name {number}"),
                _ => copy.posts.push(post(&format!("New {number}"))),
            }
            let visits = std::mem::take(&mut copy.visits);
            db.blog.update(copy);
            copy.visits = visits;
            steps.push(format!("{position}: {} with {:?}", copy.name, copy.posts.iter().map(|post| post.title.as_str()).collect::<Vec<_>>()));
        }
        db.save_changes().unwrap();
        let mut read = query!(db.post.select(|p| p.title)).to_list().unwrap();
        let of_copies = copies.iter().flat_map(|copy| copy.posts.iter().filter(|post| post.id == 0).map(|post| post.title.clone()).chain(copy.visits.iter().map(|visit| visit.page.clone())));
        let mut expected: Vec<String> = posts.into_iter().map(|post| post.title).chain(of_copies).collect();
        read.sort_unstable();
        expected.sort_unstable();
        assert_eq!(read, expected, "seed {seed}: {}", steps.join(" | "));
    }
}

/// What an update writes does not depend on another copy of the graph that the context knows. Others have
/// changed the rows between the two queries, and the program goes on with the older or the later copy. It takes
/// nothing out, as a copy without one of its posts may be just as another one was.
#[test]
fn random_changes_do_not_depend_on_other_copies() {
    for seed in 1..=150u64 {
        let results = [false, true].map(|knows_other| {
            let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
            db.author.add_range(&["Ann", "Bob", "Cyd"].map(author));
            db.save_changes().unwrap();
            let known = query!(db.author.where_(|a| a.name == "Ann" || a.name == "Bob" || a.name == "Cyd")).to_list().unwrap();
            let mut editor = Editor { random: Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)), names: 0, known, deletes: false };
            let is_older = editor.one_in(2);
            let older = (is_older || knows_other).then(|| load(&db, "Rust"));
            for number in 0..1 + editor.random.below(4) {
                let change = match editor.random.below(7) {
                    0 => format!("UPDATE posts SET title = 'Other {number}', version = version + 1 WHERE id = 32"),
                    1 => format!("UPDATE comments SET text = 'Other {number}' WHERE id = 41"),
                    2 => format!("UPDATE authors SET name = 'Other {number}' WHERE name = 'Gina'"),
                    3 => format!("INSERT INTO posts (blog_id, title, version) VALUES (11, 'Other {number}', 1)"),
                    4 => format!("INSERT INTO comments (post_id, writer_id, text) VALUES (31, 22, 'Other {number}')"),
                    5 => format!("INSERT INTO visits (blog_id, page) VALUES (11, 'Other {number}')"),
                    _ => "UPDATE posts SET blog_id = 12, version = version + 1 WHERE id = 31".to_owned(),
                };
                db.source().lock().execute_batch(&change).unwrap();
            }
            let later = (!is_older || knows_other).then(|| load(&db, "Rust"));
            let mut blog = if is_older { older } else { later }.unwrap();
            let mut results = Vec::new();
            for _ in 0..3 {
                for _ in 0..1 + editor.random.below(2) {
                    editor.blog(&mut blog);
                    let updated = db.blog.update(&blog);
                    if editor.one_in(2) {
                        // The changes of a row in another version than the one that the context knows are written as a
                        // whole, so the statement in the message can be another one.
                        results.push(db.save_changes().map_err(|error| error.to_string().split('`').next().unwrap().to_owned()));
                        updated.assign_key(&mut blog);
                    }
                }
            }
            (is_older, results, rows(&db))
        });
        assert_eq!(results[0], results[1], "seed {seed}");
    }
}

/// All rows of the database.
fn rows(db: &Db<Blocking>) -> Vec<String> {
    let connection = db.source().lock();
    let tables = ["authors", "profiles", "themes", "blogs", "posts", "comments", "tags", "tag_names", "post_tags", "headers", "visits"];
    let rows = tables.into_iter().flat_map(|table| {
        let mut statement = connection.prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2")).unwrap();
        let columns = statement.column_count();
        let read = |row: &rusqlite::Row<'_>| (0..columns).map(|column| row.get(column)).collect::<Result<Vec<rusqlite::types::Value>, _>>();
        statement.query_map([], |row| read(row)).unwrap().map(|row| format!("{table} {:?}", row.unwrap())).collect::<Vec<_>>()
    });
    rows.collect()
}
