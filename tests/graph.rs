//! Entities that are added with those in their navigations, as `Add` of Entity Framework goes through
//! the whole graph. What the tests expect is what Entity Framework Core 10 does.

#[macro_use]
#[path = "graph/changes.rs"]
mod changes;
mod db_common;
#[path = "graph/loading.rs"]
mod loading;
#[path = "graph/orphans.rs"]
mod orphans;
#[path = "graph/cloned.rs"]
mod cloned;

use std::cell::RefCell;
use std::rc::Rc;

use db_common::{at_every_wait, cancel_after};
use linqrs::query;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{Change, ChangeQueue, DataSource, DbContext, Entity, QueryError, SharedConnection, Sqlite, Table, TableSchema, Value};

/// Whether the tests of the modules go on with clones of what the queries return.
const CLONES: bool = false;

/// Its key has 32 bits.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "authors")]
struct Author {
    id: i32,
    name: String,
    #[entity(navigation = author_id)]
    written: Vec<Post>,
    /// Its key is the one of the author.
    #[entity(navigation)]
    profile: Option<Profile>,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "profiles")]
struct Profile {
    #[entity(key, foreign_key = Author)]
    author_id: i32,
    bio: String,
}

/// The program chooses its key.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "themes")]
struct Theme {
    #[entity(key)]
    name: String,
    color: String,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(unique)]
    name: String,
    #[entity(foreign_key = Author)]
    owner_id: Option<i32>,
    #[entity(foreign_key = Theme)]
    theme_name: Option<String>,
    owner: Option<Author>,
    theme: Option<Theme>,
    posts: Vec<Post>,
    #[entity(navigation)]
    header: Option<Header>,
    visits: Vec<Visit>,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "headers")]
struct Header {
    id: i64,
    #[entity(foreign_key = Blog, unique)]
    blog_id: i64,
    text: String,
    blog: Option<Box<Blog>>,
}

/// It has no key, so the context never knows one.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "visits")]
struct Visit {
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    page: String,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    #[entity(foreign_key = Author)]
    author_id: Option<i32>,
    #[entity(unique)]
    title: String,
    #[entity(row_version)]
    version: i64,
    blog: Option<Box<Blog>>,
    author: Option<Author>,
    comments: Vec<Comment>,
    tags: Vec<PostTag>,
}

/// It always has its writer.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "comments")]
struct Comment {
    id: i64,
    #[entity(foreign_key = Post)]
    post_id: i64,
    #[entity(foreign_key = Author)]
    writer_id: i32,
    text: String,
    #[entity(auto_include)]
    writer: Author,
}

/// The table between posts and tags, whose key is made of theirs.
#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "post_tags")]
struct PostTag {
    #[entity(key, foreign_key = Post)]
    post_id: i64,
    #[entity(key, foreign_key = Tag)]
    tag_name: String,
    rank: i32,
    tag: Option<Tag>,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "categories")]
struct Category {
    id: i64,
    name: String,
    tags: Vec<Tag>,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "tags")]
struct Tag {
    #[entity(key)]
    name: String,
    color: String,
    #[entity(foreign_key = Category)]
    category_id: Option<i64>,
    names: Vec<TagName>,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "tag_names")]
struct TagName {
    id: i64,
    #[entity(foreign_key = Tag)]
    tag_name: String,
    text: String,
}

#[derive(Entity, Debug, Clone, PartialEq, Default)]
#[entity(table = "nodes")]
struct Node {
    id: i64,
    name: String,
    #[entity(foreign_key = Node)]
    parent_id: Option<i64>,
    parent: Option<Box<Node>>,
    children: Vec<Node>,
}

type Blocking = SharedConnection<rusqlite::Connection>;
type Async = SharedConnection<SqliteConnection>;

#[derive(DbContext)]
struct Db<S: DataSource> {
    author: Table<Author, S>,
    profile: Table<Profile, S>,
    theme: Table<Theme, S>,
    blog: Table<Blog, S>,
    header: Table<Header, S>,
    visit: Table<Visit, S>,
    post: Table<Post, S>,
    comment: Table<Comment, S>,
    post_tag: Table<PostTag, S>,
    category: Table<Category, S>,
    tag: Table<Tag, S>,
    tag_name: Table<TagName, S>,
    node: Table<Node, S>,
}

/// Each table has other keys, so that no wrong one is right by chance: the first blog is 11, the first
/// author 21, the first post 31, the first comment 41 and the first header 51.
const FIRST_KEYS: &str = "INSERT INTO sqlite_sequence (name, seq) VALUES ('blogs', 10), ('authors', 20), ('posts', 30), ('comments', 40), ('headers', 50)";

fn open() -> Db<Blocking> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.source().lock().execute_batch(FIRST_KEYS).unwrap();
    db
}

async fn open_async() -> Db<Async> {
    let db = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    linqrs::query::sqlx::query(FIRST_KEYS).execute(&mut *db.source().lock().await.unwrap()).await.unwrap();
    db
}

fn author(name: &str) -> Author {
    Author { name: name.into(), ..Author::default() }
}

fn blog(name: &str, posts: Vec<Post>) -> Blog {
    Blog { name: name.into(), posts, ..Blog::default() }
}

fn post(title: &str) -> Post {
    Post { title: title.into(), version: 1, ..Post::default() }
}

fn tag(name: &str) -> Tag {
    let names = vec![TagName { text: format!("the {name}"), ..TagName::default() }];
    Tag { name: name.into(), color: "red".into(), names, ..Tag::default() }
}

fn tagged(title: &str, tags: &[&str]) -> Post {
    let tags = tags.iter().map(|name| PostTag { rank: 1, tag: Some(tag(name)), ..PostTag::default() }).collect();
    Post { tags, ..post(title) }
}

/// The names of the blogs with their owners and themes, and the titles of the posts with their blogs and
/// authors, from the database.
fn saved(db: &Db<Blocking>) -> (Vec<String>, Vec<String>) {
    let name = |name: Option<String>| name.unwrap_or_else(|| "-".into());
    let blogs = query!(db.blog.order_by(|b| b.id).select(|b| (b.name, Some(b.owner.name), b.theme_name))).to_list().unwrap();
    let posts = query!(db.post.order_by(|p| p.id).select(|p| (p.title, Some(p.blog.name), Some(p.author.name)))).to_list().unwrap();
    let blogs = blogs.into_iter().map(|(blog, owner, theme)| format!("{blog} of {} in {}", name(owner), name(theme))).collect();
    (blogs, posts.into_iter().map(|(post, blog, author)| format!("{post} in {} by {}", name(blog), name(author))).collect())
}

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| text.to_string()).collect()
}

