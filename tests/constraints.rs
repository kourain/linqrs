//! Indexes and foreign keys that entities declare, like `HasIndex` and `HasForeignKey`: how
//! `ensure_created` creates them, what the database enforces, and the order in which
//! `save_changes` writes rows that refer to each other.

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
    db.player.add(&Player { id: 7, team_id: 1 });
    db.team.add(&Team { id: 1, captain_id: None });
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

// The order of a save

/// Saves what `queue` queues in the database of `filled`.
fn saved(queue: impl Fn(&Db)) -> (Db, usize) {
    let db = filled();
    queue(&db);
    let written = db.save_changes().unwrap();
    assert!(!db.source().has_changes());
    (db, written)
}

/// The tables of the changes that wait, in the order of the queue.
fn pending(db: &Db) -> Vec<&'static str> {
    db.source().pending_changes().iter().map(Change::table).collect()
}

/// Only the save has another order: the queue is as the calls made it, also after a save failed.
#[test]
fn the_queue_keeps_the_order_of_the_calls() {
    let db = filled();
    db.like.add(&Like { post_id: 10, author_id: 3 });
    db.post.add(&post(10, 12, None));
    db.blog.add(&Blog { id: 12, url: "blog2".into() });
    assert_eq!(pending(&db), ["likes", "posts", "blogs"]);
    assert!(violates(db.save_changes(), "UNIQUE"));
    assert_eq!(pending(&db), ["likes", "posts", "blogs"]);
    db.blog.remove(&blog(2));
    db.post.remove(&post(3, 2, Some(2)));
    assert_eq!(db.save_changes().unwrap(), 5);
    assert_eq!((pending(&db).len(), counts(&db)), (0, [3, 2, 1, 1]));
}

#[test]
fn a_row_is_inserted_after_the_one_it_refers_to() {
    let (db, written) = saved(|db| {
        db.like.add(&Like { post_id: 10, author_id: 11 });
        db.post.add(&post(10, 12, Some(11)));
        // The database generates the key of this one.
        db.post.add(&post(0, 12, Some(13)));
        db.author.add(&author(11, Some(13)));
        db.blog.add(&blog(12));
        // This one refers to itself.
        db.author.add(&author(13, Some(13)));
    });
    assert_eq!((written, counts(&db)), (6, [5, 2, 1, 1]));
}

#[test]
fn a_row_is_deleted_before_the_one_it_refers_to() {
    // With `Cascade`, the database would delete the posts first, and their deletes find no row.
    let (db, written) = saved(|db| {
        db.blog.remove(&blog(1));
        db.author.remove(&author(1, None));
        db.author.remove(&author(3, Some(1)));
        db.author.remove(&author(2, Some(1)));
        db.post.remove(&post(1, 1, Some(1)));
        db.post.remove(&post(2, 1, Some(2)));
        db.like.remove(&Like { post_id: 1, author_id: 3 });
        db.report.remove(&Report { id: 1, post: Some(1), reader: Some(3) });
    });
    assert_eq!((written, counts(&db)), (8, [1, 0, 0, 0]));
}

#[test]
fn a_row_moves_from_a_deleted_one_to_an_inserted_one() {
    let (db, written) = saved(|db| {
        let mut posts = query!(db.post.where_(|p| p.blog_id == 1)).to_list().unwrap();
        db.blog.remove(&blog(1));
        posts.iter_mut().for_each(|post| post.blog_id = 5);
        db.post.update_range(&posts);
        db.blog.add(&blog(5));
    });
    assert_eq!((written, counts(&db)), (4, [3, 1, 1, 1]));
    let mut moved = query!(db.post.where_(|p| p.blog_id == 5).select(|p| p.id)).to_list().unwrap();
    moved.sort_unstable();
    assert_eq!(moved, [1, 2]);
}

/// The post would go with the blog if it came before the delete, and the mistake would go unseen.
#[test]
fn a_row_cannot_refer_to_a_deleted_one() {
    let db = filled();
    let mut second = db.post.find(2).execute().unwrap().unwrap();
    db.blog.remove(&blog(2));
    second.blog_id = 2;
    db.post.update(&second);
    assert!(violates(db.save_changes(), "FOREIGN KEY"));
}

