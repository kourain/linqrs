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

fn load(db: &Db<Blocking>, name: &str) -> Blog {
    whole!(db, name).single().execute().unwrap()
}

/// The same, which the context does not see.
fn stored(db: &Db<Blocking>, name: &str) -> Blog {
    whole!(db, name).as_no_tracking().single().execute().unwrap()
}

/// The blog with its lists in the order of the database.
fn sorted(blog: &Blog) -> Blog {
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
fn open_with(blogs: &[Blog]) -> Db<Blocking> {
    let db = open();
    db.blog.add_range(blogs);
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

fn comment(text: &str) -> Comment {
    Comment { text: text.into(), writer: author(&format!("Writer of {text}")), ..Comment::default() }
}

fn update_and_save(db: &Db<Blocking>, blog: &mut Blog) -> usize {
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

/// Nothing says whether an entity that is no longer in a list was taken out of it, or was never loaded.
#[test]
fn an_entity_that_is_taken_out_stays_in_the_database() {
    let db = open_with(&[whole_blog()]);
    let mut blog = load(&db, "Rust");
    (blog.owner, blog.theme, blog.header) = (None, None, None);
    blog.posts.remove(1);
    blog.posts[0].comments.clear();
    db.blog.update(&blog);
    assert!(!db.source().has_changes());
    db.post.update(&blog.posts[0]);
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
    let away = rust.posts.split_off(1);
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

/// What an earlier call queued stays when it was given another copy.
#[test]
fn another_copy_does_not_take_out_what_waits() {
    let db = open_with(&[blog("Rust", vec![post("First")])]);
    let mut rust = load(&db, "Rust");
    rust.posts.push(post("Second"));
    rust.posts[0].comments.push(comment("New"));
    let updated = db.blog.update(&rust);
    // A query returns the blog as the database has it, and the post.
    let mut found = query!(db.blog.include(|b| b.posts)).single().execute().unwrap();
    found.name = "Changed".into();
    found.posts.push(post("Third"));
    db.blog.update(&found);
    let mut first = db.post.find(31).execute().unwrap().unwrap();
    first.title = "First again".into();
    db.post.update(&first);
    // The first copy still has its own new entities.
    db.blog.update(&Blog { name: "Changed".into(), ..rust.clone() });
    assert_eq!(db.save_changes().unwrap(), 6);
    assert!(updated.assign_key(&mut rust));
    let (_, mut posts) = saved(&db);
    posts.sort_unstable();
    assert_eq!(posts, ["First again in Changed by -", "Second in Changed by -", "Third in Changed by -"]);
    assert_eq!((rust.posts[1].id > 31, rust.posts[0].comments[0].id), (true, 41));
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
        if self.one_in(4) {
            post.comments.pop_if(|comment| comment.id == 0);
        }
        for tag in &mut post.tags {
            if self.one_in(4) {
                tag.rank += 1;
            }
        }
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
        if self.one_in(5)
            && let Some(position) = blog.posts.iter().position(|post| post.id == 0)
        {
            blog.posts.remove(position);
        }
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
        let mut editor = Editor { random, names: 0, known };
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
            }
        }
    }
}

/// What an update writes does not depend on another copy of the graph that the context knows. Others have
/// changed the rows between the two queries, and the program goes on with the older or the later copy.
#[test]
fn random_changes_do_not_depend_on_other_copies() {
    for seed in 1..=150u64 {
        let results = [false, true].map(|knows_other| {
            let db = open_with(&[whole_blog(), blog("Zig", vec![post("Third")])]);
            db.author.add_range(&["Ann", "Bob", "Cyd"].map(author));
            db.save_changes().unwrap();
            let known = query!(db.author.where_(|a| a.name == "Ann" || a.name == "Bob" || a.name == "Cyd")).to_list().unwrap();
            let mut editor = Editor { random: Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)), names: 0, known };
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