fn violates<T: std::fmt::Debug>(result: Result<T, QueryError>, constraint: &str) -> bool {
    result.unwrap_err().to_string().contains(&format!("{constraint} constraint failed"))
}

/// A blog with an entity in every navigation, on three levels.
fn whole_blog() -> Blog {
    let first = Post {
        author: Some(Author { profile: Some(Profile { bio: "writes".into(), ..Profile::default() }), ..author("Finn") }),
        comments: vec![Comment { text: "Good".into(), writer: author("Gina"), ..Comment::default() }, Comment { text: "Bad".into(), writer: author("Hugo"), ..Comment::default() }],
        ..tagged("First", &["rust", "sql"])
    };
    Blog {
        owner: Some(author("Eve")),
        theme: Some(Theme { name: "dark".into(), color: "black".into() }),
        header: Some(Header { text: "Welcome".into(), ..Header::default() }),
        visits: vec![Visit { page: "/".into(), ..Visit::default() }, Visit { page: "/".into(), ..Visit::default() }],
        ..blog("Rust", vec![first, post("Second")])
    }
}

/// What is in the database after `whole_blog` is saved, and in the entity after `assign_key`.
fn check_whole_blog(blog: &Blog) {
    let (first, second) = (&blog.posts[0], &blog.posts[1]);
    let owner = blog.owner.as_ref().unwrap();
    assert_eq!((blog.id, blog.owner_id, owner.name.as_str(), blog.theme_name.as_deref()), (11, Some(owner.id), "Eve", Some("dark")));
    assert_eq!((blog.header.as_ref().map(|header| (header.id, header.blog_id)), blog.visits.iter().map(|visit| visit.blog_id).collect::<Vec<_>>()), (Some((51, 11)), vec![11, 11]));
    assert_eq!([(first.id, first.blog_id), (second.id, second.blog_id)], [(31, 11), (32, 11)]);
    let finn = first.author.as_ref().unwrap();
    assert_eq!((first.author_id, finn.name.as_str(), finn.profile.as_ref().map(|profile| profile.author_id)), (Some(finn.id), "Finn", Some(finn.id)));
    for (comment, (id, writer)) in first.comments.iter().zip([(41, "Gina"), (42, "Hugo")]) {
        assert_eq!((comment.id, comment.post_id, comment.writer_id, comment.writer.name.as_str()), (id, 31, comment.writer.id, writer));
    }
    let mut people = [owner.id, finn.id, first.comments[0].writer_id, first.comments[1].writer_id];
    people.sort_unstable();
    assert_eq!(people, [21, 22, 23, 24]);
    let tags: Vec<_> = first.tags.iter().map(|tag| (tag.post_id, tag.tag_name.as_str(), tag.tag.as_ref().unwrap().names[0].tag_name.as_str())).collect();
    assert_eq!(tags, [(31, "rust", "rust"), (31, "sql", "sql")]);
}

// The whole graph

#[test]
fn an_entity_is_added_with_those_in_its_navigations() {
    let db = open();
    let mut blog = whole_blog();
    let added = db.blog.add(&blog);
    assert_eq!((added.key(), added.assign_key(&mut blog)), (None, false));
    assert_eq!(db.save_changes().unwrap(), 20);
    assert!(added.assign_key(&mut blog));
    assert_eq!(added.key(), Some(11));
    check_whole_blog(&blog);
    assert_eq!(saved(&db), (texts(&["Rust of Eve in dark"]), texts(&["First in Rust by Finn", "Second in Rust by -"])));

    // It is what the database has, and the context tracks all of it.
    db.source().discard_changes();
    let include = query!(db.blog.include(|b| b.owner).include(|b| b.theme).include(|b| b.header).include(|b| b.visits).include(|b| b.posts).then_include(|p| p.tags).then_include(|t| t.tag).then_include(|t| t.names));
    let include = query!(include.include(|b| b.posts).then_include(|p| p.author).then_include(|a| a.profile).include(|b| b.posts).then_include(|p| p.comments));
    assert_eq!(include.single().execute().unwrap(), blog);
}

#[tokio::test]
async fn an_entity_is_added_with_those_in_its_navigations_async() {
    let db = open_async().await;
    let mut blog = whole_blog();
    let added = db.blog.add(&blog);
    assert_eq!(db.save_changes_async().await.unwrap(), 20);
    assert!(added.assign_key(&mut blog));
    check_whole_blog(&blog);
    let posts = query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.blog.name, Some(p.author.name)))).to_list_async().await.unwrap();
    assert_eq!(posts, [("First".into(), "Rust".into(), Some("Finn".into())), ("Second".into(), "Rust".into(), None)]);
}

/// The context knows the rows by their new keys, so an update of the same entities changes nothing.
#[test]
fn entities_that_were_added_together_are_tracked() {
    let db = open();
    let mut blog = whole_blog();
    let added = db.blog.add(&blog);
    db.save_changes().unwrap();
    added.assign_key(&mut blog);
    assert_eq!(db.source().tracked_count(), 18, "all but the visits, which have no key");
    db.blog.update(&blog);
    db.author.update(blog.owner.as_ref().unwrap());
    db.post.update_range(&blog.posts);
    db.comment.update_range(&blog.posts[0].comments);
    db.post_tag.update_range(&blog.posts[0].tags);
    assert!(!db.source().has_changes());
    blog.posts[1].title = "Last".into();
    db.post.update(&blog.posts[1]);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).params, [Value::Text("Last".into()), Value::Int(32), Value::Int(1)]);
}

#[test]
fn new_entities_are_added_from_either_side() {
    let db = open();
    let mut with_blog = Post {
        blog: Some(Box::new(Blog { owner: Some(author("Eve")), ..blog("Rust", vec![post("Sibling")]) })),
        author: Some(author("Finn")),
        ..post("First")
    };
    let added = db.post.add(&with_blog);
    assert_eq!(db.save_changes().unwrap(), 5);
    assert!(added.assign_key(&mut with_blog));
    assert_eq!(saved(&db), (texts(&["Rust of Eve in -"]), texts(&["Sibling in Rust by -", "First in Rust by Finn"])));
    let blog = with_blog.blog.as_ref().unwrap();
    assert_eq!((with_blog.id, with_blog.blog_id, blog.id, blog.posts[0].id, blog.posts[0].blog_id), (32, 11, 11, 31, 11));

    // One to one: the foreign key is on either side.
    let header = Header { text: "Welcome".into(), blog: Some(Box::new(self::blog("Zig", Vec::new()))), ..Header::default() };
    db.header.add(&header);
    let writer = Author { profile: Some(Profile { bio: "writes".into(), ..Profile::default() }), ..author("Gina") };
    db.author.add(&writer);
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(query!(db.header.select(|h| Some(h.blog.name))).to_list().unwrap(), [Some("Zig".into())]);
    assert_eq!(query!(db.profile.select(|p| p.author_id)).to_list().unwrap(), [23]);
}

