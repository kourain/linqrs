//! Indexes and foreign keys that entities declare, like `HasIndex` and `HasForeignKey`: how
//! `ensure_created` creates them, and what the database enforces.

mod db_common;

use std::rc::Rc;

use db_common::{TempFile, at_every_wait, cancel_after};
use linqrs::query;
use linqrs::query::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{Change, DbContext, DeleteBehavior, Entity, EntityValues, ForeignKey, Index, QueryError, SharedConnection, Table, TableSchema, Value};

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs")]
struct Blog {
    id: i64,
    #[entity(unique)]
    url: String,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "authors")]
struct Author {
    id: i64,
    #[entity(index)]
    name: String,
    #[entity(foreign_key = Author)]
    editor_id: Option<i64>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "posts")]
#[entity(index(blog_id, descending(year)))]
#[entity(unique(slug, filter = "archived = 0", name = "posts_by_slug"))]
struct Post {
    id: i64,
    #[entity(foreign_key = Blog)]
    blog_id: i64,
    #[entity(foreign_key = Author, on_delete = SetNull)]
    author_id: Option<i64>,
    slug: String,
    year: i32,
    archived: bool,
}

/// A join table: its key is made of foreign keys.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "likes")]
struct Like {
    #[entity(key, foreign_key = Post)]
    post_id: i64,
    #[entity(key, foreign_key = Author, on_delete = Restrict)]
    author_id: i64,
}

/// One row at most for each author: the key is the foreign key.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "profiles")]
struct Profile {
    #[entity(key, foreign_key = Author)]
    author_id: i64,
    bio: String,
}

/// A foreign key of two fields, with a name of its own.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "reports")]
#[entity(foreign_key(post, reader, references = Like, on_delete = NoAction, name = "reported_like"))]
struct Report {
    id: i64,
    #[entity(column = "post_id")]
    post: Option<i64>,
    #[entity(column = "author_id")]
    reader: Option<i64>,
}

fn create<E: EntityValues>() -> String {
    TableSchema::of::<E>().create_sql().to_owned()
}

fn indexes<E: EntityValues>() -> Vec<String> {
    TableSchema::of::<E>().index_sql().to_vec()
}

// The SQL of the indexes and foreign keys

