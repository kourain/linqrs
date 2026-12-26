//! Navigations over a table between two entities, like `HasMany(p => p.Tags).WithMany(t => t.Posts)`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use std::collections::{BTreeMap, BTreeSet};

use linqrs::query;
use linqrs::query::{DataSource, DbContext, Entity, Migration, QueryError, SharedConnection, Sqlite, Table, TableSchema};

type Shared = SharedConnection<rusqlite::Connection>;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
struct Post {
    id: i64,
    title: String,
    #[entity(many_to_many)]
    tags: Vec<Tag>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tags")]
struct Tag {
    id: i64,
    name: String,
    #[entity(many_to_many)]
    posts: Vec<Post>,
}

/// Two navigations between one entity and itself, over a table and columns with names of their own, and one to an entity
/// whose key the program chooses and that has no navigation back.
#[derive(Entity, Debug, Clone)]
#[entity(table = "people")]
struct Person {
    id: i64,
    name: String,
    #[entity(many_to_many(table = "follows", key = "follower_id", related = "followed_id"))]
    follows: Vec<Person>,
    #[entity(many_to_many(table = "follows", key = "followed_id", related = "follower_id"))]
    followers: Vec<Person>,
    #[entity(many_to_many(table = "person_skills"))]
    skills: Vec<Skill>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "skills")]
struct Skill {
    #[entity(key)]
    name: String,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    post: Table<Post, S>,
    tag: Table<Tag, S>,
    person: Table<Person, S>,
}

fn open() -> Db<Shared> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db
}

fn tag(name: &str) -> Tag {
    Tag { id: 0, name: name.into(), posts: Vec::new() }
}

fn post(title: &str, tags: Vec<Tag>) -> Post {
    Post { id: 0, title: title.into(), tags }
}