#[test]
fn a_tree_is_added_with_all_its_levels() {
    let node = |name: &str, children: Vec<Node>| Node { name: name.into(), children, ..Node::default() };
    let db = open();
    let mut root = node("root", vec![node("a", vec![node("a1", Vec::new()), node("a2", vec![node("a21", Vec::new())])]), node("b", Vec::new())]);
    let added = db.node.add(&root);
    // A child brings its parents, and those their other children.
    let parent = Node { parent: Some(Box::new(node("top", vec![node("uncle", Vec::new())]))), ..node("middle", vec![node("sibling", Vec::new())]) };
    let mut leaf = Node { parent: Some(Box::new(parent)), ..node("leaf", Vec::new()) };
    let added_leaf = db.node.add(&leaf);
    assert_eq!(db.save_changes().unwrap(), 11);
    assert!(added.assign_key(&mut root) && added_leaf.assign_key(&mut leaf));
    let nodes = query!(db.node.select(|n| (n.name, Some(n.parent.name)))).to_list().unwrap();
    let mut nodes: Vec<_> = nodes.iter().map(|(name, parent)| (name.as_str(), parent.as_deref().unwrap_or("-"))).collect();
    nodes.sort_unstable();
    let expected = [("a", "root"), ("a1", "a"), ("a2", "a"), ("a21", "a2"), ("b", "root"), ("leaf", "middle"), ("middle", "top"), ("root", "-"), ("sibling", "middle"), ("top", "-"), ("uncle", "top")];
    assert_eq!(nodes, expected);

    fn check(node: &Node, db: &Db<Blocking>) {
        let found = db.node.find(node.id).execute().unwrap().unwrap();
        assert_eq!((&found.name, found.parent_id), (&node.name, node.parent_id));
        for child in &node.children {
            assert_eq!(child.parent_id, Some(node.id));
            check(child, db);
        }
        node.parent.iter().for_each(|parent| check(parent, db));
    }
    check(&root, &db);
    check(&leaf, &db);
}

// Which key counts

/// A navigation decides, and not the foreign key beside it.
#[test]
fn the_navigation_counts_and_not_the_foreign_key() {
    let db = open();
    let mut old = blog("Old", Vec::new());
    db.blog.add(&old).assign_key(&mut old);
    db.save_changes().unwrap();
    let old = db.blog.first().execute().unwrap();
    let mut posts = [
        Post { blog_id: 99, blog: Some(Box::new(old.clone())), ..post("Known") },
        Post { blog_id: old.id, blog: Some(Box::new(blog("New", Vec::new()))), ..post("New one") },
        Post { blog_id: old.id, blog: None, author_id: None, ..post("Alone") },
    ];
    let added = db.post.add_range(&posts);
    let mut holder = blog("Holder", vec![Post { blog_id: old.id, ..post("Held") }]);
    let added_holder = db.blog.add(&holder);
    assert_eq!(db.save_changes().unwrap(), 6);
    let expected = texts(&["Known in Old by -", "New one in New by -", "Alone in Old by -", "Held in Holder by -"]);
    assert_eq!(saved(&db).1, expected);
    for (added, post) in added.iter().zip(&mut posts) {
        assert!(added.assign_key(post));
    }
    assert!(added_holder.assign_key(&mut holder));
    assert_eq!((posts.each_ref().map(|post| post.blog_id), holder.posts[0].blog_id), ([11, 12, 11], 13));
}

/// The entity that holds the list is the one to which its items refer, whatever they hold themselves.
#[test]
fn the_navigation_back_is_the_entity_that_holds_it() {
    let db = open();
    let empty = blog("Rust", Vec::new());
    let other = Post { blog: Some(Box::new(blog("Other", vec![post("Lost")]))), ..post("Second") };
    let mut rust = blog("Rust", vec![Post { blog: Some(Box::new(empty.clone())), ..post("First") }, other]);
    rust.header = Some(Header { text: "Welcome".into(), blog: Some(Box::new(empty)), ..Header::default() });
    let added = db.blog.add(&rust);
    let zig = Blog { header: Some(Header { text: "Lost".into(), ..Header::default() }), ..blog("Zig", Vec::new()) };
    db.header.add(&Header { text: "Of Zig".into(), blog: Some(Box::new(zig)), ..Header::default() });
    assert_eq!(db.save_changes().unwrap(), 6);
    assert_eq!(saved(&db), (texts(&["Rust of - in -", "Zig of - in -"]), texts(&["First in Rust by -", "Second in Rust by -"])));
    assert_eq!(query!(db.header.order_by(|h| h.id).select(|h| h.text)).to_list().unwrap(), ["Welcome", "Of Zig"]);
    // The copies get its key, and the other blog has none.
    added.assign_key(&mut rust);
    let copies = rust.posts.iter().map(|post| post.blog.as_ref()).chain([rust.header.as_ref().unwrap().blog.as_ref()]);
    assert_eq!(copies.map(|blog| blog.unwrap().id).collect::<Vec<_>>(), [11, 0, 11]);
    assert_eq!((rust.posts[1].blog_id, &rust.posts[1].blog.as_ref().unwrap().posts[0]), (11, &post("Lost")));
}

