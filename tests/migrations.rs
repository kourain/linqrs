//! Migrations written from the changes of the entities, like `dotnet ef migrations add`.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use linqrs::query::{DbContext, DbEnum, Entity, Migration, NewMigration, QueryError, SharedConnection, Table};

type Shared = SharedConnection<rusqlite::Connection>;

/// A folder for migrations that is deleted at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("linqrs-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&path).unwrap();
        Folder(path)
    }

    fn write(&self, id: &str, sql: &str) {
        std::fs::write(self.0.join(format!("{id}.sql")), sql).unwrap();
    }

    fn migrations(&self) -> Vec<Migration> {
        read(&self.0)
    }

    /// The script of the last migration.
    fn last(&self) -> String {
        self.migrations().last().unwrap().sql().to_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(folder: &Path) -> Vec<Migration> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder).unwrap().map(|file| file.unwrap().path()).collect();
    files.sort();
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let text = |file: &Path| leak(std::fs::read_to_string(file).unwrap());
    let migration = |file: &PathBuf| {
        let (id, down) = (file.file_stem().unwrap().to_str().unwrap().to_owned(), file.with_extension("down.sql"));
        let migration = Migration::new(leak(id), text(file));
        if down.is_file() { migration.with_down(text(&down)) } else { migration }
    };
    files.iter().filter(|file| !file.to_str().unwrap().ends_with(".down.sql")).map(migration).collect()
}

fn empty() -> Shared {
    SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap())
}

fn refusal<T: std::fmt::Debug>(result: Result<T, QueryError>) -> String {
    match result {
        Err(QueryError::MigrationNotAdded { reason }) => reason,
        other => panic!("expected a refusal, found {other:?}"),
    }
}