/// The posts with the names of their tags, as the database has them.
fn stored(db: &Db<Shared>) -> Vec<String> {
    let sql = "SELECT title || ': ' || (SELECT IFNULL(group_concat(name, ' '), '') FROM (SELECT name FROM tags JOIN post_tag ON tag_id = tags.id WHERE post_id = posts.id ORDER BY name)) FROM posts ORDER BY posts.id";
    let source = db.source().lock();
    let mut statement = source.prepare(sql).unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

fn names(tags: &[Tag]) -> Vec<&str> {
    tags.iter().map(|tag| tag.name.as_str()).collect()
}

/// Two posts: `a` with `x` and `y`, `b` with `y`.
fn seeded() -> Db<Shared> {
    let db = open();
    db.source().lock().execute_batch("INSERT INTO posts VALUES (1, 'a'), (2, 'b'); INSERT INTO tags VALUES (1, 'x'), (2, 'y'), (3, 'z'); INSERT INTO post_tag VALUES (1, 1), (1, 2), (2, 2)").unwrap();
    db
}

#[test]
fn both_sides_have_one_table() {
    let tables = Db::<Shared>::tables();
    assert_eq!(tables.iter().map(TableSchema::name).collect::<BTreeSet<_>>(), BTreeSet::from(["posts", "tags", "post_tag", "people", "follows", "person_skills", "skills"]));
    let between = tables.iter().find(|table| table.name() == "post_tag").unwrap();
    assert_eq!(
        between.create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "post_tag" ("post_id" INTEGER NOT NULL, "tag_id" INTEGER NOT NULL, CONSTRAINT "PK_post_tag" PRIMARY KEY ("post_id", "tag_id"), CONSTRAINT "FK_post_tag_posts_post_id" FOREIGN KEY ("post_id") REFERENCES "posts" ("id") ON DELETE CASCADE, CONSTRAINT "FK_post_tag_tags_tag_id" FOREIGN KEY ("tag_id") REFERENCES "tags" ("id") ON DELETE CASCADE)"#
    );
    assert_eq!(between.index_sql(), [r#"CREATE INDEX "IX_post_tag_tag_id" ON "post_tag" ("tag_id")"#]);
    let skills = tables.iter().find(|table| table.name() == "person_skills").unwrap();
    assert!(skills.create_sql().contains(r#""person_id" INTEGER NOT NULL, "skill_id" TEXT NOT NULL"#), "{}", skills.create_sql());
}

#[test]
fn migrations_know_the_table_between() {
    let sql: Vec<String> = Db::<Shared>::tables().iter().flat_map(|table| [&[table.create_sql().to_owned()], table.index_sql()].concat()).collect();
    let all = [Migration::new("1", Box::leak(sql.join(";").into_boxed_str()))];
    assert!(!Db::<Shared>::has_pending_model_changes(&all).unwrap());
    let without: Vec<String> = sql.into_iter().filter(|sql| !sql.contains("post_tag")).collect();
    assert!(Db::<Shared>::has_pending_model_changes(&[Migration::new("1", Box::leak(without.join(";").into_boxed_str()))]).unwrap());
}

#[test]
fn include_reads_the_related_entities_of_each() {
    let db = seeded();
    let posts = query!(db.post.include(|p| p.tags).order_by(|p| p.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|post| names(&post.tags)).collect::<Vec<_>>(), [vec!["x", "y"], vec!["y"]]);
    let tags = query!(db.tag.include(|t| t.posts).then_include(|p| p.tags).order_by(|t| t.id)).to_list().unwrap();
    assert_eq!(tags.iter().map(|tag| tag.posts.len()).collect::<Vec<_>>(), [1, 2, 0]);
    assert_eq!(names(&tags[1].posts[0].tags), ["x", "y"]);
    // A condition, an order and a page are about the related ones of each.
    let posts = query!(db.post.include(|p| p.tags.where_(|t| t.name != "x")).order_by(|p| p.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|post| names(&post.tags)).collect::<Vec<_>>(), [["y"], ["y"]]);
    let posts = query!(db.post.include(|p| p.tags.order_by_descending(|t| t.name).take(1)).order_by(|p| p.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|post| names(&post.tags)).collect::<Vec<_>>(), [["y"], ["y"]]);
    let posts = query!(db.post.include(|p| p.tags.order_by(|t| t.name).skip(1)).order_by(|p| p.id)).to_list().unwrap();
    assert_eq!(posts.iter().map(|post| names(&post.tags)).collect::<Vec<_>>(), [vec!["y"], vec![]]);
}

#[test]
fn closures_ask_about_the_related_entities() {
    let db = seeded();
    let with_x = query!(db.post.where_(|p| p.tags.where_(|t| t.name == "x").any()).select(|p| p.title));
    assert_eq!(
        with_x.to_sql(&Sqlite).sql,
        r#"SELECT "title" FROM "posts" WHERE EXISTS (SELECT 1 FROM "tags" AS "t0" WHERE "t0"."id" IN (SELECT "t1"."tag_id" FROM "post_tag" AS "t1" WHERE "t1"."post_id" = "posts"."id") AND "t0"."name" = ?)"#
    );
    assert_eq!(with_x.to_list().unwrap(), ["a"]);
    assert_eq!(query!(db.post.order_by(|p| p.id).select(|p| (p.title, p.tags.count()))).to_list().unwrap(), [("a".into(), 2), ("b".into(), 1)]);
    assert_eq!(query!(db.tag.where_(|t| !t.posts.any()).select(|t| t.name)).to_list().unwrap(), ["z"]);
    assert_eq!(query!(db.post.where_(|p| p.tags.all(|t| t.name == "y")).select(|p| p.title)).to_list().unwrap(), ["b"]);
    assert_eq!(query!(db.tag.where_(|t| t.posts.where_(|p| p.tags.where_(|o| o.name == "x").any()).any()).order_by(|t| t.id).select(|t| t.name)).to_list().unwrap(), ["x", "y"]);
    assert_eq!(query!(db.post.where_(|p| p.tags.select(|t| t.id).contains(&1))).execute_delete().unwrap(), 1);
    assert_eq!(stored(&db), ["b: y"]);
}

#[test]
fn add_writes_the_rows_between() {
    let db = seeded();
    let known = db.tag.find(3).execute().unwrap().unwrap();
    let mut new = post("c", vec![known, tag("new")]);
    let added = db.post.add(&new);
    assert_eq!(db.save_changes().unwrap(), 4, "a post, a tag and two rows between");
    assert_eq!(stored(&db)[2], "c: new z");
    added.assign_key(&mut new);
    assert_eq!((new.id, new.tags[0].id, new.tags[1].id), (3, 3, 4));
    db.post.update(&new);
    assert_eq!(db.save_changes().unwrap(), 0);

    // From the other side.
    let mut wide = Tag { posts: vec![post("d", vec![tag("deep")]), new.clone()], ..tag("wide") };
    let added = db.tag.add(&wide);
    db.save_changes().unwrap();
    assert_eq!(stored(&db)[2..], ["c: new wide z", "d: deep wide"]);
    added.assign_key(&mut wide);
    assert_eq!((wide.id, wide.posts[0].id, wide.posts[0].tags[0].id, wide.posts[1].id), (5, 4, 6, 3));
}

#[test]
fn a_tag_twice_is_one_and_a_deleted_one_is_gone() {
    let db = seeded();
    let mut b = query!(db.post.include(|p| p.tags).where_(|p| p.id == 2)).first().execute().unwrap();
    let x = db.tag.find(1).execute().unwrap().unwrap();
    b.tags.extend([x.clone(), x.clone()]);
    db.post.update(&b);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db), ["a: x y", "b: x y"]);
    // The database deletes the rows between with the tag, which the lists of the program still have.
    db.tag.remove(&x);
    assert_eq!(db.save_changes().unwrap(), 1);
    db.post.update(&b);
    assert_eq!(db.save_changes().unwrap(), 0);
    b.tags.retain(|tag| tag.name != "x");
    db.post.update(&b);
    assert_eq!(db.save_changes().unwrap(), 0);
    assert_eq!(stored(&db), ["a: y", "b: y"]);
    // In one save, in either order.
    let y = b.tags.pop().unwrap();
    db.tag.remove(&y);
    db.post.update(&b);
    db.save_changes().unwrap();
    assert_eq!(stored(&db), ["a: ", "b: "]);
}

#[test]
fn update_finds_out_what_came_and_went() {
    let db = seeded();
    let mut a = query!(db.post.include(|p| p.tags).where_(|p| p.id == 1)).first().execute().unwrap();
    let z = db.tag.find(3).execute().unwrap().unwrap();
    a.tags.remove(0);
    a.tags[0].name = "Y".into();
    a.tags.push(z);
    a.tags.push(tag("n"));
    let updated = db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 5, "one row between less, a new name, a new tag and two more rows");
    assert_eq!(stored(&db), ["a: Y n z", "b: Y"]);
    assert_eq!(db.tag.count().execute().unwrap(), 4, "a tag that is taken out stays");
    updated.assign_key(&mut a);
    assert_eq!(a.tags[2].id, 4);
    // It comes back.
    a.tags.insert(0, db.tag.find(1).execute().unwrap().unwrap());
    db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db)[0], "a: Y n x z");
    a.tags.clear();
    db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 4);
    // One that was never loaded takes nothing out.
    let b = db.post.find(2).execute().unwrap().unwrap();
    db.post.update(&b);
    assert_eq!(db.save_changes().unwrap(), 0);
    assert_eq!(stored(&db), ["a: ", "b: Y"]);
    // A post goes with its rows between.
    db.post.remove(&b);
    db.save_changes().unwrap();
    let left: i64 = db.source().lock().query_row("SELECT COUNT(*) FROM post_tag", [], |row| row.get(0)).unwrap();
    assert_eq!((left, db.tag.count().execute().unwrap()), (0, 4));
}