/// Nothing tells the context to which blog a row belonged that it did not read, so the order of the
/// calls is the one that counts.
#[test]
fn a_row_that_is_not_tracked_moves_in_the_order_of_the_calls() {
    let (db, written) = saved(|db| {
        db.post.update_range(&[post(1, 2, Some(1)), post(2, 2, Some(2))]);
        db.blog.remove(&blog(1));
    });
    assert_eq!((written, counts(&db)), (3, [3, 1, 1, 1]));

    let db = filled();
    db.blog.remove(&blog(1));
    db.post.update(&post(2, 2, Some(2)));
    assert!(violates(db.save_changes(), "FOREIGN KEY"));

    // The first change takes the post along that has the slug which the last one takes. The update
    // does not say that the first post was in the second blog before, so nothing waits for it.
    let (db, written) = saved(|db| {
        db.blog.remove(&blog(2));
        db.blog.add(&blog(2));
        db.post.update(&post(1, 2, Some(1)));
        db.post.add(&Post { slug: "post3".into(), ..post(4, 1, None) });
    });
    assert_eq!((written, counts(&db)), (4, [3, 1, 1, 1]));

    // The post may have had its slug before, beside the archived one that is removed later. If it
    // waited for that, it would be gone with its blog.
    for gives_it_up in [false, true] {
        let db = filled();
        db.post.add(&Post { slug: "post3".into(), archived: true, ..post(4, 1, None) });
        db.save_changes().unwrap();
        db.source().discard_changes();
        db.post.update(&post(3, 1, Some(2)));
        db.blog.remove(&blog(2));
        db.post.remove(&Post { slug: "post3".into(), archived: true, ..post(4, 1, None) });
        if gives_it_up {
            db.post.update(&Post { slug: "other".into(), ..post(3, 1, Some(2)) });
        }
        assert_eq!((db.save_changes().unwrap(), counts(&db)), (3 + usize::from(gives_it_up), [3, 1, 1, 1]));
    }

    // But it did not have the slug before the new one, for which nothing says so.
    let db = filled();
    log_writes(&db);
    let second = Post { slug: "new".into(), ..post(2, 1, Some(2)) };
    db.post.add(&Post { slug: "new".into(), ..post(4, 1, None) });
    db.post.update(&post(4, 1, None));
    db.post.update(&second);
    db.post.remove(&second);
    assert_eq!(db.save_changes().unwrap(), 4);
    assert_eq!(logged(&db), ["INSERT posts 4", "UPDATE posts 4", "UPDATE posts 2", "DELETE posts 2"]);
}

/// The database deletes the post with its blog, but not before the update finds it.
#[test]
fn a_row_is_updated_before_the_one_it_refers_to_is_deleted() {
    let (db, written) = saved(|db| {
        let mut third = db.post.find(3).execute().unwrap().unwrap();
        db.blog.remove(&blog(2));
        third.year = 2000;
        db.post.update(&third);
    });
    assert_eq!((written, counts(&db)), (2, [2, 1, 1, 1]));
}

/// The context does not know what a delete does to the rows that refer to the deleted one, so it
/// moves nothing that need not move: here the delete makes room for the new badge.
#[test]
fn a_row_that_stays_without_the_one_it_refers_to_moves_nothing() {
    #[derive(Entity, Debug, Clone)]
    #[entity(table = "teams")]
    struct Team {
        id: i64,
    }

    #[derive(Entity, Debug, Clone)]
    #[entity(table = "badges")]
    struct Badge {
        id: i64,
        #[entity(foreign_key = Team)]
        team_id: i64,
        #[entity(unique)]
        code: String,
    }

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "members")]
    struct Member {
        id: i64,
        #[entity(foreign_key = Team, on_delete = SetNull)]
        team_id: Option<i64>,
        name: String,
    }

    #[derive(DbContext)]
    struct TeamDb {
        team: Table<Team, Connection>,
        badge: Table<Badge, Connection>,
        member: Table<Member, Connection>,
    }

    let db = TeamDb::new(open());
    db.ensure_created().unwrap();
    db.team.add_range(&[Team { id: 1 }, Team { id: 2 }]);
    db.badge.add(&Badge { id: 1, team_id: 1, code: "red".into() });
    let member = Member { id: 1, team_id: Some(1), name: "Ann".into() };
    db.member.add(&member);
    db.save_changes().unwrap();

    db.team.remove(&Team { id: 1 });
    db.badge.add(&Badge { id: 2, team_id: 2, code: "red".into() });
    let member = Member { team_id: None, name: "Bea".into(), ..member };
    db.member.update(&member);
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(db.member.to_list().unwrap(), [member]);
    assert_eq!(query!(db.badge.select(|b| b.id)).to_list().unwrap(), [2]);
}