/// Versions of a model, each a module with the context `Db`.
macro_rules! model {
    ($name:ident { $($field:ident: $entity:ident,)+ } $($items:item)+) => {
        mod $name {
            #![allow(dead_code)]
            use super::*;

            $(#[derive(Entity)] $items)+

            #[derive(DbContext)]
            pub struct Db {
                $(pub $field: Table<$entity, Shared>,)+
            }
        }
    };
}

model! {
    first { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors")]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, url: Option<String> }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: String, #[entity(foreign_key = Blog)] blog_id: i64 }
}

// Columns that `ALTER TABLE` can add, and indexes.
model! {
    second { author: Author, blog: Blog, post: Post, tag: Tag, }
    #[entity(table = "authors")]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs", index(stars, descending(title)))]
    pub struct Blog { id: i64, title: String, url: Option<String>, stars: i32, rating: f64, #[entity(unique)] code: Option<String> }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: String, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(foreign_key = Author)] author_id: Option<i64> }
    #[entity(table = "tags")]
    pub struct Tag { #[entity(key, foreign_key = Post)] post_id: i64, #[entity(key)] name: String }
}

// Changes for which a table is rebuilt.
model! {
    third { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors")]
    pub struct Author { id: i64, #[entity(unique)] name: String }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, url: String, #[entity(foreign_key = Author)] owner_id: i64 }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: Option<String>, #[entity(foreign_key = Blog, on_delete = SetNull)] blog_id: Option<i64> }
}

// Other keys and types, and a table less.
model! {
    fourth { author: Author, blog: Blog, }
    #[entity(table = "authors")]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs", unique(title, url))]
    pub struct Blog { #[entity(key)] title: String, id: String, url: Option<String>, #[entity(foreign_key = Author, on_delete = Restrict)] owner_id: Option<i64> }
}

// Defaults, computed columns and checks.
model! {
    fifth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "length(name) > 1"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, #[entity(default = "none")] url: String, #[entity(default = 5)] stars: i32, #[entity(default_sql = "abs(-2)")] rating: f64, #[entity(computed = "title || '!'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, #[entity(default = "empty")] body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(computed = "length(body)", stored)] size: Option<i64> }
}

// The same with other ones.
model! {
    sixth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "length(name) > 0"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs", check("CK_stars", "stars < 100"))]
    pub struct Blog { id: i64, title: String, url: Option<String>, #[entity(default = 6)] stars: i32, rating: f64, #[entity(computed = "title || '?'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, size: Option<i64>, #[entity(computed = "id + blog_id")] sum: i64 }
}

const TABLES: [&str; 4] = ["authors", "blogs", "posts", "tags"];

fn rows(connection: &rusqlite::Connection, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
    let mut statement = connection.prepare(sql).unwrap();
    let width = statement.column_count();
    statement.query_map([], |row| (0..width).map(|position| row.get(position)).collect()).unwrap().collect::<Result<_, _>>().unwrap()
}

fn names(connection: &rusqlite::Connection, sql: &str) -> Vec<String> {
    connection.prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Adds the migration to the model `C`, with the values and the consent that it asks for.
fn add_all<C: DbContext>(folder: &Folder) {
    let mut migration = NewMigration::new(format!("change_{}", folder.migrations().len())).allow_data_loss();
    let mut values = vec![
        ("blogs.url", "'none'"),
        ("blogs.owner_id", "(SELECT min(id) FROM authors)"),
        ("posts.blog_id", "(SELECT min(rowid) FROM blogs)"),
        ("posts.body", "''"),
    ];
    loop {
        match C::add_migration(&folder.0, migration.clone()) {
            Ok(_) => return,
            Err(QueryError::MigrationNotAdded { reason }) => {
                let position = values.iter().position(|(column, _)| reason.contains(&format!("`.default_value(\"{column}\""))).unwrap_or_else(|| panic!("{reason}"));
                let (column, value) = values.remove(position);
                migration = migration.default_value(column, value);
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// The columns, keys, indexes and checks of all tables, without the defaults, of which one may stay.
fn schema_of(source: &Shared) -> Vec<String> {
    let connection = source.lock();
    let mut found = Vec::new();
    for table in names(&connection, "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite%' AND name <> '__linqrs_migrations' ORDER BY name") {
        let list = |sql: &str| names(&connection, &sql.replace('?', &format!("'{table}'"))).into_iter().map(|line| format!("{table} {line}")).collect::<Vec<_>>();
        found.extend(list("SELECT concat_ws(' ', name, type, \"notnull\", pk, hidden) FROM pragma_table_xinfo(?) ORDER BY name"));
        found.extend(list("SELECT concat_ws(' ', \"from\", \"table\", \"to\", on_delete) FROM pragma_foreign_key_list(?) ORDER BY 1"));
        found.extend(list("SELECT concat_ws(' ', name, \"unique\", (SELECT group_concat(name || desc) FROM pragma_index_xinfo(l.name) WHERE key)) FROM pragma_index_list(?) l ORDER BY 1"));
        found.extend(list("SELECT (instr(lower(sql), 'autoincrement') > 0) || ' ' || (length(sql) - length(replace(sql, 'CHECK', ''))) FROM sqlite_master WHERE type = 'table' AND name = ?"));
    }
    found
}

/// Goes from the model `A` to `B` in a database with rows.
fn change<A: DbContext<Source = Shared>, B: DbContext<Source = Shared>>(create: fn(Shared) -> A, name: &str) {
    let folder = Folder::new();
    add_all::<A>(&folder);
    assert!(!A::has_pending_model_changes(&folder.migrations()).unwrap(), "{name}");

    let source = empty();
    let context = create(source.clone());
    context.migrate(&folder.migrations()).unwrap();
    {
        let connection = source.lock();
        for table in TABLES {
            // Without the computed ones.
            let columns = names(&connection, &format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid"));
            for row in 1..=3 {
                let value = |column: &String| match column.as_str() {
                    // Post 2 is of blog 1, so a rebuild that deletes with the foreign keys would lose it.
                    "blog_id" | "owner_id" | "author_id" => "1".to_owned(),
                    "id" | "post_id" | "stars" => row.to_string(),
                    "rating" => "0.5".to_owned(),
                    other => format!("'{other} {row}'"),
                };
                if !columns.is_empty() {
                    let values: Vec<String> = columns.iter().map(value).collect();
                    connection.execute_batch(&format!("INSERT INTO {table} ({}) VALUES ({})", columns.join(", "), values.join(", "))).unwrap();
                }
            }
        }
    }
    let common = |connection: &rusqlite::Connection| -> Vec<(String, Vec<String>)> {
        TABLES.iter().map(|table| (table.to_string(), names(connection, &format!("SELECT name FROM pragma_table_info('{table}') ORDER BY name")))).collect()
    };
    let before = common(&source.lock());
    let start = schema_of(&source);

    add_all::<B>(&folder);
    assert!(!B::has_pending_model_changes(&folder.migrations()).unwrap(), "{name}");
    let content = |tables: &[(String, Vec<String>)]| -> Vec<_> {
        let connection = source.lock();
        // A key may change its type from a number to a text.
        tables.iter().map(|(table, columns)| rows(&connection, &format!("SELECT {} FROM {table} ORDER BY rowid", columns.iter().map(|column| format!("CAST({column} AS TEXT)")).collect::<Vec<_>>().join(", ")))).collect()
    };
    let probe = Folder::new();
    add_all::<B>(&probe);
    let target = empty();
    target.migrate(&probe.migrations()).unwrap();
    let after = common(&target.lock());
    let shared: Vec<(String, Vec<String>)> =
        before.iter().zip(&after).map(|((table, old), (_, new))| (table.clone(), old.iter().filter(|column| new.contains(column)).cloned().collect())).filter(|(_, columns): &(_, Vec<String>)| !columns.is_empty()).collect();
    let expected = content(&shared);
    context.migrate(&folder.migrations()).unwrap_or_else(|error| panic!("{name}: {error}\n{}", folder.last()));
    assert_eq!(content(&shared), expected, "{name}\n{}", folder.last());
    let connection = source.lock();
    assert!(rows(&connection, "PRAGMA foreign_key_check").is_empty(), "{name}");
    assert_eq!(rows(&connection, "PRAGMA foreign_keys"), [[rusqlite::types::Value::Integer(1)]]);
    assert_eq!(rows(&connection, "SELECT name FROM sqlite_master WHERE name LIKE 'linqrs_new%'").len(), 0);
    drop(connection);

    // The way back, and forward again.
    let all = folder.migrations();
    let first = all[0].id();
    let clear = || TABLES.iter().rev().for_each(|table| drop(source.lock().execute(&format!("DELETE FROM {table}"), [])));
    let mut back = context.migrate_to(&all, first);
    if let Err(error) = &back {
        // A required foreign key that comes back finds no row to refer to.
        assert!(error.to_string().to_lowercase().contains("refer"), "{name}: {error}\n{}", all[1].down().unwrap());
        clear();
        back = context.migrate_to(&all, first);
    } else {
        assert_eq!(content(&shared), expected, "{name}\n{}", all[1].down().unwrap());
    }
    assert_eq!(back.unwrap_or_else(|error| panic!("{name}: {error}\n{}", all[1].down().unwrap())), [all[1].id()], "{name}");
    assert_eq!(schema_of(&source), start, "{name}\n{}", all[1].down().unwrap());
    clear();
    assert_eq!(context.migrate_to(&all, all[1].id()).unwrap(), [all[1].id()], "{name}");
    assert!(!B::has_pending_model_changes(&all).unwrap());
    assert_eq!(context.migrate_to(&all, "0").unwrap(), [all[1].id(), first], "{name}");
    assert!(schema_of(&source).is_empty(), "{name}");
}


/// From every version to every other one, with the rows of the columns that both have.
#[test]
fn every_model_becomes_every_other_one_with_its_rows() {
    macro_rules! pairs {
        ($($from:ident => $($to:ident)+;)+) => { $($(change::<$from::Db, $to::Db>($from::Db::new, concat!(stringify!($from), " to ", stringify!($to)));)+)+ };
    }
    pairs! {
        first => first second third fourth fifth sixth;
        second => first second third fourth fifth sixth;
        third => first second third fourth fifth sixth;
        fourth => first second third fourth fifth sixth;
        fifth => first second third fourth fifth sixth;
        sixth => first second third fourth fifth sixth;
    }
}

#[test]
fn a_migration_is_readable_sql() {
    let folder = Folder::new();
    let path = first::Db::add_migration(&folder.0, "create").unwrap();
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(name.len() == 25 && name.ends_with("_create.sql") && name.starts_with("20"), "{name}");
    let expected = r#"CREATE TABLE "authors" (
    "id" INTEGER NOT NULL CONSTRAINT "PK_authors" PRIMARY KEY AUTOINCREMENT,
    "name" TEXT NOT NULL
);
CREATE TABLE "blogs" (
    "id" INTEGER NOT NULL CONSTRAINT "PK_blogs" PRIMARY KEY AUTOINCREMENT,
    "title" TEXT NOT NULL,
    "url" TEXT
);
CREATE TABLE "posts" (
    "id" INTEGER NOT NULL CONSTRAINT "PK_posts" PRIMARY KEY AUTOINCREMENT,
    "body" TEXT NOT NULL,
    "blog_id" INTEGER NOT NULL,
    CONSTRAINT "FK_posts_blogs_blog_id" FOREIGN KEY ("blog_id") REFERENCES "blogs" ("id") ON DELETE CASCADE
);
CREATE INDEX "IX_posts_blog_id" ON "posts" ("blog_id");
"#;
    assert_eq!(folder.last(), expected);

    second::Db::add_migration(&folder.0, "more").unwrap();
    let expected = r#"CREATE TABLE "tags" (
    "post_id" INTEGER NOT NULL,
    "name" TEXT NOT NULL,
    CONSTRAINT "PK_tags" PRIMARY KEY ("post_id", "name"),
    CONSTRAINT "FK_tags_posts_post_id" FOREIGN KEY ("post_id") REFERENCES "posts" ("id") ON DELETE CASCADE
);
-- The rows that exist get 0 in "stars".
ALTER TABLE "blogs" ADD "stars" INTEGER NOT NULL DEFAULT 0;
-- The rows that exist get 0.0 in "rating".
ALTER TABLE "blogs" ADD "rating" REAL NOT NULL DEFAULT 0.0;
ALTER TABLE "blogs" ADD "code" TEXT;
ALTER TABLE "posts" ADD "author_id" INTEGER CONSTRAINT "FK_posts_authors_author_id" REFERENCES "authors" ("id");
CREATE UNIQUE INDEX "IX_blogs_code" ON "blogs" ("code");
CREATE INDEX "IX_blogs_stars_title" ON "blogs" ("stars", "title" DESC);
CREATE INDEX "IX_posts_author_id" ON "posts" ("author_id");
"#;
    assert_eq!(folder.last(), expected);

    // Back again: columns of an index and of a foreign key.
    first::Db::add_migration(&folder.0, NewMigration::new("less").allow_data_loss()).unwrap();
    let script = folder.last();
    assert!(script.contains("DROP INDEX \"IX_blogs_code\";\n") && script.contains("ALTER TABLE \"blogs\" DROP COLUMN \"stars\";\n") && script.contains("DROP TABLE \"tags\";\n"), "{script}");
    assert!(script.contains("-- \"posts\" is created anew, to drop \"author_id\", which a constraint uses.\n"), "{script}");

    // Without a change it is empty, for SQL by hand, and its name comes after a clock that is ahead.
    folder.write("29990101000000_ahead", "SELECT 1;");
    let path = first::Db::add_migration(&folder.0, "data".to_owned()).unwrap();
    assert!(path.ends_with("29990101000001_data.sql"), "{path:?}");
    assert!(folder.last().starts_with("-- The model has not changed."));
    empty().migrate(&folder.migrations()).unwrap();
    assert!(refusal(first::Db::add_migration(&folder.0, "Data")).contains("has this name already"));
    for name in ["", "a b", "../a", "a.b"] {
        assert!(refusal(first::Db::add_migration(&folder.0, name)).contains("no name for a migration"), "{name}");
    }
}

/// The folder may not be there yet.
#[test]
fn the_first_migration_creates_the_folder() {
    let folder = Folder::new();
    let inner = folder.0.join("database").join("migrations");
    first::Db::add_migration(&inner, "create").unwrap();
    assert_eq!(read(&inner).len(), 1);
    assert!(first::Db::has_pending_model_changes(&[]).unwrap());
}

model! {
    titled { blog: Blog, }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, #[entity(index)] url: Option<String> }
}

model! {
    named { site: Site, }
    #[entity(table = "sites")]
    pub struct Site { id: i64, name: String, #[entity(index)] url: Option<String> }
}

#[derive(DbEnum, Clone, Copy)]
pub enum Kind {
    Draft = 1,
}

model! {
    typed { blog: Blog, }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, #[entity(index)] url: Option<String>, kind: Kind, slug: String }
}

model! {
    numbered { blog: Blog, }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: i32, #[entity(index)] url: Option<String> }
}

#[test]
fn nothing_is_guessed_that_could_lose_data() {
    let folder = Folder::new();
    titled::Db::add_migration(&folder.0, "create").unwrap();
    let source = empty();
    source.migrate(&folder.migrations()).unwrap();
    source.lock().execute_batch("INSERT INTO blogs (title, url) VALUES ('One', 'a'), ('Two', 'b')").unwrap();

    let reason = refusal(named::Db::add_migration(&folder.0, "rename"));
    assert!(reason.contains("the table `blogs` is not in the model. If it has a new name, use `.rename(\"blogs\", \"sites\")`."), "{reason}");
    assert!(reason.contains(".allow_data_loss()") && reason.contains("exclude_from_migrations(\"blogs\")"), "{reason}");
    let reason = refusal(named::Db::add_migration(&folder.0, NewMigration::new("rename").rename("blogs", "sites")));
    assert!(reason.contains("the column `sites.title` is not in the model. If it has a new name, use `.rename(\"sites.title\", \"name\")`."), "{reason}");
    assert_eq!(folder.migrations().len(), 1, "nothing was written");

    // The column may be named with either name of the table.
    for table in ["blogs", "sites"] {
        let copy = Folder::new();
        copy.write(folder.migrations()[0].id(), folder.migrations()[0].sql());
        named::Db::add_migration(&copy.0, NewMigration::new("rename").rename(format!("{table}.title"), "name").rename("blogs", "sites")).unwrap();
        let expected = "ALTER TABLE \"blogs\" RENAME TO \"sites\";\nALTER TABLE \"sites\" RENAME COLUMN \"title\" TO \"name\";\nDROP INDEX \"IX_blogs_url\";\nCREATE INDEX \"IX_sites_url\" ON \"sites\" (\"url\");\n";
        assert_eq!(copy.last(), expected);
        if table == "sites" {
            source.migrate(&copy.migrations()).unwrap();
            assert_eq!(names(&source.lock(), "SELECT name FROM sites ORDER BY id"), ["One", "Two"]);
        }
    }

    let reason = refusal(typed::Db::add_migration(&folder.0, "kind"));
    assert_eq!(reason, "a new required column has no value that fits every row: give the rows of `blogs` a value for `kind` with `.default_value(\"blogs.kind\", \"<sql>\")`.", "a number that no variant has would not be read");
    typed::Db::add_migration(&folder.0, NewMigration::new("kind").default_value("blogs.kind", "1").default_value("blogs.slug", "lower(title)")).unwrap();
    let source = empty();
    source.migrate(&folder.migrations()[..1]).unwrap();
    source.lock().execute_batch("INSERT INTO blogs (title, url) VALUES ('One', 'a')").unwrap();
    source.migrate(&folder.migrations()).unwrap();
    assert_eq!(names(&source.lock(), "SELECT kind || slug FROM blogs"), ["1one"]);

    let folder = Folder::new();
    titled::Db::add_migration(&folder.0, "create").unwrap();
    let reason = refusal(numbered::Db::add_migration(&folder.0, "number"));
    assert!(reason.contains("`blogs.title` changes from TEXT to INTEGER"), "{reason}");
    for (migration, message) in [
        (NewMigration::new("a").rename("blogs.name", "title"), "the migrations make no table or column `blogs.name`"),
        (NewMigration::new("a").rename("blogs.title", "names"), "the model has no column `blogs.names`"),
        (NewMigration::new("a").rename("blogs", "sites"), "the model has no table `sites`"),
        (NewMigration::new("a").default_value("blogs.title", "''"), "it is no column that is added or that becomes required"),
    ] {
        let reason = refusal(titled::Db::add_migration(&folder.0, migration));
        assert!(reason.contains(message), "{reason}");
    }
}

/// SQL written by hand counts like SQL that was generated, and what an entity cannot say is no change.
#[test]
fn migrations_by_hand_are_understood() {
    let by_hand = "\u{feff}create table Blogs (ID integer primary key, title varchar(50) not null, url text, created text default (datetime('now')) , unique (url));\n\
        create index IX_blogs_url on blogs(url); -- a comment\n\
        CREATE INDEX lower_title ON blogs (lower(title)); CREATE INDEX nocase ON blogs (title COLLATE NOCASE);\n\
        CREATE VIEW titles AS SELECT title FROM blogs; CREATE VIEW long_titles AS SELECT title FROM titles WHERE length(title) > 9;\n\
        CREATE TABLE log (text TEXT); CREATE TRIGGER keep AFTER DELETE ON blogs BEGIN INSERT INTO log VALUES (old.title); END;\n\
        CREATE TRIGGER of_log AFTER INSERT ON log BEGIN UPDATE blogs SET url = url; END;\n\
        CREATE VIRTUAL TABLE search USING fts5(title);";
    #[derive(Entity)]
    #[entity(table = "blogs")]
    #[allow(dead_code)]
    struct Blog {
        id: i64,
        title: String,
        #[entity(index)]
        url: Option<String>,
        created: Option<String>,
    }
    #[derive(DbContext)]
    #[db_context(exclude_from_migrations("log"))]
    #[allow(dead_code)]
    struct Db {
        blog: Table<Blog, Shared>,
    }
    let folder = Folder::new();
    folder.write("1_by_hand", by_hand);
    Db::add_migration(&folder.0, "simpler").unwrap();
    let script = folder.last();
    // The rebuild keeps the default, the indexes, the views and the triggers.
    for part in ["-- \"Blogs\" is created anew, to drop a unique constraint.", "\"created\" TEXT DEFAULT (datetime('now'))", "CREATE INDEX lower_title", "CREATE INDEX nocase", "DROP VIEW \"titles\";\nDROP VIEW \"long_titles\";\nDROP TRIGGER \"of_log\";", "CREATE TRIGGER keep", "CREATE TRIGGER of_log"] {
        assert!(script.contains(part), "{part}\n{script}");
    }
    assert!(!script.contains("DROP TRIGGER \"keep\"") && !script.contains("search"), "{script}");
    let source = empty();
    source.migrate(&folder.migrations()[..1]).unwrap();
    source.lock().execute_batch("INSERT INTO blogs (title) VALUES ('A long title')").unwrap();
    source.migrate(&folder.migrations()).unwrap();
    let connection = source.lock();
    assert_eq!(names(&connection, "SELECT title FROM long_titles"), ["A long title"]);
    connection.execute_batch("DELETE FROM blogs").unwrap();
    assert_eq!(names(&connection, "SELECT text FROM log"), ["A long title"]);
    drop(connection);
    assert!(!Db::has_pending_model_changes(&folder.migrations()).unwrap());
    assert_eq!(Db::excluded_from_migrations(), ["log"]);
}

/// A rebuild would lose what the model does not know of the table, so it is not written.
#[test]
fn a_rebuild_that_loses_a_constraint_is_refused() {
    for (column, part) in [
        ("url INTEGER CHECK (url <> 3)", "a `CHECK` constraint without a name"),
        ("url INTEGER COLLATE NOCASE", "a `COLLATE`"),

        ("url INTEGER REFERENCES blogs (id) ON UPDATE CASCADE", "an `ON UPDATE`"),
    ] {
        let folder = Folder::new();
        folder.write("1_create", &format!("CREATE TABLE blogs (id INTEGER PRIMARY KEY, title TEXT NOT NULL, {column}); CREATE INDEX IX_blogs_url ON blogs (url);"));
        let reason = refusal(titled::Db::add_migration(&folder.0, NewMigration::new("change").allow_data_loss()));
        assert!(reason.contains("SQLite needs `blogs` rebuilt") && reason.contains(part) && reason.contains("by hand"), "{reason}");
    }
    // An unnamed check that the model has too is no change, whatever quotes it has.
    let folder = Folder::new();
    folder.write("1_create", "CREATE TABLE authors (id INTEGER PRIMARY KEY, name TEXT NOT NULL CHECK (LENGTH(\"name\")  > 1)); CREATE TABLE log (id INTEGER PRIMARY KEY CHECK (id > 0))");
    #[derive(Entity)]
    #[entity(table = "authors", check("CK_name", "length(name) > 1"))]
    #[allow(dead_code)]
    struct Author {
        id: i64,
        name: String,
    }
    #[derive(DbContext)]
    #[db_context(exclude_from_migrations("log"))]
    #[allow(dead_code)]
    struct Authors {
        author: Table<Author, Shared>,
    }
    assert!(!Authors::has_pending_model_changes(&folder.migrations()).unwrap());
    // A column with such a name is none.
    let folder = Folder::new();
    folder.write("1_create", "CREATE TABLE blogs (id INTEGER PRIMARY KEY, title TEXT NOT NULL, url INTEGER, \"check\" TEXT);");
    titled::Db::add_migration(&folder.0, NewMigration::new("change").allow_data_loss()).unwrap();
}

#[test]
fn defaults_checks_and_computed_columns_are_migrated() {
    let folder = Folder::new();
    first::Db::add_migration(&folder.0, "create").unwrap();
    let source = empty();
    source.migrate(&folder.migrations()).unwrap();
    source.lock().execute_batch("INSERT INTO authors (name) VALUES ('Ann'); INSERT INTO blogs (title) VALUES ('One'); INSERT INTO posts (body, blog_id) VALUES ('text', 1)").unwrap();
    // The defaults are the values of the rows that exist, so none has to be given.
    fifth::Db::add_migration(&folder.0, "made").unwrap();
    source.migrate(&folder.migrations()).unwrap();
    assert_eq!(names(&source.lock(), "SELECT url || stars || rating || loud || (SELECT body || size FROM posts) FROM blogs"), ["none52.0One!text4"]);

    #[derive(Entity)]
    #[entity(table = "blogs")]
    #[allow(dead_code)]
    struct Blog {
        id: i64,
        title: String,
        #[entity(default = 5)]
        stars: i32,
        #[entity(computed = "title || stars")]
        label: String,
    }
    #[derive(DbContext)]
    #[allow(dead_code)]
    struct Db {
        blog: Table<Blog, Shared>,
    }
    let folder = Folder::new();
    folder.write("1_create", "CREATE TABLE blogs (id INTEGER PRIMARY KEY, title TEXT NOT NULL)");
    Db::add_migration(&folder.0, "simple").unwrap();
    assert_eq!(folder.last(), "ALTER TABLE \"blogs\" ADD \"stars\" INTEGER NOT NULL DEFAULT 5;\nALTER TABLE \"blogs\" ADD \"label\" TEXT NOT NULL AS (title || stars);\n");

    // Values that a calculation replaces are lost.
    let folder = Folder::new();
    folder.write("1_create", "CREATE TABLE blogs (id INTEGER PRIMARY KEY, title TEXT NOT NULL, stars INTEGER NOT NULL DEFAULT (5), label TEXT NOT NULL)");
    let reason = refusal(Db::add_migration(&folder.0, "computed"));
    assert_eq!(reason, "`blogs.label` becomes a computed column, which replaces its values. To delete them, use `.allow_data_loss()`.");
}

model! {
    read { bill: Bill, }
    #[entity(table = "bills")]
    pub struct Bill { id: i64, #[entity(index, check = "total >= 0")] total: i32, #[entity(index, computed = "total * 2")] doubled: i32 }
}

model! {
    read_by_its_new_name { bill: Bill, }
    #[entity(table = "bills")]
    pub struct Bill { id: i64, #[entity(index, check = "amount >= 0")] amount: i32, #[entity(index, computed = "amount * 2")] doubled: i32 }
}

#[test]
fn what_reads_a_column_follows_its_new_name() {
    let (folder, source) = (Folder::new(), empty());
    read::Db::add_migration(&folder.0, "create").unwrap();
    source.migrate(&folder.migrations()).unwrap();
    source.lock().execute_batch("INSERT INTO bills (total) VALUES (4)").unwrap();
    let start = schema_of(&source);
    read_by_its_new_name::Db::add_migration(&folder.0, NewMigration::new("rename").rename("bills.total", "amount")).unwrap();
    let all = folder.migrations();
    assert!(!read_by_its_new_name::Db::has_pending_model_changes(&all).unwrap());
    source.migrate(&all).unwrap();
    assert_eq!(names(&source.lock(), "SELECT amount || ' ' || doubled FROM bills"), ["4 8"]);
    source.migrate_to(&all, all[0].id()).unwrap();
    assert_eq!(schema_of(&source), start);
    assert_eq!(names(&source.lock(), "SELECT total || ' ' || doubled FROM bills"), ["4 8"]);
}

#[test]
fn sqlite_has_no_idempotent_script() {
    let error = first::Db::idempotent_migrations_script(&[Migration::new("1_a", "SELECT 1")], None, None).unwrap_err();
    assert!(error.to_string().contains("SQLite has no SQL that looks into the history"), "{error}");
}

/// What `cargo linqrs` starts: a program that answers the command in its environment. Without one, it is no test.
#[test]
fn answers_cargo_linqrs() {
    if let Ok(folder) = std::env::var("LINQRS_TEST_FOLDER") {
        let path = std::env::var("LINQRS_TEST_DATABASE").unwrap();
        first::Db::cargo_linqrs(&folder, || SharedConnection::open(&path).map(first::Db::new));
    }
}

/// `database update` runs each migration once by its id, however often and from however many programs it is called.
#[test]
fn database_update_can_run_again_and_again() {
    let (folder, data) = (Folder::new(), Folder::new());
    first::Db::add_migration(&folder.0, "create").unwrap();
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('once')");
    let start = |target: &[&str]| {
        let mut program = std::process::Command::new(std::env::current_exe().unwrap());
        program.args(["--exact", "answers_cargo_linqrs", "--nocapture"]).env("LINQRS_TEST_FOLDER", &folder.0).env("LINQRS_TEST_DATABASE", data.0.join("app.db")).env("LINQRS_COMMAND", [&["database", "update"], target].concat().join("\u{1f}"));
        program.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    };
    let answer = |program: std::process::Child| {
        let output = program.wait_with_output().unwrap();
        (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
    };
    let rows = || names(&rusqlite::Connection::open(data.0.join("app.db")).unwrap(), "SELECT name FROM authors ORDER BY id");

    // Several programs at once: together they apply each one once.
    let running: Vec<_> = (0..4).map(|_| start(&[])).collect();
    let answers: Vec<_> = running.into_iter().map(answer).collect();
    assert!(answers.iter().all(|(is_ok, _)| *is_ok), "{answers:#?}");
    assert_eq!(answers.iter().map(|(_, text)| text.matches("Applied ").count()).sum::<usize>(), 2, "{answers:#?}");
    for _ in 0..3 {
        let (is_ok, text) = answer(start(&[]));
        assert!(is_ok && text.contains("already up to date"), "{text}");
    }
    assert_eq!(rows(), ["once"]);

    // One with an earlier id comes later, and one that fails leaves nothing and runs once it is right.
    folder.write("30000101000000_merged", "INSERT INTO authors (name) VALUES ('merged')");
    folder.write("30000101000002_wrong", "CREATE TABLE half (id INTEGER); INSERT INTO nowhere (name) VALUES ('x')");
    for _ in 0..2 {
        let (is_ok, text) = answer(start(&[]));
        assert!(!is_ok && text.contains("`30000101000002_wrong` failed"), "{text}");
        assert_eq!(rows(), ["once", "merged"]);
    }
    folder.write("30000101000002_wrong", "CREATE TABLE half (id INTEGER)");
    assert!(answer(start(&[])).1.contains("Applied 30000101000002_wrong"));
    assert!(answer(start(&[])).1.contains("already up to date"));

    // One that was changed after it was applied stops everything, unless only its lines end in another way.
    folder.write("30000101000001_row", "\u{feff}INSERT INTO authors (name) VALUES ('once')\r\n");
    assert!(answer(start(&[])).1.contains("already up to date"));
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('changed')");
    let (is_ok, text) = answer(start(&[]));
    assert!(!is_ok && text.contains("the SQL of `30000101000001_row` was changed after it was applied"), "{text}");
    assert!(answer(start(&["--accept-changes"])).1.contains("Accepted the changes of 30000101000001_row"));
    assert!(answer(start(&[])).0);

    // A history from before there were checksums gets them, for both drivers.
    let old = || rusqlite::Connection::open(data.0.join("app.db")).unwrap().execute_batch("ALTER TABLE __linqrs_migrations DROP COLUMN checksum").unwrap();
    old();
    let running: Vec<_> = (0..4).map(|_| start(&[])).collect();
    assert!(running.into_iter().map(answer).all(|(is_ok, text)| is_ok && text.contains("already up to date")));
    let checksums = || names(&rusqlite::Connection::open(data.0.join("app.db")).unwrap(), "SELECT count(checksum) || '' FROM __linqrs_migrations");
    assert_eq!(checksums(), ["4"]);
    #[cfg(feature = "db-sqlite-async")]
    {
        old();
        let (path, all) = (data.0.join("app.db"), folder.migrations());
        let ran = tokio::runtime::Runtime::new().unwrap().block_on(async { SharedConnection::connect(&format!("sqlite:{}", path.display())).await?.migrate_async(&all).await });
        assert_eq!((ran.unwrap().len(), checksums()), (0, vec!["4".to_owned()]));
    }
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('changed again')");
    assert!(matches!(SharedConnection::open(data.0.join("app.db")).unwrap().migrate(&folder.migrations()), Err(QueryError::MigrationsChanged { ids }) if ids == ["30000101000001_row"]));
}

/// A key that a deleted row has had is not given again after a rebuild.
#[test]
fn a_rebuild_keeps_the_sequence_of_the_key() {
    let folder = Folder::new();
    first::Db::add_migration(&folder.0, "create").unwrap();
    let source = empty();
    source.migrate(&folder.migrations()).unwrap();
    source.lock().execute_batch("INSERT INTO blogs (title) VALUES ('a'), ('b'), ('c'); INSERT INTO posts (body, blog_id) VALUES ('p', 1), ('q', 3); DELETE FROM blogs WHERE id = 3; DELETE FROM posts;").unwrap();
    third::Db::add_migration(&folder.0, NewMigration::new("change").default_value("blogs.url", "''").default_value("blogs.owner_id", "1")).unwrap();
    source.lock().execute_batch("INSERT INTO authors VALUES (1, 'Ann')").unwrap();
    source.migrate(&folder.migrations()).unwrap();
    let connection = source.lock();
    connection.execute_batch("INSERT INTO blogs (title, url, owner_id) VALUES ('d', '', 1); INSERT INTO posts (blog_id) VALUES (1)").unwrap();
    assert_eq!(names(&connection, "SELECT group_concat(id) FROM blogs UNION ALL SELECT CAST(id AS TEXT) FROM posts"), ["1,2,4", "3"], "also of a table without rows");
}

#[test]
fn a_migration_that_fails_is_named() {
    let error = first::Db::has_pending_model_changes(&[Migration::new("1_wrong", "CREATE TABL x (y)")]).unwrap_err();
    assert!(matches!(&error, QueryError::Migration { id, .. } if id == "1_wrong"), "{error}");
}

model! {
    loose { node: Node, }
    #[entity(table = "nodes")]
    pub struct Node { id: i64, name: Option<String>, #[entity(foreign_key = Node, on_delete = Cascade)] parent_id: Option<i64> }
}

model! {
    strict { node: Node, }
    #[entity(table = "nodes")]
    pub struct Node { id: i64, name: String, #[entity(foreign_key = Node, on_delete = Cascade)] parent_id: Option<i64> }
}

/// The foreign key of the new table refers to the new table, and its rows are not deleted with the old one.
#[test]
fn a_table_that_refers_to_itself_is_rebuilt() {
    let folder = Folder::new();
    loose::Db::add_migration(&folder.0, "create").unwrap();
    let source = empty();
    source.migrate(&folder.migrations()).unwrap();
    source.lock().execute_batch("INSERT INTO nodes (name, parent_id) VALUES ('root', NULL), (NULL, 1), ('leaf', 2)").unwrap();
    let reason = refusal(strict::Db::add_migration(&folder.0, "strict"));
    assert!(reason.starts_with("a column that is NULL in some rows becomes required: give the rows of `nodes` a value for `name`"), "{reason}");
    strict::Db::add_migration(&folder.0, NewMigration::new("strict").default_value("nodes.name", "'node ' || id")).unwrap();
    source.migrate(&folder.migrations()).unwrap();
    let connection = source.lock();
    assert_eq!(names(&connection, "SELECT name || ' ' || IFNULL(parent_id, 0) FROM nodes ORDER BY id"), ["root 0", "node 2 1", "leaf 2"]);
    assert_eq!(names(&connection, "SELECT \"table\" FROM pragma_foreign_key_list('nodes')"), ["nodes"]);
    connection.execute_batch("DELETE FROM nodes WHERE id = 1").unwrap();
    assert!(names(&connection, "SELECT name FROM nodes").is_empty(), "the key still cascades");
}

/// The script does what the migrations do, also with a table that is created anew.
#[test]
fn a_script_applies_and_records_the_migrations() {
    let folder = Folder::new();
    add_all::<first::Db>(&folder);
    add_all::<third::Db>(&folder);
    let all = folder.migrations();
    assert!(all[1].sql().starts_with("PRAGMA foreign_keys = OFF;"));
    let (source, other) = (empty(), empty());
    source.migrate(&all[..1]).unwrap();
    let rows = "INSERT INTO blogs (title) VALUES ('one'); INSERT INTO posts (body, blog_id) VALUES ('x', 1); INSERT INTO authors (name) VALUES ('Ann')";
    source.lock().execute_batch(rows).unwrap();
    source.lock().execute_batch(&third::Db::migrations_script(&all, Some(all[0].id()), None).unwrap()).unwrap();
    assert_eq!(source.applied_migrations().unwrap(), [all[0].id(), all[1].id()]);
    assert_eq!(names(&source.lock(), "SELECT body FROM posts"), ["x"]);
    other.lock().execute_batch(&third::Db::migrations_script(&all, None, None).unwrap()).unwrap();
    assert!(other.migrate(&all).unwrap().is_empty());
    let schema = |shared: &Shared| names(&shared.lock(), "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name <> '__linqrs_migrations' ORDER BY name");
    assert_eq!(schema(&source), schema(&other));
}

mod views {
    use super::*;
    use linqrs::query;

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "writers")]
    struct Writer {
        id: i64,
        name: String,
    }

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "books")]
    struct Book {
        id: i64,
        #[entity(foreign_key = Writer)]
        writer_id: i64,
        pages: i32,
    }

    /// A view without a key, whose rows lead to a table.
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(view = "writer_pages")]
    struct WriterPages {
        #[entity(foreign_key = Writer)]
        writer_id: i64,
        #[entity(auto_include)]
        writer: Writer,
        pages: i64,
    }

    #[derive(DbContext)]
    struct Library {
        writer: Table<Writer, Shared>,
        book: Table<Book, Shared>,
        pages: Table<WriterPages, Shared>,
    }

    #[test]
    fn a_view_is_read_and_not_created() {
        let folder = Folder::new();
        Library::add_migration(&folder.0, "create").unwrap();
        assert!(!folder.last().contains("writer_pages"));
        folder.write("30000101000000_view", "CREATE VIEW writer_pages AS SELECT writer_id, SUM(pages) AS pages FROM books GROUP BY writer_id;");
        assert!(!Library::has_pending_model_changes(&folder.migrations()).unwrap());
        let db = Library::new(empty());
        db.migrate(&folder.migrations()).unwrap();
        let writer = db.writer.add(&Writer { id: 0, name: "Ann".into() }).temporary_key();
        for pages in [100, 50] {
            db.book.add(&Book { id: 0, writer_id: writer, pages });
        }
        db.save_changes().unwrap();
        let read = query!(db.pages.where_(|p| p.pages > 100 && p.writer.name == "Ann").include(|p| p.writer)).to_list().unwrap();
        assert_eq!(read, [WriterPages { writer_id: 1, writer: Writer { id: 1, name: "Ann".into() }, pages: 150 }]);
        let created = Library::new(empty());
        created.ensure_created().unwrap();
        assert_eq!(names(&created.source().lock(), "SELECT name FROM sqlite_master WHERE name NOT LIKE 'sqlite%' ORDER BY name"), ["IX_books_writer_id", "books", "writers"]);
    }
}

model! {
    plain { country: Country, city: City, }
    #[entity(table = "alternate_countries")]
    pub struct Country { id: i64, code: String, part: i32 }
    #[entity(table = "alternate_cities")]
    pub struct City { id: i64, country_code: String, part: i32 }
}

model! {
    by_code { country: Country, city: City, }
    #[entity(table = "alternate_countries")]
    pub struct Country { id: i64, #[entity(unique)] code: String, part: i32 }
    #[entity(table = "alternate_cities")]
    pub struct City { id: i64, #[entity(foreign_key = Country, principal_key = code)] country_code: String, part: i32 }
}

// The foreign key stays, and the unique index is another one.
model! {
    renewed { country: Country, city: City, }
    #[entity(table = "alternate_countries", unique(descending(code), name = "by_code"))]
    pub struct Country { id: i64, code: String, part: i32 }
    #[entity(table = "alternate_cities")]
    pub struct City { id: i64, #[entity(foreign_key = Country, principal_key = code)] country_code: String, part: i32 }
}

model! {
    by_both { country: Country, city: City, }
    #[entity(table = "alternate_countries", unique(code, part))]
    pub struct Country { id: i64, code: String, part: i32 }
    #[entity(table = "alternate_cities", foreign_key(country_code, part, references = Country, principal_key(code, part), on_delete = Restrict))]
    pub struct City { id: i64, country_code: String, part: i32 }
}

/// Foreign keys to unique columns come after their unique index, and go before it, with the rows in the tables.
#[test]
fn foreign_keys_to_unique_columns_are_migrated() {
    let conn = empty();
    let folder = Folder::new();
    let context = plain::Db::new(conn.clone());
    plain::Db::add_migration(&folder.0, "create").unwrap();
    context.migrate(&folder.migrations()).unwrap();
    conn.execute_sql(linqrs::query::RawSql::trusted("INSERT INTO alternate_countries (code, part) VALUES ('vn', 1), ('fr', 2)")).unwrap();
    conn.execute_sql(linqrs::query::RawSql::trusted("INSERT INTO alternate_cities (country_code, part) VALUES ('vn', 1), ('fr', 2)")).unwrap();
    let wrong = "INSERT INTO alternate_cities (country_code, part) VALUES ('??', 1)";
    let steps: [fn(&Path); 5] = [
        |folder| drop(by_code::Db::add_migration(folder, "a").unwrap()),
        |folder| drop(renewed::Db::add_migration(folder, "b").unwrap()),
        |folder| drop(by_both::Db::add_migration(folder, "c").unwrap()),
        |folder| drop(by_code::Db::add_migration(folder, "d").unwrap()),
        |folder| drop(plain::Db::add_migration(folder, "e").unwrap()),
    ];
    for (position, step) in steps.iter().enumerate() {
        step(&folder.0);
        let all = folder.migrations();
        context.migrate(&all).unwrap_or_else(|error| panic!("{error}: {}", folder.last()));
        assert_eq!(conn.execute_sql(linqrs::query::RawSql::trusted(wrong)).is_err(), position < 4, "{}", folder.last());
        // Back, and there again.
        if position < 4 {
            context.migrate_to(&all, all[position].id()).unwrap_or_else(|error| panic!("{error}: {:?}", all[position + 1].id()));
            context.migrate(&all).unwrap();
        }
    }
    assert!(!plain::Db::has_pending_model_changes(&folder.migrations()).unwrap());
}