#[test]
fn a_change_from_the_other_side_counts() {
    let db = seeded();
    let mut y = query!(db.tag.include(|t| t.posts).where_(|t| t.name == "y")).first().execute().unwrap();
    y.posts.remove(0);
    db.tag.update(&y);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db), ["a: x", "b: y"]);
    // Both sides of one row, in one save.
    let mut a = query!(db.post.include(|p| p.tags).where_(|p| p.id == 1)).first().execute().unwrap();
    a.tags.push(Tag { posts: Vec::new(), ..y.clone() });
    y.posts.push(Post { tags: Vec::new(), ..a.clone() });
    db.post.update(&a);
    db.tag.update(&y);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db), ["a: x y", "b: y"]);
}

#[test]
fn load_fills_the_list_later() {
    let db = seeded();
    let mut a = db.post.find(1).execute().unwrap().unwrap();
    assert!(!query!(db.post.entry(&mut a).collection(|p| p.tags)).is_loaded());
    assert_eq!(query!(db.post.entry(&mut a).collection(|p| p.tags)).query().count().execute().unwrap(), 2);
    query!(db.post.entry(&mut a).collection(|p| p.tags)).load().unwrap();
    assert_eq!(names(&a.tags), ["x", "y"]);
    a.tags.remove(0);
    db.post.update(&a);
    // What waits to go does not come back.
    let mut again = db.post.find(1).execute().unwrap().unwrap();
    query!(db.post.entry(&mut again).collection(|p| p.tags)).load().unwrap();
    assert_eq!(names(&again.tags), ["y"]);
    db.save_changes().unwrap();
    assert_eq!(stored(&db)[0], "a: y");
    // One that is there already stays, and the others come after it.
    let mut b = db.post.find(2).execute().unwrap().unwrap();
    b.tags.push(db.tag.find(1).execute().unwrap().unwrap());
    query!(db.post.entry(&mut b).collection(|p| p.tags)).load().unwrap();
    assert_eq!(names(&b.tags), ["x", "y"]);
    db.post.update(&b);
    db.save_changes().unwrap();
    assert_eq!(stored(&db)[1], "b: x y");
    let mut posts = db.post.as_no_tracking().to_list().unwrap();
    query!(db.post.as_no_tracking().entries(&mut posts).collection(|p| p.tags.where_(|t| t.name == "y"))).load().unwrap();
    assert!(posts.iter().all(|post| names(&post.tags) == ["y"]));
}