#[test]
fn indexes_are_created_as_entity_framework_creates_them() {
    assert_eq!(indexes::<Blog>(), [r#"CREATE UNIQUE INDEX "IX_blogs_url" ON "blogs" ("url")"#]);
    assert_eq!(
        indexes::<Post>(),
        [
            r#"CREATE INDEX "IX_posts_blog_id_year" ON "posts" ("blog_id", "year" DESC)"#,
            r#"CREATE UNIQUE INDEX "posts_by_slug" ON "posts" ("slug") WHERE archived = 0"#,
            // The foreign key to the blog has the index above, and the other one its own.
            r#"CREATE INDEX "IX_posts_author_id" ON "posts" ("author_id")"#,
        ]
    );
}

#[test]
fn foreign_keys_are_created_as_entity_framework_creates_them() {
    assert_eq!(
        create::<Post>(),
        r#"CREATE TABLE IF NOT EXISTS "posts" ("id" INTEGER NOT NULL CONSTRAINT "PK_posts" PRIMARY KEY AUTOINCREMENT, "blog_id" INTEGER NOT NULL, "author_id" INTEGER, "slug" TEXT NOT NULL, "year" INTEGER NOT NULL, "archived" INTEGER NOT NULL, CONSTRAINT "FK_posts_blogs_blog_id" FOREIGN KEY ("blog_id") REFERENCES "blogs" ("id") ON DELETE CASCADE, CONSTRAINT "FK_posts_authors_author_id" FOREIGN KEY ("author_id") REFERENCES "authors" ("id") ON DELETE SET NULL)"#
    );
    // A foreign key that can be `NULL` does not delete, and a table can refer to itself.
    assert_eq!(
        create::<Author>(),
        r#"CREATE TABLE IF NOT EXISTS "authors" ("id" INTEGER NOT NULL CONSTRAINT "PK_authors" PRIMARY KEY AUTOINCREMENT, "name" TEXT NOT NULL, "editor_id" INTEGER, CONSTRAINT "FK_authors_authors_editor_id" FOREIGN KEY ("editor_id") REFERENCES "authors" ("id"))"#
    );
    assert_eq!(indexes::<Author>(), [r#"CREATE INDEX "IX_authors_name" ON "authors" ("name")"#, r#"CREATE INDEX "IX_authors_editor_id" ON "authors" ("editor_id")"#]);
    assert_eq!(
        create::<Report>(),
        r#"CREATE TABLE IF NOT EXISTS "reports" ("id" INTEGER NOT NULL CONSTRAINT "PK_reports" PRIMARY KEY AUTOINCREMENT, "post_id" INTEGER, "author_id" INTEGER, CONSTRAINT "reported_like" FOREIGN KEY ("post_id", "author_id") REFERENCES "likes" ("post_id", "author_id"))"#
    );
    assert_eq!(indexes::<Report>(), [r#"CREATE INDEX "IX_reports_post_id_author_id" ON "reports" ("post_id", "author_id")"#]);

    // One `Option` is enough for a row that refers to no other one.
    #[derive(Entity)]
    #[entity(table = "notes")]
    #[entity(foreign_key(post, reader, references = Like))]
    struct Note {
        id: i64,
        post: i64,
        reader: Option<i64>,
    }
    assert!(create::<Note>().ends_with(r#"FOREIGN KEY ("post", "reader") REFERENCES "likes" ("post_id", "author_id"))"#), "{}", create::<Note>());
}

#[test]
fn a_key_that_is_a_foreign_key_is_not_generated() {
    assert_eq!((Like::KEY, Like::GENERATED), (&[0, 1][..], &[][..]));
    assert_eq!(
        create::<Like>(),
        r#"CREATE TABLE IF NOT EXISTS "likes" ("post_id" INTEGER NOT NULL, "author_id" INTEGER NOT NULL, CONSTRAINT "PK_likes" PRIMARY KEY ("post_id", "author_id"), CONSTRAINT "FK_likes_posts_post_id" FOREIGN KEY ("post_id") REFERENCES "posts" ("id") ON DELETE CASCADE, CONSTRAINT "FK_likes_authors_author_id" FOREIGN KEY ("author_id") REFERENCES "authors" ("id") ON DELETE RESTRICT)"#
    );
    // The key finds the likes of a post already.
    assert_eq!(indexes::<Like>(), [r#"CREATE INDEX "IX_likes_author_id" ON "likes" ("author_id")"#]);

    assert_eq!((Profile::KEY, Profile::GENERATED), (&[0][..], &[][..]));
    assert_eq!(
        create::<Profile>(),
        r#"CREATE TABLE IF NOT EXISTS "profiles" ("author_id" INTEGER NOT NULL CONSTRAINT "PK_profiles" PRIMARY KEY, "bio" TEXT NOT NULL, CONSTRAINT "FK_profiles_authors_author_id" FOREIGN KEY ("author_id") REFERENCES "authors" ("id") ON DELETE CASCADE)"#
    );
    assert!(indexes::<Profile>().is_empty());
    let profile = Profile { author_id: 0, bio: "new".into() };
    assert_eq!(Change::insert(&profile).to_sql(&linqrs::query::Sqlite).sql, r#"INSERT INTO "profiles" ("author_id", "bio") VALUES (?, ?)"#);
}

/// Every foreign key has an index, but not one that another index makes needless.
#[test]
fn a_foreign_key_has_an_index_unless_another_one_begins_with_it() {
    #[derive(Entity)]
    #[entity(table = "seats")]
    #[entity(unique(author, post))]
    #[entity(foreign_key(post, reader, references = Like))]
    #[entity(foreign_key(editor, references = Blog))]
    struct Seat {
        id: i64,
        // The unique index begins with it.
        #[entity(foreign_key = Author)]
        author: i64,
        // The foreign key of two fields begins with it.
        #[entity(foreign_key = Post)]
        post: i64,
        // Nothing begins with it.
        #[entity(foreign_key = Author)]
        reader: i64,
        // Two foreign keys of the same field share an index.
        #[entity(foreign_key = Author)]
        editor: i64,
    }

    assert_eq!(
        indexes::<Seat>(),
        [
            r#"CREATE UNIQUE INDEX "IX_seats_author_post" ON "seats" ("author", "post")"#,
            r#"CREATE INDEX "IX_seats_reader" ON "seats" ("reader")"#,
            r#"CREATE INDEX "IX_seats_editor" ON "seats" ("editor")"#,
            r#"CREATE INDEX "IX_seats_post_reader" ON "seats" ("post", "reader")"#,
        ]
    );
    assert_eq!(create::<Seat>().matches("FOREIGN KEY").count(), 6);
}

/// An entity written by hand declares them with the constants that the derive writes.
#[test]
fn an_entity_written_by_hand_has_indexes_and_foreign_keys() {
    #[derive(Entity)]
    struct Columns {
        id: i64,
        url: String,
        author: Option<i64>,
    }
    struct Link(Columns);

    impl Entity for Link {
        type Columns = ColumnsColumns;
        const TABLE: &'static str = "links";
        const COLUMNS: &'static [&'static str] = Columns::COLUMNS;

        fn columns_in(table: Option<u8>) -> ColumnsColumns {
            Columns::columns_in(table)
        }
    }

    impl EntityValues for Link {
        type Key = i64;
        const KEY: &'static [usize] = &[0];
        const GENERATED: &'static [usize] = &[0];
        const COLUMN_TYPES: &'static [(&'static str, bool)] = Columns::COLUMN_TYPES;
        const INDEXES: &'static [Index] = &[Index::on(&[1, 0]).unique().descending(&[1]).name("links by \"url\"").filter("url <> ''")];
        const FOREIGN_KEYS: &'static [ForeignKey] = &[ForeignKey::to::<Author>(&[2]).on_delete(DeleteBehavior::Cascade).name("author")];

        fn values(&self) -> Vec<Value> {
            self.0.values()
        }
    }

    assert_eq!(
        indexes::<Link>(),
        [r#"CREATE UNIQUE INDEX "links by ""url""" ON "links" ("url" DESC, "id") WHERE url <> ''"#, r#"CREATE INDEX "IX_links_author" ON "links" ("author")"#]
    );
    assert!(create::<Link>().ends_with(r#", CONSTRAINT "author" FOREIGN KEY ("author") REFERENCES "authors" ("id") ON DELETE CASCADE)"#), "{}", create::<Link>());
    assert_eq!(Link(Columns { id: 1, url: "a".into(), author: None }).values().len(), 3);
}

// The tables of a context

type Connection = SharedConnection<rusqlite::Connection>;

/// A context whose tables are not in the order of their foreign keys.
#[derive(DbContext)]
struct Db {
    report: Table<Report, Connection>,
    like: Table<Like, Connection>,
    post: Table<Post, Connection>,
    blog: Table<Blog, Connection>,
    author: Table<Author, Connection>,
    profile: Table<Profile, Connection>,
}

/// Its foreign keys reach four tables that it has no field for.
#[derive(DbContext)]
struct ReportDb<S: linqrs::query::DataSource + Clone> {
    report: Table<Report, S>,
}

fn names(tables: &[TableSchema]) -> Vec<&'static str> {
    tables.iter().map(TableSchema::name).collect()
}

#[test]
fn a_context_has_each_table_after_those_it_refers_to() {
    assert_eq!(names(&Db::tables()), ["blogs", "authors", "posts", "likes", "reports", "profiles"]);
    // An entity that a foreign key reaches belongs to the context, as to the model of Entity Framework.
    assert_eq!(names(&ReportDb::<Connection>::tables()), ["blogs", "authors", "posts", "likes", "reports"]);
    assert_eq!(Db::tables()[..5], ReportDb::<SqlitePool>::tables());
}

#[test]
fn tables_that_refer_to_each_other_are_created() {
    #[derive(Entity, Debug)]
    #[entity(table = "teams")]
    struct Team {
        id: i64,
        #[entity(foreign_key = Player)]
        captain_id: Option<i64>,
    }

    #[derive(Entity, Debug)]
    #[entity(table = "players")]
    struct Player {
        id: i64,
        #[entity(foreign_key = Team)]
        team_id: i64,
    }

    /// A table that two entity types share: the first field creates it.
    #[derive(Entity, Debug)]
    #[entity(table = "TEAMS")]
    struct TeamId {
        id: i64,
    }

    #[derive(DbContext)]
    struct Sports {
        team: Table<Team, Connection>,
        team_id: Table<TeamId, Connection>,
        player: Table<Player, Connection>,
    }

    let db = Sports::new(open());
    assert_eq!(names(&Sports::tables()), ["players", "teams"]);
    assert!(db.ensure_created().unwrap());
    // The two rows refer to each other, so one of them is written twice.
    db.team.add(&Team { id: 1, captain_id: None });
    db.player.add(&Player { id: 7, team_id: 1 });
    db.team.update(&Team { id: 1, captain_id: Some(7) });
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(db.team_id.count().execute().unwrap(), 1);
    assert_eq!(db.team.find(1).execute().unwrap().unwrap().captain_id, Some(7));
    // The captain cannot go while the team refers to them, but both go together.
    db.player.remove(&Player { id: 7, team_id: 1 });
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.source().discard_changes();
    db.team.remove(&Team { id: 1, captain_id: Some(7) });
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!((db.team.count().execute().unwrap(), db.player.count().execute().unwrap()), (0, 0));
}

// Creating them

fn open() -> Connection {
    SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap())
}

/// The names of the tables and indexes of a database, but those of SQLite.
fn objects(connection: &rusqlite::Connection) -> Vec<String> {
    let mut statement = connection.prepare("SELECT type || ' ' || name FROM sqlite_master WHERE name NOT GLOB 'sqlite_*' ORDER BY type DESC, name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// What `ReportDb` creates.
const REPORT_DB: [&str; 13] = [
    "table authors",
    "table blogs",
    "table likes",
    "table posts",
    "table reports",
    "index IX_authors_editor_id",
    "index IX_authors_name",
    "index IX_blogs_url",
    "index IX_likes_author_id",
    "index IX_posts_author_id",
    "index IX_posts_blog_id_year",
    "index IX_reports_post_id_author_id",
    "index posts_by_slug",
];

async fn pool(file: &TempFile) -> SqlitePool {
    let options = SqliteConnectOptions::new().filename(&file.0).create_if_missing(true);
    SqlitePoolOptions::new().max_connections(1).connect_with(options).await.unwrap()
}

fn violates<T: std::fmt::Debug>(result: Result<T, QueryError>, constraint: &str) -> bool {
    let error = result.unwrap_err();
    error.to_string().contains(&format!("{constraint} constraint failed")) || panic!("{error}")
}

#[tokio::test]
async fn every_source_creates_the_tables_with_their_indexes() {
    let files: [TempFile; 4] = std::array::from_fn(|_| TempFile::new("constraints"));

    let db = ReportDb::new(SharedConnection::new(files[0].open()));
    assert!(db.ensure_created().unwrap());
    assert!(!db.ensure_created().unwrap());

    let db = ReportDb::new(Rc::new(files[1].open()));
    assert!(db.ensure_created().unwrap());
    assert!(!db.ensure_created().unwrap());

    let db = ReportDb::new(SharedConnection::connect(&files[2].url()).await.unwrap());
    assert!(db.ensure_created_async().await.unwrap());
    assert!(!db.ensure_created_async().await.unwrap());

    let pool = pool(&files[3]).await;
    let db = ReportDb::new(pool.clone());
    assert!(db.ensure_created_async().await.unwrap());
    assert!(!db.ensure_created_async().await.unwrap());

    for file in &files {
        assert_eq!(objects(&file.open()), REPORT_DB);
        let journal: String = file.open().query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
        assert_eq!(journal, "wal");
    }
    pool.close().await;
}

/// A table that exists stays as it is: nothing changes its columns, so nothing adds its indexes.
#[tokio::test]
async fn a_table_that_exists_gets_no_indexes() {
    const EXISTING: &str = "CREATE TABLE posts (id INTEGER PRIMARY KEY, slug TEXT); INSERT INTO posts VALUES (1, 'a'), (2, 'a');";
    let check = |created: Vec<String>| {
        assert_eq!(created.len(), REPORT_DB.len() - 3);
        assert!(!created.iter().any(|name| name.contains("posts_")), "{created:?}");
    };
    let db = ReportDb::new(open());
    db.source().lock().execute_batch(EXISTING).unwrap();
    assert!(db.ensure_created().unwrap());
    check(objects(&db.source().lock()));

    let file = TempFile::new("has_posts");
    file.open().execute_batch(EXISTING).unwrap();
    assert!(ReportDb::new(SharedConnection::connect(&file.url()).await.unwrap()).ensure_created_async().await.unwrap());
    check(objects(&file.open()));
}

#[test]
fn a_transaction_takes_back_what_ensure_created_creates_in_it() {
    let db = ReportDb::new(open());
    let transaction = db.begin_transaction().unwrap();
    assert!(db.ensure_created().unwrap());
    transaction.rollback().unwrap();
    assert!(objects(&db.source().lock()).is_empty());

    let mut connection = rusqlite::Connection::open_in_memory().unwrap();
    let transaction = connection.transaction().unwrap();
    let tables = ReportDb::<Connection>::tables();
    assert!(linqrs::query::Executor::create_tables(&transaction, &tables).unwrap());
    assert!(!linqrs::query::Executor::create_tables(&transaction, &tables).unwrap());
    transaction.commit().unwrap();
    assert_eq!(objects(&connection), REPORT_DB);
}

/// Two indexes of one name, which SQLite does not allow in a database.
#[derive(Entity, Debug)]
#[entity(table = "drafts", index(slug, name = "posts_by_slug"))]
struct Draft {
    id: i64,
    slug: String,
}

#[derive(DbContext)]
#[allow(dead_code)]
struct DraftDb<S: linqrs::query::DataSource + Clone> {
    post: Table<Post, S>,
    draft: Table<Draft, S>,
}

#[tokio::test]
async fn a_failed_creation_leaves_nothing() {
    let error = "index posts_by_slug already exists";
    let db = DraftDb::new(open());
    assert!(db.ensure_created().unwrap_err().to_string().contains(error));
    assert!(objects(&db.source().lock()).is_empty());
    assert!(db.source().lock().is_autocommit());

    let file = TempFile::new("failed_create");
    let db = DraftDb::new(SharedConnection::connect(&file.url()).await.unwrap());
    assert!(db.ensure_created_async().await.unwrap_err().to_string().contains(error));
    assert!(objects(&file.open()).is_empty());
    let pool = pool(&file).await;
    assert!(DraftDb::new(pool.clone()).ensure_created_async().await.unwrap_err().to_string().contains(error));
    assert!(objects(&file.open()).is_empty());
    // The connection of the pool is not left in a transaction.
    assert!(ReportDb::new(pool.clone()).ensure_created_async().await.unwrap());
    assert_eq!(objects(&file.open()), REPORT_DB);
    pool.close().await;
}

#[tokio::test]
async fn a_cancelled_creation_leaves_everything_or_nothing() {
    at_every_wait(async |polls| {
        let file = TempFile::new("cancelled_create");
        let db = ReportDb::new(SharedConnection::connect(&file.url()).await.unwrap());
        let ended = cancel_after(polls, db.ensure_created_async()).await;
        // The next use of the connection ends what was cancelled.
        let created = db.ensure_created_async().await.unwrap();
        assert!(!(ended && created), "after {polls} polls");
        assert_eq!(objects(&file.open()), REPORT_DB, "after {polls} polls");
        ended
    })
    .await;
    at_every_wait(async |polls| {
        let file = TempFile::new("cancelled_create_pool");
        let pool = pool(&file).await;
        let ended = cancel_after(polls, ReportDb::new(pool.clone()).ensure_created_async()).await;
        pool.execute("CREATE TABLE next (id INTEGER)").await.unwrap();
        let left = objects(&file.open());
        assert!(left.len() == REPORT_DB.len() + 1 || (left == ["table next"] && !ended), "after {polls} polls: {left:?}");
        pool.close().await;
        ended
    })
    .await;
}

#[test]
fn one_of_several_processes_creates_the_tables() {
    for round in 0..5 {
        let file = TempFile::new("create_at_once");
        let start = std::sync::Barrier::new(3);
        let created = std::thread::scope(|scope| {
            let processes: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        let db = ReportDb::new(SharedConnection::new(file.open()));
                        start.wait();
                        db.ensure_created().unwrap()
                    })
                })
                .collect();
            processes.into_iter().map(|process| process.join().unwrap()).filter(|created| *created).count()
        });
        assert_eq!((created, objects(&file.open())), (1, REPORT_DB.map(str::to_owned).to_vec()), "round {round}");
    }
}

/// An application that starts while another one writes does not wait when nothing is missing.
#[tokio::test]
async fn nothing_is_locked_when_every_table_exists() {
    let file = TempFile::new("exists");
    assert!(ReportDb::new(SharedConnection::new(file.open())).ensure_created().unwrap());
    let writer = file.open();
    writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO blogs (url) VALUES ('a')").unwrap();

    let connection = file.open();
    connection.busy_timeout(std::time::Duration::ZERO).unwrap();
    assert!(!ReportDb::new(SharedConnection::new(connection)).ensure_created().unwrap());
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    conn.lock().await.unwrap().execute("PRAGMA busy_timeout = 0").await.unwrap();
    assert!(!ReportDb::new(conn).ensure_created_async().await.unwrap());
}

/// A task can run them on another thread.
#[tokio::test]
async fn the_async_operations_can_be_spawned() {
    let task = tokio::spawn(async {
        let db = ReportDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
        let created = db.ensure_created_async().await.unwrap();
        (created, db.ensure_deleted_async().await.unwrap())
    });
    assert_eq!(task.await.unwrap(), (true, true));

    let file = TempFile::new("spawned");
    let pool = pool(&file).await;
    let db = ReportDb::new(pool.clone());
    assert!(tokio::spawn(async move { db.ensure_created_async().await.unwrap() }).await.unwrap());
    pool.close().await;
}

/// An executor of one's own runs the statements one by one, or passes them on.
#[tokio::test]
async fn an_executor_of_ones_own_creates_the_tables() {
    use linqrs::query::{AsyncExecutor, Executor, SqlQuery, Sqlite};

    struct Counted(rusqlite::Connection, std::cell::Cell<usize>);

    impl Executor for Counted {
        type Dialect = Sqlite;

        fn dialect(&self) -> &Sqlite {
            &Sqlite
        }

        fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            self.0.fetch(query)
        }

        fn execute_non_query(&self, query: &SqlQuery) -> Result<u64, QueryError> {
            self.1.set(self.1.get() + 1);
            self.0.execute_non_query(query)
        }
    }

    let counted = Counted(rusqlite::Connection::open_in_memory().unwrap(), std::cell::Cell::new(0));
    let tables = ReportDb::<Connection>::tables();
    assert!(counted.create_tables(&tables).unwrap());
    assert!(!counted.create_tables(&tables).unwrap());
    assert_eq!((counted.1.get(), objects(&counted.0)), (REPORT_DB.len(), REPORT_DB.map(str::to_owned).to_vec()));

    #[derive(Clone, Copy)]
    struct Passed<'a>(&'a SharedConnection<SqliteConnection>);

    impl AsyncExecutor for Passed<'_> {
        type Dialect = Sqlite;

        fn dialect(&self) -> &Sqlite {
            &Sqlite
        }

        async fn fetch(self, query: SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
            self.0.fetch(query).await
        }

        async fn execute_non_query(self, query: SqlQuery) -> Result<u64, QueryError> {
            self.0.execute_non_query(query).await
        }
    }

    let file = TempFile::new("passed");
    let conn = SharedConnection::connect(&file.url()).await.unwrap();
    assert!(Passed(&conn).create_tables(tables.clone()).await.unwrap());
    assert!(!Passed(&conn).create_tables(tables).await.unwrap());
    assert_eq!(objects(&file.open()), REPORT_DB);
}

/// The tables of a context alone are dropped from the last one on.
#[test]
fn the_tables_of_a_context_drop_in_reverse() {
    let db = filled();
    db.source().lock().execute_batch("CREATE TABLE other (id INTEGER); INSERT INTO other VALUES (1);").unwrap();
    for table in Db::tables().iter().rev() {
        db.source().lock().execute_batch(&table.drop_sql()).unwrap();
    }
    assert_eq!(objects(&db.source().lock()), ["table other"]);
    assert!(db.ensure_created().unwrap());
    assert!(db.ensure_deleted().unwrap());
    assert!(objects(&db.source().lock()).is_empty());
}

// What the database enforces

fn blog(id: i64) -> Blog {
    Blog { id, url: format!("blog{id}") }
}

fn author(id: i64, editor_id: Option<i64>) -> Author {
    Author { id, name: format!("author{id}"), editor_id }
}

fn post(id: i64, blog_id: i64, author_id: Option<i64>) -> Post {
    Post { id, blog_id, author_id, slug: format!("post{id}"), year: 2024, archived: false }
}

/// Two blogs, three authors, of whom the first edits the others, three posts, and a like, a report
/// of it and a profile.
fn filled() -> Db {
    let db = Db::new(open());
    db.ensure_created().unwrap();
    db.blog.add_range(&[blog(1), blog(2)]);
    db.author.add_range(&[author(1, None), author(2, Some(1)), author(3, Some(1))]);
    db.post.add_range(&[post(1, 1, Some(1)), post(2, 1, Some(2)), post(3, 2, Some(2))]);
    db.like.add(&Like { post_id: 1, author_id: 3 });
    db.report.add(&Report { id: 1, post: Some(1), reader: Some(3) });
    db.profile.add(&Profile { author_id: 2, bio: "writes".into() });
    db.save_changes().unwrap();
    db.source().discard_changes();
    db
}

/// How many posts, likes, reports and profiles there are.
fn counts(db: &Db) -> [usize; 4] {
    [db.post.count().execute().unwrap(), db.like.count().execute().unwrap(), db.report.count().execute().unwrap(), db.profile.count().execute().unwrap()]
}

#[test]
fn a_unique_index_refuses_a_second_row() {
    let db = filled();
    db.blog.add(&Blog { id: 0, url: "blog1".into() });
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.source().discard_changes();

    // The filter leaves the archived posts out of the index.
    db.post.add(&Post { archived: true, slug: "post1".into(), ..post(0, 1, None) });
    db.save_changes().unwrap();
    db.post.add(&Post { slug: "post1".into(), ..post(0, 2, None) });
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.source().discard_changes();
    assert_eq!(query!(db.post.where_(|p| p.slug == "post1")).count().execute().unwrap(), 2);
}

#[test]
fn a_foreign_key_refuses_a_row_that_refers_to_none() {
    let db = filled();
    db.post.add(&post(0, 9, None));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.source().discard_changes();
    // The key of a profile is that of its author, so `0` is not a key to generate.
    db.profile.add(&Profile { author_id: 0, bio: String::new() });
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.source().discard_changes();
    // Half of a key refers to nothing.
    db.report.add(&Report { id: 0, post: Some(9), reader: None });
    db.save_changes().unwrap();
}

#[test]
fn deleting_a_row_does_what_its_foreign_keys_say() {
    // `Cascade`: the posts of the blog go, but the like of one is reported.
    let db = filled();
    db.blog.remove(&blog(1));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.source().discard_changes();
    db.report.remove(&Report { id: 1, post: Some(1), reader: Some(3) });
    db.blog.remove(&blog(1));
    assert_eq!(db.save_changes().unwrap(), 2);
    assert_eq!(counts(&db), [1, 0, 0, 1]);

    // `SetNull`, with the profile gone by `Cascade`.
    db.author.remove(&author(2, Some(1)));
    db.save_changes().unwrap();
    assert_eq!(db.post.single().execute().unwrap().author_id, None);
    assert_eq!(counts(&db), [1, 0, 0, 0]);

    // `NoAction`, the default of a foreign key that can be `NULL`: the author edits another one.
    db.author.remove(&author(1, None));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    db.source().discard_changes();
    // `Restrict`.
    db.like.add(&Like { post_id: 3, author_id: 3 });
    db.save_changes().unwrap();
    db.author.remove(&author(3, Some(1)));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
    // It is as true for a statement over many rows.
    assert!(violates(query!(db.author.where_(|a| a.id == 3)).execute_delete(), "FOREIGN KEY"));
    assert_eq!(query!(db.blog.where_(|b| b.id == 2)).execute_delete().unwrap(), 1);
    assert_eq!(counts(&db), [0; 4]);
}

/// The database uses the indexes for what they are declared for.
#[test]
fn queries_use_the_indexes() {
    let db = filled();
    let plan = |sql: linqrs::query::SqlQuery| -> String {
        let steps = linqrs::query::Executor::fetch(db.source(), &linqrs::query::SqlQuery { sql: format!("EXPLAIN QUERY PLAN {}", sql.sql), ..sql }).unwrap();
        let steps = steps.into_iter().map(|step| match step.last() {
            Some(Value::Text(step)) => step.clone(),
            other => panic!("{other:?}"),
        });
        steps.collect::<Vec<_>>().join("; ")
    };
    let newest = query!(db.post.where_(|p| p.blog_id == 1).order_by_descending(|p| p.year).select(|p| p.slug));
    assert_eq!(plan(newest.to_sql(&linqrs::query::Sqlite)), "SEARCH posts USING INDEX IX_posts_blog_id_year (blog_id=?)");
    let found = query!(db.author.where_(|a| a.name == "author2").select(|a| a.id));
    assert_eq!(plan(found.to_sql(&linqrs::query::Sqlite)), "SEARCH authors USING COVERING INDEX IX_authors_name (name=?)");
}