/// Two entity types may share a table. One of the other type is no copy of the holder, and its foreign
/// key is another one.
#[test]
fn an_entity_of_another_type_is_no_copy_of_the_holder() {
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "blogs")]
    struct Edited {
        id: i64,
        name: String,
        #[entity(foreign_key = Author)]
        editor_id: Option<i32>,
    }
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "posts")]
    struct Entry {
        id: i64,
        #[entity(foreign_key = Edited)]
        blog_id: i64,
        title: String,
        version: i64,
        blog: Option<Edited>,
    }
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "blogs")]
    struct Owned {
        id: i64,
        name: String,
        #[entity(foreign_key = Author)]
        owner_id: Option<i32>,
        owner: Option<Author>,
        posts: Vec<Entry>,
    }

    let db = open();
    let blogs: Table<Owned, Blocking> = Table::from_source(db.source().clone());
    let edited = Edited { id: 0, name: "Rust".into(), editor_id: None };
    let entry = Entry { id: 0, blog_id: 0, title: "First".into(), version: 1, blog: Some(edited.clone()) };
    let mut rust = Owned { id: 0, name: "Rust".into(), owner_id: None, owner: Some(author("Eve")), posts: vec![entry] };
    let added = blogs.add(&rust);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert!(added.assign_key(&mut rust));
    assert_eq!((rust.id, rust.owner_id, rust.posts[0].blog_id, rust.posts[0].blog.as_ref()), (11, Some(21), 11, Some(&edited)));
}

/// A key that the program chooses goes into the foreign keys, too.
#[test]
fn keys_that_are_not_generated_are_set() {
    let db = open();
    db.theme.add(&Theme { name: "dark".into(), color: "black".into() });
    db.save_changes().unwrap();
    let dark = db.theme.find("dark").execute().unwrap().unwrap();
    let mut blogs = [
        Blog { theme: Some(dark), theme_name: Some("other".into()), ..blog("One", Vec::new()) },
        Blog { theme: Some(Theme { name: "light".into(), color: "white".into() }), ..blog("Two", Vec::new()) },
        Blog { id: 5, ..blog("Three", vec![post("First")]) },
    ];
    let added = db.blog.add_range(&blogs);
    assert_eq!(db.save_changes().unwrap(), 5);
    assert!(added.iter().zip(&mut blogs).all(|(added, blog)| added.assign_key(blog)));
    assert_eq!(blogs.each_ref().map(|blog| (blog.id, blog.theme_name.as_deref())), [(11, Some("dark")), (12, Some("light")), (5, None)]);
    assert_eq!((blogs[2].posts[0].id, blogs[2].posts[0].blog_id), (31, 5));
    assert_eq!(saved(&db).0, ["Three of - in -", "One of - in dark", "Two of - in light"]);
    // The context knows them, so nothing changed.
    db.blog.update_range(&blogs);
    db.post.update(&blogs[2].posts[0]);
    assert!(!db.source().has_changes());
}

/// Keys of 16 bits have no temporary ones that a program could use, but the context has.
#[test]
fn entities_with_small_keys_are_added_together() {
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "rooms")]
    struct Room {
        id: i16,
        seats: Vec<Seat>,
    }
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "seats")]
    struct Seat {
        id: u8,
        #[entity(foreign_key = Room)]
        room_id: i16,
    }

    let db = open();
    for table in [TableSchema::of::<Room>(), TableSchema::of::<Seat>()] {
        db.source().lock().execute_batch(table.create_sql()).unwrap();
    }
    let rooms: Table<Room, Blocking> = Table::from_source(db.source().clone());
    let mut both = [1, 2].map(|seats| Room { id: 0, seats: vec![Seat { id: 0, room_id: 0 }; seats] });
    let added = rooms.add_range(&both);
    assert_eq!(db.save_changes().unwrap(), 5);
    assert!(added.iter().zip(&mut both).all(|(added, room)| added.assign_key(room)));
    let seats = |room: &Room| (room.id, room.seats.iter().map(|seat| (seat.id, seat.room_id)).collect::<Vec<_>>());
    assert_eq!(both.each_ref().map(seats), [(1, vec![(1, 1)]), (2, vec![(2, 2), (3, 2)])]);
}

// Entities that the context knows

#[test]
fn an_entity_that_the_context_knows_is_not_added_again() {
    let db = open();
    db.author.add_range(&["Loaded", "Saved"].map(author));
    db.save_changes().unwrap();
    db.source().discard_changes();
    // It was loaded, a save wrote it, or it waits to be added.
    let loaded = db.author.find(21).execute().unwrap().unwrap();
    let mut saved_one = db.author.find(22).execute().unwrap().unwrap();
    saved_one.name = "Saved again".into();
    db.author.update(&saved_one);
    db.save_changes().unwrap();
    let mut waiting = author("Waiting");
    waiting.id = db.author.add(&waiting).temporary_key();

    let by = |author: &Author, title: &str| Post { blog_id: 0, author: Some(author.clone()), ..post(title) };
    let old_copy = Author { name: "Saved".into(), ..saved_one.clone() };
    let mut rust = blog("Rust", vec![by(&loaded, "One"), by(&loaded, "Two"), by(&old_copy, "Three"), by(&waiting, "Four"), by(&waiting, "Five")]);
    let added = db.blog.add(&rust);
    assert_eq!(db.save_changes().unwrap(), 7);
    let expected = ["One in Rust by Loaded", "Two in Rust by Loaded", "Three in Rust by Saved again", "Four in Rust by Waiting", "Five in Rust by Waiting"];
    assert_eq!(saved(&db).1, expected, "an old copy changes nothing");
    assert!(added.assign_key(&mut rust));
    assert_eq!(rust.posts.iter().map(|post| (post.author_id, post.author.as_ref().unwrap().id)).collect::<Vec<_>>(), [21, 21, 22, 23, 23].map(|id| (Some(id), id)));
}

/// The context does not look into an entity that it knows.
#[test]
fn what_a_known_entity_holds_is_not_added() {
    let db = open();
    db.blog.add(&blog("Old", vec![post("First")]));
    db.save_changes().unwrap();
    let mut old = query!(db.blog.include(|b| b.posts)).first().execute().unwrap();
    old.posts.push(post("Below"));
    old.name = "Changed".into();
    let mut second = Post { blog: Some(Box::new(old)), ..post("Second") };
    let added = db.post.add(&second);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db), (texts(&["Old of - in -"]), texts(&["First in Old by -", "Second in Old by -"])));
    added.assign_key(&mut second);
    assert_eq!((second.id, second.blog_id, second.blog.unwrap().posts[1].id), (32, 11, 0));
}