/// The columns of the row between have one order, from whichever side it is seen.
#[test]
fn load_fills_the_list_of_the_other_side() {
    let db = seeded();
    let mut y = db.tag.find(2).execute().unwrap().unwrap();
    y.posts.push(db.post.find(1).execute().unwrap().unwrap());
    query!(db.tag.entry(&mut y).collection(|t| t.posts)).load().unwrap();
    assert_eq!(y.posts.iter().map(|post| post.title.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    y.posts.remove(0);
    db.tag.update(&y);
    let mut again = db.tag.find(2).execute().unwrap().unwrap();
    query!(db.tag.entry(&mut again).collection(|t| t.posts)).load().unwrap();
    assert_eq!(again.posts.iter().map(|post| post.title.as_str()).collect::<Vec<_>>(), ["b"], "the other one waits to go");
    db.save_changes().unwrap();
    assert_eq!(stored(&db), ["a: x", "b: y"]);

    // The same from the side of the posts: the row between was there before the program knew it.
    let db = seeded();
    let mut a = db.post.find(1).execute().unwrap().unwrap();
    a.tags.push(db.tag.find(1).execute().unwrap().unwrap());
    query!(db.post.entry(&mut a).collection(|p| p.tags)).load().unwrap();
    db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 0);
    a.tags[0].name = "own".into();
    a.tags.push(tag("new"));
    let updated = db.post.update(&a);
    db.save_changes().unwrap();
    updated.assign_key(&mut a);
    a.tags.remove(0);
    db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(stored(&db)[0], "a: new y");
}

/// Followers and those who are followed are one table from its two ends.
#[test]
fn an_entity_relates_to_itself() {
    let db = open();
    let person = |name: &str| Person { id: 0, name: name.into(), follows: Vec::new(), followers: Vec::new(), skills: Vec::new() };
    let skill = |name: &str| Skill { name: name.into() };
    let ann = Person { follows: vec![person("Bob"), Person { skills: vec![skill("sql")], ..person("Cid") }], skills: vec![skill("rust")], ..person("Ann") };
    db.person.add(&ann);
    db.save_changes().unwrap();
    let follow = |name: &str| {
        let found = query!(db.person.include(|p| p.follows).include(|p| p.followers).include(|p| p.skills).where_(|p| p.name == name)).as_no_tracking().first().execute().unwrap();
        let names = |people: &[Person]| people.iter().map(|person| person.name.clone()).collect::<Vec<_>>().join(" ");
        format!("{} | {} | {}", names(&found.follows), names(&found.followers), found.skills.iter().map(|skill| skill.name.as_str()).collect::<Vec<_>>().join(" "))
    };
    assert_eq!((follow("Ann"), follow("Bob"), follow("Cid")), ("Bob Cid |  | rust".into(), " | Ann | ".into(), " | Ann | sql".into()));
    let mut cid = query!(db.person.include(|p| p.followers).include(|p| p.follows).where_(|p| p.name == "Cid")).first().execute().unwrap();
    cid.follows.push(cid.followers.remove(0));
    db.person.update(&cid);
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!((follow("Ann"), follow("Cid")), ("Bob | Cid | rust".into(), "Ann |  | sql".into()));
    assert_eq!(query!(db.person.where_(|p| p.followers.where_(|f| f.name == "Ann").any()).select(|p| p.name)).to_list().unwrap(), ["Bob"]);
}

#[test]
fn a_new_entity_without_its_key_is_noticed() {
    let db = open();
    let mut a = post("a", vec![tag("x")]);
    a.id = {
        let added = db.post.add(&a);
        db.save_changes().unwrap();
        added.key().unwrap()
    };
    // The tag has not got its key, so it would be added once more.
    db.post.update(&a);
    assert!(matches!(db.save_changes(), Err(QueryError::KeyNotAssigned { table: "tags" })));
}

#[test]
fn a_change_is_replaced_before_the_save() {
    let db = seeded();
    let mut c = post("c", vec![tag("p"), tag("q")]);
    c.id = db.post.add(&c).temporary_key();
    c.tags.remove(0);
    c.tags[0].name = "r".into();
    c.tags.push(db.tag.find(1).execute().unwrap().unwrap());
    db.post.add(&c);
    db.save_changes().unwrap();
    assert_eq!(stored(&db)[2], "c: r x");
    assert_eq!(db.tag.count().execute().unwrap(), 4, "p and q were never written");
    // Out and in again.
    let mut a = query!(db.post.include(|p| p.tags).where_(|p| p.id == 1)).first().execute().unwrap();
    let x = a.tags.remove(0);
    db.post.update(&a);
    a.tags.push(x);
    db.post.update(&a);
    assert_eq!(db.save_changes().unwrap(), 0);
    let transaction = db.begin_transaction().unwrap();
    a.tags.clear();
    db.post.update(&a);
    db.save_changes().unwrap();
    transaction.rollback().unwrap();
    assert_eq!(stored(&db)[0], "a: x y");
    db.post.update(&a);
    db.save_changes().unwrap();
    assert_eq!(stored(&db)[0], "a: ");
}

/// Random programs with one copy of each post: after each save, the database has what the program has.
#[test]
fn the_rows_between_are_those_of_the_lists() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % end as u64) as usize
    };
    for round in 0..400 {
        let db = seeded();
        let mut posts = query!(db.post.include(|p| p.tags).order_by(|p| p.id)).to_list().unwrap();
        // The names of the tags that the database has or gets, by key, as the last change made them.
        let mut tags: BTreeMap<i64, String> = (1..).zip(["x", "y", "z"].map(String::from)).collect();
        let mut log = String::new();
        for step in 0..12 {
            let place = below(posts.len());
            match below(7) {
                0 | 1 => {
                    let there: Vec<i64> = posts[place].tags.iter().map(|tag| tag.id).collect();
                    let free: Vec<i64> = tags.keys().copied().filter(|id| !there.contains(id)).collect();
                    if let Some(&id) = free.get(below(free.len().max(1))) {
                        log += &format!("{place} gets {id}, ");
                        // A tag from elsewhere gives only its key.
                        let at = below(there.len() + 1);
                        posts[place].tags.insert(at, Tag { id, ..tag("other") });
                    }
                }
                2 | 3 if !posts[place].tags.is_empty() => {
                    let at = below(posts[place].tags.len());
                    log += &format!("{place} loses {}, ", posts[place].tags[at].id);
                    posts[place].tags.remove(at);
                }
                4 => {
                    log += &format!("{place} gets a new one, ");
                    posts[place].tags.push(tag(&format!("n{round}-{step}")));
                }
                5 => {
                    log += "a new post, ";
                    let count = below(3);
                    posts.push(post(&format!("p{step}"), (0..count).map(|at| tag(&format!("m{step}-{at}"))).collect()));
                }
                _ => {
                    log += &format!("{place} is read again, ");
                    if posts[place].id != 0 {
                        let id = posts[place].id;
                        db.post.detach(&posts[place]);
                        posts[place] = query!(db.post.include(|p| p.tags).where_(|p| p.id == id)).first().execute().unwrap();
                    }
                }
            }
            if posts[place].id != 0 {
                let updated = db.post.update(&posts[place]);
                db.save_changes().unwrap_or_else(|error| panic!("{round}: {log}{error}"));
                updated.assign_key(&mut posts[place]);
            }
            if let Some(new) = posts.last_mut().filter(|post| post.id == 0) {
                let added = db.post.add(new);
                db.save_changes().unwrap_or_else(|error| panic!("{round}: {log}{error}"));
                added.assign_key(new);
            }
            for tag in posts.iter().flat_map(|post| &post.tags) {
                assert_ne!(tag.id, 0, "{round}: {log}");
                tags.entry(tag.id).or_insert_with(|| tag.name.clone());
            }
            let expected: Vec<String> = posts.iter().map(|post| {
                let mut names: Vec<&str> = post.tags.iter().map(|tag| tags[&tag.id].as_str()).collect();
                names.sort_unstable();
                format!("{}: {}", post.title, names.join(" "))
            }).collect();
            assert_eq!(stored(&db), expected, "{round}, {step}: {log}");
        }
    }
}

#[cfg(feature = "db-sqlite-async")]
#[tokio::test]
async fn many_to_many_async() {
    use linqrs::query::sqlx::SqliteConnection;

    let db: Db<SharedConnection<SqliteConnection>> = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    let mut a = post("a", vec![tag("x"), tag("y")]);
    let added = db.post.add(&a);
    db.save_changes_async().await.unwrap();
    added.assign_key(&mut a);
    a.tags.remove(0);
    db.post.update(&a);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    let found = query!(db.tag.include(|t| t.posts).order_by(|t| t.id)).to_list_async().await.unwrap();
    assert_eq!(found.iter().map(|tag| tag.posts.len()).collect::<Vec<_>>(), [0, 1]);
}