#[test]
fn a_unique_value_is_given_up_before_another_row_takes_it() {
    let (db, written) = saved(|db| {
        db.blog.add(&Blog { id: 0, url: "blog2".into() });
        let mut second = db.blog.find(2).execute().unwrap().unwrap();
        second.url = "blog1".into();
        db.blog.update(&second);
        let mut first = db.blog.find(1).execute().unwrap().unwrap();
        first.url = "first".into();
        db.blog.update(&first);
        // The posts of the filter, and one that is not among them.
        db.post.add(&Post { slug: "post3".into(), ..post(0, 1, None) });
        db.post.remove(&post(3, 2, Some(2)));
    });
    assert_eq!(written, 5);
    let mut urls = query!(db.blog.select(|b| b.url)).to_list().unwrap();
    urls.sort_unstable();
    assert_eq!(urls, ["blog1", "blog2", "first"]);

    // The second and the third blog have it for a while only.
    let (db, written) = saved(|db| {
        let mut blogs = query!(db.blog.order_by(|b| b.id)).to_list().unwrap();
        let mut rename = |index: usize, url: &str| {
            blogs[index].url = url.into();
            db.blog.update(&blogs[index]);
        };
        rename(0, "first");
        rename(1, "blog1");
        db.blog.add(&Blog { id: 3, url: "blog1".into() });
        rename(1, "second");
        db.blog.add(&Blog { id: 4, url: "blog1".into() });
        db.blog.update(&Blog { id: 3, url: "third".into() });
    });
    assert_eq!(written, 6);
    assert_eq!(query!(db.blog.order_by(|b| b.id).select(|b| b.url)).to_list().unwrap(), ["first", "second", "third", "blog1"]);

    // A change that the caller makes says nothing about the row before, so the same one can be there
    // twice.
    let (_, written) = saved(|db| {
        let mut second = db.blog.find(2).execute().unwrap().unwrap();
        for _ in 0..2 {
            db.source().queue(Change::update(&Blog { id: 1, url: "blog2".into() }));
        }
        second.url = "second".into();
        db.blog.update(&second);
    });
    assert_eq!(written, 3);
}

/// A filter may leave a row out of an index, so what the index needs gives way to what is certain.
#[test]
fn a_filter_gives_way_to_what_is_certain() {
    #[derive(Entity, Debug, Clone)]
    #[entity(table = "pages")]
    #[entity(unique(slug, filter = "draft = 0"))]
    struct Page {
        id: i64,
        #[entity(unique)]
        url: String,
        slug: String,
        draft: bool,
        #[entity(foreign_key = Page)]
        next_id: Option<i64>,
    }

    #[derive(DbContext)]
    struct PageDb {
        page: Table<Page, Connection>,
    }

    let page = |id: i64, slug: &str, draft: bool| Page { id, url: format!("page{id}"), slug: slug.into(), draft, next_id: None };
    let filled = |pages: &[Page]| {
        let db = PageDb::new(open());
        db.ensure_created().unwrap();
        db.page.add_range(pages);
        db.save_changes().unwrap();
        db
    };

    // The draft gives up the slug of the new page, to which it refers from then on.
    let draft = page(1, "a", true);
    let db = filled(std::slice::from_ref(&draft));
    db.page.update(&Page { slug: "b".into(), next_id: Some(2), ..draft.clone() });
    db.page.add(&page(2, "a", false));
    assert_eq!(db.save_changes().unwrap(), 2);

    // The other page takes the url of the draft, which takes its slug.
    let other = page(2, "b", false);
    let db = filled(&[draft.clone(), other.clone()]);
    db.page.update(&Page { url: "page1".into(), slug: "c".into(), ..other });
    db.page.update(&Page { url: "draft".into(), slug: "b".into(), ..draft.clone() });
    assert_eq!(db.save_changes().unwrap(), 2);

    // A page that refers to itself does not wait for itself.
    let own = Page { next_id: Some(1), ..draft };
    let db = filled(std::slice::from_ref(&own));
    db.page.add(&Page { url: "page1".into(), ..page(2, "b", false) });
    db.page.remove(&own);
    assert_eq!(db.save_changes().unwrap(), 2);
}

/// Several changes of one row stay in their order, whatever others wait for.
#[test]
fn the_changes_of_one_row_keep_their_order() {
    let (db, written) = saved(|db| {
        // The post is there before its blog.
        db.post.add(&post(10, 12, None));
        db.post.update(&Post { year: 1, ..post(10, 12, None) });
        db.blog.add(&blog(12));
        db.blog.update(&Blog { id: 12, url: "a".into() });
        db.blog.update(&Blog { id: 12, url: "b".into() });
        db.post.update(&Post { year: 2, ..post(10, 12, None) });
        // One is replaced by another of its key.
        db.like.remove(&Like { post_id: 1, author_id: 3 });
        db.report.remove(&Report { id: 1, post: Some(1), reader: Some(3) });
        db.like.add(&Like { post_id: 1, author_id: 3 });
    });
    assert_eq!((written, counts(&db)), (9, [4, 1, 0, 1]));
    assert_eq!((db.blog.find(12).execute().unwrap().unwrap().url.as_str(), db.post.find(10).execute().unwrap().unwrap().year), ("b", 2));
}