/// As in Entity Framework, `add` is for new entities, also when they have a key.
#[test]
fn an_unknown_entity_with_a_key_is_new() {
    let db = open();
    db.blog.add(&blog("Old", vec![post("First")]));
    db.save_changes().unwrap();
    let old = query!(db.blog.include(|b| b.posts)).as_no_tracking().first().execute().unwrap();
    db.source().discard_changes();

    // The row is there, but this context has not loaded it.
    let second = Post { blog: Some(Box::new(old.clone())), ..post("Second") };
    db.post.add(&second);
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.source().discard_changes();
    db.blog.add(&Blog { id: 0, ..Blog { name: "New".into(), ..old.clone() } });
    assert!(violates(db.save_changes(), "UNIQUE"));
    assert_eq!((db.blog.count().execute().unwrap(), db.post.count().execute().unwrap()), (1, 1), "nothing was saved");
    db.source().discard_changes();

    // One with a free key gets that.
    db.post.add(&Post { blog: Some(Box::new(Blog { id: 70, ..blog("New", vec![Post { id: 80, ..post("Third") }]) })), ..second });
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(query!(db.post.order_by(|p| p.id).select(|p| (p.id, p.blog_id))).to_list().unwrap(), [(31, 11), (80, 70), (81, 70)]);
}

/// A post in the list of a new blog moves there, with its other changes, as it does in Entity Framework.
#[test]
fn a_known_entity_moves_to_the_new_one_that_holds_it() {
    let db = open();
    db.blog.add(&blog("Old", ["First", "Second", "Third", "Fourth"].map(post).to_vec()));
    db.save_changes().unwrap();
    let mut old = query!(db.blog.include(|b| b.posts)).first().execute().unwrap();
    let (fourth, third) = (old.posts.pop().unwrap(), old.posts.pop().unwrap());
    let mut moved = old.posts.remove(0);
    moved.title = "Moved".into();
    // One that is to be deleted stays so.
    db.post.remove(&third);
    let mut waiting = Post { blog_id: 11, comments: vec![Comment { text: "Old".into(), writer: author("Gina"), ..Comment::default() }], ..post("Waiting") };
    waiting.id = db.post.add(&waiting).temporary_key();
    waiting.title = "Waited".into();
    waiting.comments[0].text = "New".into();

    let mut new = blog("New", vec![moved, third, waiting, post("Fifth")]);
    let added = db.blog.add(&new);
    assert_eq!(db.save_changes().unwrap(), 7);
    let expected = ["Moved in New by -", "Second in Old by -", "Fourth in Old by -", "Waited in New by -", "Fifth in New by -"];
    assert_eq!(saved(&db).1, expected);
    assert_eq!(query!(db.comment.select(|c| (c.post_id, c.text, c.writer.name))).to_list().unwrap(), [(35, "New".into(), "Gina".into())]);
    assert!(added.assign_key(&mut new));
    assert_eq!(new.posts.iter().map(|post| (post.id, post.blog_id, post.version)).collect::<Vec<_>>(), [(31, 12, 2), (33, 12, 1), (35, 12, 1), (36, 12, 1)]);
    assert_eq!((new.posts[2].comments[0].id, new.posts[2].comments[0].post_id, new.posts[2].comments[0].writer_id), (41, 35, 21));

    // Nothing is left to write, and the last blog keeps a post that two have.
    db.post.update(&new.posts[0]);
    assert!(!db.source().has_changes());
    for name in ["A", "B"] {
        db.blog.add(&blog(name, vec![fourth.clone()]));
    }
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(saved(&db).1[2], "Fourth in B by -");
}

/// Two values are two entities, since Rust has no two names for one. An entity whose key the program
/// chooses is the same one by its key.
#[test]
fn equal_entities_are_added_once_only_by_their_key() {
    let db = open();
    let with = |title: &str| Post { author: Some(author("Finn")), ..tagged(title, &["rust"]) };
    db.blog.add(&blog("Rust", vec![with("First"), with("Second")]));
    db.post.add(&Post { blog_id: 0, blog: Some(Box::new(blog("Zig", Vec::new()))), ..tagged("Third", &["rust", "zig"]) });
    assert_eq!(db.save_changes().unwrap(), 15);
    assert_eq!((db.author.count().execute().unwrap(), db.tag.count().execute().unwrap(), db.tag_name.count().execute().unwrap()), (2, 2, 2));
    assert_eq!(query!(db.post_tag.order_by(|t| t.post_id).then_by(|t| t.tag_name).select(|t| t.tag_name)).to_list().unwrap(), ["rust", "rust", "rust", "zig"]);

    // The same key twice in one list is an error, and no line is lost.
    let with_tag = tagged("Fourth", &["zig"]);
    let without = Post { tags: vec![PostTag { tag_name: "zig".into(), rank: 1, ..PostTag::default() }], ..post("Fourth") };
    for mut twice in [with_tag, without] {
        twice.tags.push(PostTag { rank: 2, ..twice.tags[0].clone() });
        let mut go = blog("Go", vec![twice]);
        for _ in 0..2 {
            go.id = db.blog.add(&go).temporary_key();
            assert!(violates(db.save_changes(), "UNIQUE"));
        }
        db.source().discard_changes();
    }
}

/// An entity that waits to be added is found by the key that the program chose, also as one that refers
/// to a new one. Then it is added again, as with a temporary key, with what it holds by now.
#[test]
fn a_waiting_entity_with_a_key_belongs_to_the_new_one_that_holds_it() {
    let db = open();
    let writer = Author { id: 7, ..author("Gina") };
    let mut first = Post { id: 9, author: Some(writer), blog: Some(Box::new(blog("Rust", Vec::new()))), ..tagged("First", &["rust", "sql"]) };
    db.post.add(&first);
    let mut languages = Category { name: "Languages".into(), tags: vec![Tag { color: "blue".into(), ..tag("rust") }, tag("go")], ..Category::default() };
    let added = db.category.add(&languages);
    db.category.add(&Category { name: "Databases".into(), tags: vec![Tag { names: Vec::new(), ..tag("sql") }], ..Category::default() });
    first.blog = None;
    db.blog.add(&blog("New", vec![first]));
    assert_eq!(db.save_changes().unwrap(), 12);
    assert_eq!(saved(&db), (texts(&["New of - in -"]), texts(&["First in New by Gina"])));
    let tags = query!(db.tag.order_by(|t| t.name).select(|t| (t.name, t.color, t.category_id, t.names.count()))).to_list().unwrap();
    let expected = [("go", "red", 1, 1), ("rust", "blue", 1, 1), ("sql", "red", 2, 0)];
    assert_eq!(tags, expected.map(|(name, color, category, names)| (name.to_owned(), color.to_owned(), Some(category), names)));
    assert!(added.assign_key(&mut languages));
    assert_eq!(languages.tags.iter().map(|tag| (tag.category_id, tag.names[0].id)).collect::<Vec<_>>(), [(Some(1), 1), (Some(1), 2)]);
}

// Saves that fail

/// The entity is added again by its temporary key, and takes its place with all that came with it.
#[test]
fn a_failed_save_can_be_corrected_with_its_related_entities() {
    // The program may have chosen its key.
    for id in [0, 12] {
        let db = open();
        db.blog.add(&blog("Old", vec![post("Taken")]));
        db.save_changes().unwrap();
        let mut rust = Blog { id, owner: Some(author("Eve")), ..blog("Rust", vec![tagged("First", &["rust"]), post("Taken")]) };
        let added = db.blog.add(&rust);
        let extra = db.post.add(&Post { blog_id: added.temporary_key(), ..post("Extra") });
        for _ in 0..2 {
            assert!(violates(db.save_changes(), "UNIQUE"));
        }
        assert!(!added.assign_key(&mut rust));

        rust.id = added.temporary_key();
        rust.posts[1].title = "Free".into();
        rust.posts.push(post("Third"));
        let again = db.blog.add(&rust);
        assert_eq!(db.source().pending_changes().len(), 9);
        assert_eq!(db.save_changes().unwrap(), 9);
        assert!(again.assign_key(&mut rust));
        assert_eq!((again.key(), rust.id, rust.owner_id), (Some(12), 12, Some(21)));
        let (blogs, mut posts) = saved(&db);
        posts.sort_unstable();
        assert_eq!(blogs, ["Old of - in -", "Rust of Eve in -"]);
        assert_eq!(posts, ["Extra in Rust by -", "First in Rust by -", "Free in Rust by -", "Taken in Old by -", "Third in Rust by -"]);
        assert_eq!((extra.key().is_some(), db.author.count().execute().unwrap(), db.tag.count().execute().unwrap()), (true, 1, 1));
        for post in &rust.posts {
            assert_eq!(db.post.find(post.id).execute().unwrap().map(|found| (found.title, found.blog_id)), Some((post.title.clone(), 12)));
        }
    }
}

/// The same before a save: what is added last counts.
#[test]
fn an_entity_that_is_added_again_brings_what_it_holds_by_then() {
    let db = open();
    let mut rust = Blog { owner: Some(author("Eve")), ..blog("Rust", vec![tagged("First", &["rust"]), post("Second")]) };
    rust.id = db.blog.add(&rust).temporary_key();
    db.blog.add(&blog("Zig", vec![post("Third")]));
    rust.posts.remove(0);
    rust.posts.push(post("Fourth"));
    rust.owner = Some(author("Finn"));
    let added = db.blog.add(&rust);
    assert_eq!(db.save_changes().unwrap(), 6);
    assert!(added.assign_key(&mut rust));
    let (mut blogs, mut posts) = saved(&db);
    blogs.sort_unstable();
    posts.sort_unstable();
    assert_eq!((blogs, posts), (texts(&["Rust of Finn in -", "Zig of - in -"]), texts(&["Fourth in Rust by -", "Second in Rust by -", "Third in Zig by -"])));
    assert_eq!((db.author.count().execute().unwrap(), db.tag.count().execute().unwrap()), (1, 0));
}

/// `update` is given the entity with those in its navigations, and a change of ones own is about the entity
/// alone.
#[test]
fn a_corrected_entity_keeps_what_was_added_with_it() {
    let db = open();
    db.blog.add(&blog("Taken", Vec::new()));
    db.save_changes().unwrap();
    for name in ["update", "queue"] {
        let mut rust = blog("Taken", vec![post(&format!("First by {name}"))]);
        let added = db.blog.add(&rust);
        assert!(violates(db.save_changes(), "UNIQUE"));
        let copy = Blog { id: added.temporary_key(), ..blog(name, if name == "update" { rust.posts.clone() } else { Vec::new() }) };
        if name == "update" {
            db.blog.update(&copy);
        } else {
            db.source().queue(Change::insert(&copy));
        }
        assert_eq!(db.source().pending_changes().len(), 2, "{name}");
        // It is still the entity with which they were added.
        db.blog.detach(&copy);
        assert_eq!(db.source().pending_changes().len(), 0, "{name}");
        let added = db.blog.add(&Blog { id: added.temporary_key(), name: format!("{name} again"), ..rust.clone() });
        assert_eq!(db.save_changes().unwrap(), 2, "{name}");
        rust.name = format!("{name} again");
        assert!(added.assign_key(&mut rust));
        assert_eq!(rust.posts[0].blog_id, rust.id);
    }
}

/// The program has only the entity itself in its hand, so what was added with it goes with it.
#[test]
fn a_new_entity_is_taken_back_with_those_that_came_with_it() {
    let take_back: [fn(&Db<Blocking>, &Blog); 2] = [|db, blog| db.blog.detach(blog), |db, blog| db.blog.remove(blog)];
    for take_back in take_back {
        for fails in [false, true] {
            let db = open();
            db.blog.add(&blog("Old", vec![post("Taken"), post("Moved")]));
            db.save_changes().unwrap();
            let moved = db.post.find(32).execute().unwrap().unwrap();
            let mut whole = whole_blog();
            whole.posts.extend([moved, post(if fails { "Taken" } else { "Free" })]);
            let added = db.blog.add(&whole);
            db.blog.add(&blog("Other", vec![tagged("Third", &["rust", "go"])]));
            if fails {
                assert!(violates(db.save_changes(), "UNIQUE"));
            }
            whole.id = added.temporary_key();
            take_back(&db, &whole);
            // The tag `rust` came with the first blog, but the other one has it too.
            assert_eq!(db.save_changes().unwrap(), 8);
            assert_eq!(saved(&db), (texts(&["Old of - in -", "Other of - in -"]), texts(&["Taken in Old by -", "Moved in Old by -", "Third in Other by -"])));
            assert_eq!(query!(db.tag_name.order_by(|n| n.text).select(|n| n.text)).to_list().unwrap(), ["the go", "the rust"]);
            assert_eq!((db.author.count().execute().unwrap(), db.theme.count().execute().unwrap(), db.header.count().execute().unwrap()), (0, 0, 0));
            added.assign_key(&mut whole);
            assert_eq!((added.key(), whole.id < 0, whole.posts[0].id, whole.posts[0].tags[0].tag.as_ref().unwrap().names[0].id), (None, true, 0, 1));
        }
    }
}