/// No order can swap two unique values: the database refuses the save, which changes nothing.
#[test]
fn changes_that_wait_for_each_other_fail() {
    let db = filled();
    db.blog.update(&Blog { id: 1, url: "blog2".into() });
    db.blog.update(&Blog { id: 2, url: "blog1".into() });
    db.blog.add(&blog(3));
    // The context does not know that the urls were others, so it cannot tell. Neither can the
    // database, once it does.
    assert!(violates(db.save_changes(), "UNIQUE"));
    db.source().discard_changes();
    let (mut first, mut second) = (db.blog.find(1).execute().unwrap().unwrap(), db.blog.find(2).execute().unwrap().unwrap());
    std::mem::swap(&mut first.url, &mut second.url);
    db.blog.update_range(&[first.clone(), second.clone()]);
    db.blog.add(&blog(3));
    assert!(violates(db.save_changes(), "UNIQUE"));
    assert_eq!((db.source().pending_changes().len(), db.blog.count().execute().unwrap()), (3, 2));

    // A third value makes it possible.
    db.blog.update(&Blog { url: "third".into(), ..first });
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(query!(db.blog.order_by(|b| b.id).select(|b| b.url)).to_list().unwrap(), ["third", "blog1", "blog3"]);
}

#[tokio::test]
async fn an_async_save_has_the_same_order() {
    #[derive(DbContext)]
    struct AsyncDb {
        post: Table<Post, SharedConnection<SqliteConnection>>,
        blog: Table<Blog, SharedConnection<SqliteConnection>>,
    }

    let db = AsyncDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.post.add_range(&[post(1, 1, None), post(2, 1, None)]);
    db.blog.add(&blog(1));
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    db.blog.remove(&blog(1));
    db.post.remove(&post(1, 1, None));
    db.post.remove(&post(2, 1, None));
    db.post.add(&Post { slug: "post1".into(), ..post(3, 2, None) });
    db.blog.add(&Blog { id: 2, url: "blog1".into() });
    assert_eq!(db.save_changes_async().await.unwrap(), 5);
    assert_eq!(db.post.single_async().await.unwrap().id, 3);
    // The row that is not found is still the right one.
    db.post.update(&post(9, 2, None));
    db.blog.remove(&blog(9));
    let error = db.save_changes_async().await.unwrap_err();
    assert!(matches!(&error, QueryError::RowNotFound { sql } if sql.starts_with(r#"UPDATE "posts""#)), "{error}");
}

/// The row that another writer changed is the one that the context forgets, wherever the save wrote
/// it, so that the entity can be loaded and saved again.
#[test]
fn a_conflict_is_about_the_row_that_was_not_found() {
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "stocks")]
    struct Stock {
        id: i64,
        #[entity(foreign_key = Blog)]
        blog_id: i64,
        #[entity(concurrency_token)]
        count: i64,
    }

    #[derive(DbContext)]
    struct StockDb {
        stock: Table<Stock, Connection>,
        blog: Table<Blog, Connection>,
    }

    let db = StockDb::new(open());
    db.ensure_created().unwrap();
    db.blog.add(&blog(1));
    db.stock.add_range(&[Stock { id: 1, blog_id: 1, count: 10 }, Stock { id: 2, blog_id: 1, count: 10 }]);
    db.save_changes().unwrap();
    let stocks = db.stock.to_list().unwrap();
    db.source().lock().execute_batch("UPDATE stocks SET count = 11 WHERE id = 1").unwrap();

    // The first one waits for the blog that is queued last.
    db.stock.update(&Stock { blog_id: 2, count: 5, ..stocks[0].clone() });
    db.stock.update(&Stock { count: 6, ..stocks[1].clone() });
    db.blog.add(&blog(2));
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    let first = db.stock.find(1).execute().unwrap().unwrap();
    assert_eq!(first.count, 11);
    db.stock.update(&Stock { blog_id: 2, count: 12, ..first });
    assert_eq!(db.save_changes().unwrap(), 3);
    assert_eq!(query!(db.stock.order_by(|s| s.id).select(|s| (s.blog_id, s.count))).to_list().unwrap(), [(2, 12), (1, 6)]);
}

/// A long chain of rows, each of which refers to the next one of the queue.
#[test]
fn a_long_chain_is_saved_in_reverse() {
    const COUNT: i64 = 20_000;
    let db = Db::new(open());
    db.ensure_created().unwrap();
    let authors: Vec<Author> = (1..=COUNT).rev().map(|id| author(id, (id > 1).then_some(id - 1))).collect();
    db.author.add_range(&authors);
    assert_eq!(db.save_changes().unwrap(), COUNT as usize);
    let mut authors = authors;
    authors.reverse();
    db.author.remove_range(&authors);
    assert_eq!(db.save_changes().unwrap(), COUNT as usize);
    assert_eq!(db.author.count().execute().unwrap(), 0);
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

/// Every row of the database.
#[derive(Debug, Clone, PartialEq)]
struct Rows {
    blogs: Vec<Blog>,
    authors: Vec<Author>,
    posts: Vec<Post>,
    likes: Vec<Like>,
    reports: Vec<Report>,
    profiles: Vec<Profile>,
}

/// A row by its table and its key.
type RowKey = (&'static str, i64, i64);

/// The unique values of some rows, by their keys.
type Texts = Vec<(i64, String)>;

impl Rows {
    fn of(db: &Db) -> Self {
        Rows {
            blogs: query!(db.blog.order_by(|b| b.id)).to_list().unwrap(),
            authors: query!(db.author.order_by(|a| a.id)).to_list().unwrap(),
            posts: query!(db.post.order_by(|p| p.id)).to_list().unwrap(),
            likes: query!(db.like.order_by(|l| l.post_id).then_by(|l| l.author_id)).to_list().unwrap(),
            reports: query!(db.report.order_by(|r| r.id)).to_list().unwrap(),
            profiles: query!(db.profile.order_by(|p| p.author_id)).to_list().unwrap(),
        }
    }

    /// The rows that `row` refers to.
    fn referred_to_by(&self, row: RowKey) -> Vec<RowKey> {
        let (table, key, second) = row;
        let author = |id: i64| ("authors", id, 0);
        match table {
            "authors" => self.authors.iter().filter(|a| a.id == key).filter_map(|a| a.editor_id).map(author).collect(),
            "posts" => {
                let post = self.posts.iter().find(|p| p.id == key);
                post.map(|p| ("blogs", p.blog_id, 0)).into_iter().chain(post.and_then(|p| p.author_id).map(author)).collect()
            }
            "likes" if self.likes.contains(&Like { post_id: key, author_id: second }) => vec![("posts", key, 0), author(second)],
            "reports" => self.reports.iter().filter(|r| r.id == key).filter_map(|r| Some(("likes", r.post?, r.reader?))).collect(),
            "profiles" if self.profiles.iter().any(|p| p.author_id == key) => vec![author(key)],
            _ => Vec::new(),
        }
    }

    fn keys(&self) -> Vec<RowKey> {
        let blogs = self.blogs.iter().map(|b| ("blogs", b.id, 0));
        let authors = self.authors.iter().map(|a| ("authors", a.id, 0));
        let posts = self.posts.iter().map(|p| ("posts", p.id, 0));
        let likes = self.likes.iter().map(|l| ("likes", l.post_id, l.author_id));
        let reports = self.reports.iter().map(|r| ("reports", r.id, 0));
        let profiles = self.profiles.iter().map(|p| ("profiles", p.author_id, 0));
        blogs.chain(authors).chain(posts).chain(likes).chain(reports).chain(profiles).collect()
    }

    /// The rows that `row` refers to, those that they refer to, and so on.
    fn reached_by(&self, row: RowKey) -> Vec<RowKey> {
        let mut reached = self.referred_to_by(row);
        let mut next = 0;
        while let Some(&row) = reached.get(next) {
            for row in self.referred_to_by(row) {
                if !reached.contains(&row) {
                    reached.push(row);
                }
            }
            next += 1;
        }
        reached
    }
}

/// One change of a save.
struct Step {
    row: RowKey,
    is_delete: bool,
    text: String,
    queue: Box<dyn Fn(&Db)>,
    /// The rows that its row referred to when it was written, and from then on.
    before: Vec<RowKey>,
    after: Vec<RowKey>,
    /// Those of `before` without which it could not be there, so that they are deleted later.
    needed: Vec<RowKey>,
    /// Those that it reached before and after, and those that the rows reached that went with it.
    reached: Vec<RowKey>,
    /// The rows that a cascade deleted with it.
    gone: Vec<RowKey>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Add,
    Update,
    Remove,
}

fn step<E: EntityValues + Clone + std::fmt::Debug + 'static>(table: fn(&Db) -> &Table<E, Connection>, kind: Kind, key: (i64, i64), entity: E) -> Step {
    Step {
        row: (E::TABLE, key.0, key.1),
        is_delete: kind == Kind::Remove,
        text: format!("{kind:?} {entity:?}"),
        queue: Box::new(move |db| match kind {
            Kind::Add => drop(table(db).add(&entity)),
            Kind::Update => drop(table(db).update(&entity)),
            Kind::Remove => table(db).remove(&entity),
        }),
        before: Vec::new(),
        after: Vec::new(),
        needed: Vec::new(),
        reached: Vec::new(),
        gone: Vec::new(),
    }
}

/// The keys and unique values that a save may use: new ones, and those that one of its changes gave
/// up. What a cascade frees is unknown to the context, so no other change can wait for it.
#[derive(Default)]
struct Free {
    last: i64,
    ids: Vec<(&'static str, i64)>,
    urls: Vec<String>,
    slugs: Vec<String>,
    /// The slugs of the posts that a cascade took away.
    lost: Vec<String>,
    /// The values that a change of the save took. Once given up, no other row takes them, unless
    /// the order of the calls is one that the database accepts: which of two rows has a value first
    /// is not known otherwise.
    taken: Vec<String>,
    is_in_order: bool,
    /// Whether posts take the slug of an archived one, which the index leaves out. The context does
    /// not know that, so that it may move them, and what a cascade does is not to depend on them.
    shares_slugs: bool,
}

impl Free {
    fn id(&mut self, random: &mut Random, table: &'static str) -> i64 {
        let given_up: Vec<usize> = (0..self.ids.len()).filter(|&index| self.ids[index].0 == table).collect();
        if let Some(index) = random.pick_or_none(&given_up) {
            return self.ids.swap_remove(index).1;
        }
        self.last += 1;
        self.last
    }

    fn text(random: &mut Random, last: &mut i64, given_up: &mut Vec<String>) -> String {
        if !given_up.is_empty() && random.below(3) > 0 {
            return given_up.swap_remove(random.below(given_up.len()));
        }
        *last += 1;
        format!("text{last}")
    }

    fn url(&mut self, random: &mut Random) -> String {
        Self::text(random, &mut self.last, &mut self.urls)
    }

    fn slug(&mut self, random: &mut Random, rows: &Rows) -> String {
        let archived: Vec<&Post> = rows.posts.iter().filter(|p| p.archived && !self.lost.contains(&p.slug)).collect();
        match random.pick(&archived) {
            Some(post) if self.shares_slugs && random.below(2) == 0 => post.slug.clone(),
            _ => Self::text(random, &mut self.last, &mut self.slugs),
        }
    }
}

/// A change that the database may refuse.
fn random_step(random: &mut Random, rows: &Rows, free: &mut Free) -> Option<Step> {
    let blogs: Vec<i64> = rows.blogs.iter().map(|b| b.id).collect();
    let authors: Vec<i64> = rows.authors.iter().map(|a| a.id).collect();
    let kind = [Kind::Add, Kind::Update, Kind::Update, Kind::Remove, Kind::Remove][random.below(5)];
    Some(match random.below(9) {
        0 | 1 => {
            let blog = match kind {
                Kind::Add => Blog { id: free.id(random, "blogs"), url: free.url(random) },
                Kind::Update => Blog { url: free.url(random), ..random.pick(&rows.blogs)? },
                Kind::Remove => random.pick(&rows.blogs)?,
            };
            step(|db| &db.blog, kind, (blog.id, 0), blog)
        }
        2 | 3 => {
            let editor_id = random.pick_or_none(&authors);
            let author = match kind {
                Kind::Add => author(free.id(random, "authors"), editor_id),
                Kind::Update => Author { editor_id, ..random.pick(&rows.authors)? },
                Kind::Remove => random.pick(&rows.authors)?,
            };
            step(|db| &db.author, kind, (author.id, 0), author)
        }
        4..7 => {
            let mut post = match kind {
                Kind::Add => post(free.id(random, "posts"), random.pick(&blogs)?, random.pick_or_none(&authors)),
                _ => random.pick(&rows.posts)?,
            };
            if kind == Kind::Add || (kind == Kind::Update && random.below(2) == 0) {
                // Two posts do not swap their slugs: which one has to be first is up to the filter.
                let is_shared = !free.is_in_order && (free.taken.contains(&post.slug) || rows.posts.iter().any(|other| other.id != post.id && other.slug == post.slug));
                let slug = if is_shared { Free::text(random, &mut free.last, &mut Vec::new()) } else { free.slug(random, rows) };
                // The context does not see that a row enters the index when only the filter tells.
                if slug != post.slug {
                    post.archived = random.below(2) == 0;
                }
                post.slug = slug;
            }
            if kind == Kind::Update {
                match random.below(3) {
                    0 => post.blog_id = random.pick(&blogs)?,
                    1 => post.author_id = random.pick_or_none(&authors),
                    _ => post.year += 1,
                }
            }
            step(|db| &db.post, kind, (post.id, 0), post)
        }
        7 => {
            let posts: Vec<i64> = rows.posts.iter().map(|p| p.id).collect();
            match kind {
                Kind::Remove => {
                    let like = random.pick(&rows.likes)?;
                    step(|db| &db.like, kind, (like.post_id, like.author_id), like)
                }
                _ => {
                    let like = Like { post_id: random.pick(&posts)?, author_id: random.pick(&authors)? };
                    step(|db| &db.like, Kind::Add, (like.post_id, like.author_id), like)
                }
            }
        }
        _ if random.below(2) == 0 => {
            let like = random.pick_or_none(&rows.likes);
            let (post, reader) = (like.as_ref().map(|l| l.post_id), like.map(|l| l.author_id));
            let report = match kind {
                Kind::Add => Report { id: free.id(random, "reports"), post, reader },
                Kind::Update => Report { post, reader, ..random.pick(&rows.reports)? },
                Kind::Remove => random.pick(&rows.reports)?,
            };
            step(|db| &db.report, kind, (report.id, 0), report)
        }
        _ => {
            let profile = match kind {
                Kind::Add => Profile { author_id: random.pick(&authors)?, bio: "new".into() },
                Kind::Update => Profile { bio: "other".into(), ..random.pick(&rows.profiles)? },
                Kind::Remove => random.pick(&rows.profiles)?,
            };
            step(|db| &db.profile, kind, (profile.author_id, 0), profile)
        }
    })
}

/// Changes that can be saved one by one, up to `count` of them, which `db` then has.
fn random_steps(random: &mut Random, db: &Db, free: &mut Free, count: usize) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    // What a cascade took away can come back, but no change can wait for it.
    let mut known: Vec<RowKey> = Vec::new();
    for _ in 0..count * 3 {
        let rows = Rows::of(db);
        let Some(mut step) = random_step(random, &rows, free) else {
            continue;
        };
        (step.queue)(db);
        let is_refused = (!step.text.starts_with("Update") && known.contains(&step.row))
            || (free.shares_slugs && step.is_delete && rows.keys().iter().any(|row| rows.referred_to_by(*row).contains(&step.row)));
        if steps.len() == count || !db.source().has_changes() || is_refused || db.save_changes().is_err() {
            db.source().discard_changes();
            continue;
        }
        let after = Rows::of(db);
        step.before = rows.referred_to_by(step.row);
        step.after = after.referred_to_by(step.row);
        // The author of a post is set to `NULL`.
        step.needed = step.before.iter().copied().filter(|row| step.row.0 != "posts" || row.0 != "authors").collect();
        step.reached = rows.reached_by(step.row);
        step.reached.extend(after.reached_by(step.row));
        let left = after.keys();
        step.gone = rows.keys().into_iter().filter(|row| *row != step.row && !left.contains(row)).collect();
        for gone in &step.gone {
            step.reached.extend(rows.reached_by(*gone));
        }
        // The context does not know that the author of a post became `NULL`, so it would find no
        // change in a post that refers to another author of the same key.
        let had_posts = step.row.0 == "authors" && rows.posts.iter().any(|p| p.author_id == Some(step.row.1));
        let is_reached = had_posts || steps.iter().any(|other| other.reached.contains(&step.row));
        if step.is_delete && !is_reached && ["blogs", "authors", "posts", "reports"].contains(&step.row.0) {
            free.ids.push((step.row.0, step.row.1));
        }
        // A cascade deletes no blog.
        let texts = |rows: &Rows| -> (Texts, Texts) {
            let posts = rows.posts.iter().filter(|p| left.contains(&("posts", p.id, 0)) || step.row == ("posts", p.id, 0));
            (rows.blogs.iter().map(|b| (b.id, b.url.clone())).collect(), posts.map(|p| (p.id, p.slug.clone())).collect())
        };
        let ((urls, slugs), (new_urls, new_slugs)) = (texts(&rows), texts(&after));
        for (old, new, given_up) in [(urls, new_urls, &mut free.urls), (slugs, new_slugs, &mut free.slugs)] {
            let gone = old.iter().filter(|text| !new.contains(text)).map(|(_, text)| text.clone());
            given_up.extend(gone.filter(|text| free.is_in_order || !free.taken.contains(text)));
            free.taken.extend(new.iter().filter(|text| !old.contains(text)).map(|(_, text)| text.clone()));
        }
        let is_there = |post: &Post| after.posts.iter().any(|p| p.id == post.id) || step.row == ("posts", post.id, 0);
        free.lost.extend(rows.posts.iter().filter(|p| !is_there(p)).map(|p| p.slug.clone()));
        free.slugs.retain(|slug| !free.lost.contains(slug));
        if step.row.0 == "likes" || step.row.0 == "profiles" {
            known.push(step.row);
        }
        steps.push(step);
    }
    steps
}

/// Any order of the calls in which the changes of a row stay in their order, and so do those that
/// make a row refer to another one with the delete of that one. When a cascade reaches further than
/// to the rows that refer to the deleted one, the context does not know it, so that everything
/// that came before the delete stays before it.
fn shuffled(random: &mut Random, steps: &[Step]) -> Vec<usize> {
    let mut left: Vec<usize> = (0..steps.len()).collect();
    let mut order = Vec::new();
    while !left.is_empty() {
        let index = random.below(left.len());
        let step = &steps[left[index]];
        let reaches = |other: &Step| step.is_delete && other.reached.contains(&step.row) && !other.needed.contains(&step.row);
        let is_last = steps[..left[index]].iter().any(|other| (reaches(other) || step.gone.contains(&other.row)) && !other.after.contains(&step.row));
        let is_next = left[..index].iter().map(|&other| &steps[other]).all(|other| {
            let is_replaced = other.is_delete && step.after.contains(&other.row) && !step.before.contains(&other.row);
            !is_last && other.row != step.row && !reaches(other) && !is_replaced
        });
        if is_next {
            order.push(left.remove(index));
        }
    }
    order
}

/// Records each row that is written, in a table of its own.
fn log_writes(db: &Db) {
    let connection = db.source().lock();
    connection.execute_batch("CREATE TABLE log (entry TEXT)").unwrap();
    for (table, key) in [("blogs", "id"), ("authors", "id"), ("posts", "id"), ("likes", "post_id"), ("reports", "id"), ("profiles", "author_id")] {
        for (write, row) in [("INSERT", "new"), ("UPDATE", "new"), ("DELETE", "old")] {
            let entry = format!("INSERT INTO log VALUES ('{write} {table} ' || {row}.{key})");
            connection.execute_batch(&format!("CREATE TRIGGER {write}_{table} AFTER {write} ON {table} BEGIN {entry}; END")).unwrap();
        }
    }
}

fn logged(db: &Db) -> Vec<String> {
    let connection = db.source().lock();
    let mut statement = connection.prepare("SELECT entry FROM log ORDER BY rowid").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Queues `steps` in `order` in `db`, which tracks its rows or not, and saves them at once: it then
/// has the rows of `single`.
fn save_as(single: &Db, db: &Db, steps: &[Step], order: impl IntoIterator<Item = usize>, is_tracked: bool, seed: u64) {
    let mut text = format!("seed {seed}, from {:?}", Rows::of(db));
    if !is_tracked {
        db.source().discard_changes();
    }
    for index in order {
        (steps[index].queue)(db);
        text += &format!("\n{index}: {}", steps[index].text);
    }
    match db.save_changes() {
        Ok(saved) => assert_eq!(saved, steps.len(), "{text}"),
        Err(error) => panic!("{error}, {text}"),
    }
    assert_eq!(Rows::of(single), Rows::of(db), "{text}");
}

/// Saves random changes one by one in a database and at once in another one: first in the order in
/// which the database accepts them, which the save keeps unless a filter leaves out rows, then in
/// any other. Returns how many there were in the second save.
fn random_save(seed: u64) -> usize {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let (single, db) = (Db::new(open()), Db::new(open()));
    for db in [&single, &db] {
        db.ensure_created().unwrap();
        log_writes(db);
    }
    let shares_slugs = seed.is_multiple_of(2);
    let mut free = Free { is_in_order: true, shares_slugs, ..Free::default() };
    for is_tracked in [true, false] {
        let steps = random_steps(&mut random, &single, &mut free, 15);
        save_as(&single, &db, &steps, 0..steps.len(), is_tracked, seed);
        if !shares_slugs {
            assert_eq!(logged(&single), logged(&db), "seed {seed}: an order that the database accepts stays");
        }
    }

    let mut free = Free { last: free.last, shares_slugs, ..Free::default() };
    let steps = random_steps(&mut random, &single, &mut free, 10);
    save_as(&single, &db, &steps, shuffled(&mut random, &steps), true, seed);
    steps.len()
}

/// A save writes changes in an order that the database accepts, whatever the order of the calls.
#[test]
fn a_save_finds_an_order_for_random_changes() {
    let written: usize = (1..=150).map(random_save).sum();
    assert!(written > 1000, "{written} changes");
}