/// Only an entity that waits to be added brings others with it.
#[test]
fn a_saved_entity_leaves_those_that_came_with_it() {
    let db = open();
    let mut rust = blog("Rust", vec![post("First")]);
    let added = db.blog.add(&rust);
    db.save_changes().unwrap();
    added.assign_key(&mut rust);
    rust.posts[0].title = "Changed".into();
    db.post.update(&rust.posts[0]);
    db.blog.detach(&rust);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db).1, ["Changed in Rust by -"]);
    db.blog.remove(&rust);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(saved(&db), (Vec::new(), Vec::new()));
}

#[test]
fn a_rolled_back_graph_can_be_added_again() {
    let db = open();
    let transaction = db.begin_transaction().unwrap();
    let rust = blog("Rust", vec![post("First"), post("Second")]);
    db.blog.add(&rust);
    assert_eq!(db.save_changes().unwrap(), 3);
    transaction.rollback().unwrap();
    assert_eq!(db.source().tracked_count(), 0);
    db.blog.add(&rust);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(saved(&db).1, ["First in Rust by -", "Second in Rust by -"]);
}

// The keys in the entities

/// Each entity of a list gets its own key, also when the list is another one by then.
#[test]
fn keys_find_the_entities_of_a_list() {
    let titles = |blog: &Blog| blog.posts.iter().map(|post| (post.title.clone(), post.id, post.blog_id, post.comments.iter().map(|comment| comment.id).collect::<Vec<_>>())).collect::<Vec<_>>();
    let check = |change: fn(&mut Blog), expected: &[(&str, i64, i64, &[i64])]| {
        let db = open();
        let comment = |text: &str| Comment { text: text.into(), writer: author(text), ..Comment::default() };
        let mut rust = blog("Rust", vec![Post { comments: vec![comment("a"), comment("b")], ..post("One") }, post("Two"), Post { comments: vec![comment("c")], ..post("Three") }]);
        let added = db.blog.add(&rust);
        db.save_changes().unwrap();
        change(&mut rust);
        assert!(added.assign_key(&mut rust));
        assert_eq!(titles(&rust), expected.iter().map(|(title, id, blog, comments)| (title.to_string(), *id, *blog, comments.to_vec())).collect::<Vec<_>>());
        // Another call changes nothing.
        let before = rust.clone();
        assert!(added.assign_key(&mut rust));
        assert_eq!(rust, before);
    };
    check(|_| {}, &[("One", 31, 11, &[41, 42]), ("Two", 32, 11, &[]), ("Three", 33, 11, &[43])]);
    check(|blog| blog.posts.reverse(), &[("Three", 33, 11, &[43]), ("Two", 32, 11, &[]), ("One", 31, 11, &[41, 42])]);
    check(|blog| drop(blog.posts.remove(0)), &[("Two", 32, 11, &[]), ("Three", 33, 11, &[43])]);
    check(|blog| blog.posts.push(post("Four")), &[("One", 31, 11, &[41, 42]), ("Two", 32, 11, &[]), ("Three", 33, 11, &[43]), ("Four", 0, 0, &[])]);
    // Another entity at the place of one keeps its own key, and one that was changed may be another.
    check(|blog| blog.posts[1] = post("Four"), &[("One", 31, 11, &[41, 42]), ("Four", 0, 0, &[]), ("Three", 33, 11, &[43])]);
    check(|blog| blog.posts[1] = Post { id: 7, blog_id: 3, ..post("Two") }, &[("One", 31, 11, &[41, 42]), ("Two", 7, 3, &[]), ("Three", 33, 11, &[43])]);
}

/// Entities with the same values are told apart by their places, and by what they hold.
#[test]
fn keys_find_equal_entities_of_a_list() {
    let db = open();
    db.source().lock().execute_batch("DROP INDEX \"IX_posts_title\"").unwrap();
    let same = |comments: usize| Post { comments: (0..comments).map(|n| Comment { text: format!("{n}"), writer: author("Gina"), ..Comment::default() }).collect(), ..post("Same") };
    let mut rust = blog("Rust", vec![same(0), same(2), same(1)]);
    let added = db.blog.add(&rust);
    db.save_changes().unwrap();
    assert!(added.assign_key(&mut rust));
    assert_eq!(rust.posts.iter().map(|post| post.id).collect::<Vec<_>>(), [31, 32, 33]);
    let ids: Vec<_> = rust.posts.iter().flat_map(|post| post.comments.iter().map(|comment| (comment.id, comment.post_id))).collect();
    assert_eq!(ids, [(41, 32), (42, 32), (43, 33)]);
}

// Random graphs

/// A xorshift generator.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }

    fn some<T>(&mut self, one_in: usize, make: impl FnOnce(&mut Self) -> T) -> Option<T> {
        (self.below(one_in) == 0).then(|| make(self))
    }

    fn list<T>(&mut self, most: usize, mut make: impl FnMut(&mut Self) -> T) -> Vec<T> {
        (0..self.below(most + 1)).map(|_| make(self)).collect()
    }

    /// A new author, or one that the context knows.
    fn author(&mut self, known: &[Author]) -> Author {
        match known.get(self.below(2 * known.len())) {
            Some(author) => author.clone(),
            None => author(&format!("author {}", self.below(9))),
        }
    }

    fn post(&mut self, title: &str, known: &[Author]) -> Post {
        let author = self.some(2, |random| random.author(known));
        let writer = |random: &mut Self| Comment { text: format!("comment {}", random.below(9)), writer_id: 1, writer: random.author(known), ..Comment::default() };
        let mut tags = self.list(3, |random| PostTag { rank: 1, tag: Some(tag(["a", "b", "c", "d"][random.below(4)])), ..PostTag::default() });
        tags.sort_by(|one, other| one.tag.as_ref().unwrap().name.cmp(&other.tag.as_ref().unwrap().name));
        tags.dedup_by(|one, other| one.tag == other.tag);
        // These foreign keys do not count.
        Post { blog_id: 1, author_id: author.as_ref().map(|_| 1), author, comments: self.list(3, writer), tags, ..post(title) }
    }

    fn blog(&mut self, name: &str, known: &[Author]) -> Blog {
        let mut number = 0;
        let posts = self.list(4, |random| {
            number += 1;
            random.post(&format!("{name}, post {number}"), known)
        });
        Blog {
            owner: self.some(2, |random| random.author(known)),
            theme: self.some(3, |_| Theme { name: format!("theme of {name}"), color: "red".into() }),
            header: self.some(3, |_| Header { text: name.into(), ..Header::default() }),
            visits: self.list(2, |random| Visit { page: format!("{}", random.below(3)), ..Visit::default() }),
            ..blog(name, posts)
        }
    }
}

/// The database has what the entities have in memory after `assign_key`.
#[test]
fn random_graphs_are_read_as_they_were_added() {
    for seed in 1..=120u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let db = open();
        db.author.add_range(&["Ann", "Bob", "Cyd"].map(author));
        db.save_changes().unwrap();
        let known = query!(db.author.order_by(|a| a.id)).to_list().unwrap();
        let (mut added, mut names) = (Vec::new(), 0);
        for round in 0..3 {
            let blogs = random.list(2, |random| {
                names += 1;
                random.blog(&format!("blog {names}"), &known)
            });
            let handles = db.blog.add_range(&blogs);
            added.extend(handles.into_iter().zip(blogs));
            // Two rounds may share a save.
            if round > 0 {
                db.save_changes().unwrap_or_else(|error| panic!("seed {seed}: {error}"));
            }
        }
        for (added, mut blog) in added {
            assert!(added.assign_key(&mut blog), "seed {seed}");
            let include = query!(db.blog.include(|b| b.owner).include(|b| b.theme).include(|b| b.header).include(|b| b.visits).include(|b| b.posts).then_include(|p| p.tags).then_include(|t| t.tag));
            let include = query!(include.include(|b| b.posts).then_include(|p| p.author).include(|b| b.posts).then_include(|p| p.comments));
            let mut read = query!(include.where_(|b| b.id == blog.id)).single().execute().unwrap();
            // A tag that the context knew has the names of the first copy.
            blog.posts.iter_mut().chain(&mut read.posts).for_each(|post| post.tags.iter_mut().for_each(|tag| tag.tag.as_mut().unwrap().names.clear()));
            assert_eq!(read, blog, "seed {seed}");
        }
        assert_eq!(db.tag.count().execute().unwrap(), db.tag_name.count().execute().unwrap(), "seed {seed}");
    }
}

// Sources without a tracker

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
fn a_source_of_ones_own_queues_related_entities() {
    let outbox = Outbox::default();
    let blogs: Table<Blog, Outbox> = Table::from_source(outbox.clone());
    let light = Theme { name: "light".into(), color: "white".into() };
    let mut seven = Blog { id: 7, theme: Some(light), ..blog("Seven", vec![post("First"), Post { id: 9, ..tagged("Second", &["rust"]) }]) };
    let added = blogs.add(&seven);
    assert_eq!((added.key(), added.temporary_key()), (None, 7));
    let queued = outbox.0.borrow().iter().map(|change| (change.table(), change.to_sql(&Sqlite).params)).collect::<Vec<_>>();
    let text = |text: &str| Value::Text(text.into());
    assert_eq!(queued.iter().map(|(table, _)| *table).collect::<Vec<_>>(), ["themes", "blogs", "posts", "posts", "tags", "tag_names", "post_tags"]);
    assert_eq!(queued[1].1, [Value::Int(7), text("Seven"), Value::Null, text("light")]);
    assert_eq!(queued[2].1, [Value::Int(7), Value::Null, text("First"), Value::Int(1)]);
    assert_eq!(queued[6].1, [Value::Int(9), text("rust"), Value::Int(1)]);
    // The keys that are known are written at once.
    assert!(!added.assign_key(&mut seven));
    assert_eq!((seven.theme_name.as_deref(), seven.posts[0].blog_id, seven.posts[1].tags[0].post_id), (Some("light"), 7, 9));
}

#[test]
#[should_panic(expected = "the source of the table only queues changes, so it cannot give the key of a new entity to those that refer to it")]
fn a_source_of_ones_own_has_no_key_for_related_entities() {
    let blogs: Table<Blog, Outbox> = Table::from_source(Outbox::default());
    blogs.add(&blog("Rust", vec![post("First")]));
}

// Async saves

/// The save stops at every place where it waits for the database.
#[tokio::test]
async fn a_cancelled_save_keeps_the_graph() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        let mut rust = blog("Rust", vec![tagged("First", &["rust"]), post("Second")]);
        let added = db.blog.add(&rust);
        let ended = cancel_after(polls, db.save_changes_async()).await;
        // What it adds meanwhile may refer to the graph.
        let mut third = Post { blog: Some(Box::new(Blog { id: added.temporary_key(), ..blog("Rust", Vec::new()) })), ..tagged("Third", &["rust", "go"]) };
        let added_third = db.post.add(&third);
        db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        assert!(added.assign_key(&mut rust) && added_third.assign_key(&mut third), "after {polls} polls");
        let ids = (rust.id, rust.posts[0].id, rust.posts[1].id, rust.posts[1].blog_id, third.id, third.blog_id, third.blog.as_ref().unwrap().id);
        assert_eq!(ids, (11, 31, 32, 11, 33, 11, 11), "after {polls} polls");
        let posts = query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.blog.name))).to_list_async().await.unwrap();
        assert_eq!(posts, ["First", "Second", "Third"].map(|title| (title.to_owned(), "Rust".to_owned())), "after {polls} polls");
        assert_eq!((db.tag.count_async().await.unwrap(), db.post_tag.count_async().await.unwrap()), (2, 3), "after {polls} polls");
        assert!(!db.source().has_changes(), "after {polls} polls");
        ended
    })
    .await;
}

/// While a save writes the graph, an entity of it is one that the context knows.
#[tokio::test]
async fn an_entity_that_a_save_writes_moves_to_a_new_one() {
    at_every_wait(async |polls| {
        let db = open_async().await;
        let old = db.blog.add(&blog("Old", Vec::new()));
        let mut first = Post { blog_id: old.temporary_key(), ..post("First") };
        first.id = db.post.add(&first).temporary_key();
        let mut save = std::pin::pin!(db.save_changes_async());
        let ended = cancel_after(polls, save.as_mut()).await;
        let mut new = blog("New", vec![first, post("Second")]);
        let added = db.blog.add(&new);
        if !ended {
            save.await.unwrap();
        }
        db.save_changes_async().await.unwrap_or_else(|error| panic!("after {polls} polls: {error}"));
        assert!(added.assign_key(&mut new), "after {polls} polls");
        assert_eq!(new.posts.iter().map(|post| (post.id, post.blog_id)).collect::<Vec<_>>(), [(31, 12), (32, 12)], "after {polls} polls");
        let posts = query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.blog.name))).to_list_async().await.unwrap();
        assert_eq!(posts, ["First", "Second"].map(|title| (title.to_owned(), "New".to_owned())), "after {polls} polls");
        ended
    })
    .await;
}
