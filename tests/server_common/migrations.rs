// Generated migrations on a server. A test file for one includes it after it has said what `connect`, `catalog` and
// `defaults` are.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use linqrs::query;
use linqrs::query::{DbContext, DbEnum, Entity, Migration, NewMigration, QueryError, RawSql, SharedConnection, Table};
use linqrs::sql;

type Shared = SharedConnection<Conn>;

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

/// Adds the migration to the model `C`, with the values and the consent that it asks for.
fn add_all<C: DbContext>(folder: &Folder) {
    let mut migration = NewMigration::new(format!("change_{}", folder.migrations().len())).allow_data_loss();
    let mut values = vec![
        ("blogs.url", "'none'"),
        ("blogs.owner_id", "(SELECT min(id) FROM authors)"),
        ("posts.blog_id", "(SELECT min(id) FROM blogs)"),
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

async fn texts(conn: &Shared, sql: String) -> Vec<String> {
    conn.sql_query::<Option<String>>(RawSql::trusted(sql)).to_list_async().await.unwrap().into_iter().map(Option::unwrap_or_default).collect()
}

const TABLES: [&str; 4] = ["authors", "blogs", "posts", "tags"];

async fn columns(conn: &Shared) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    for table in TABLES {
        found.push((table.to_owned(), texts(conn, COLUMNS.replace("{table}", table)).await));
    }
    found
}

/// The rows of `tables` as texts.
async fn content(conn: &Shared, tables: &[(String, Vec<String>)]) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    for (table, columns) in tables {
        let fields: Vec<String> = columns.iter().map(|column| format!("COALESCE(CAST({column} AS {TEXT}), 'none')")).collect();
        let mut rows = texts(conn, format!("SELECT CONCAT({}, '') FROM {table}", fields.join(", ' | ', "))).await;
        rows.sort();
        found.push(rows);
    }
    found
}

/// Deletes every row.
async fn clear(conn: &Shared) {
    for table in ["tags", "posts", "blogs", "authors"] {
        let _ = conn.execute_sql_async(RawSql::trusted(format!("DELETE FROM {table}"))).await;
    }
}

/// Goes from the model `A` to `B` in a database with rows.
async fn change<A: DbContext<Source = Shared>, B: DbContext<Source = Shared>>(source: &Shared, target: &Shared, create: fn(Shared) -> A, name: &str) {
    let folder = Folder::new();
    let context = create(source.clone());
    context.ensure_deleted_async().await.unwrap();
    add_all::<A>(&folder);
    assert!(!A::has_pending_model_changes(&folder.migrations()).unwrap(), "{name}");
    context.migrate_async(&folder.migrations()).await.unwrap();
    let before = columns(source).await;
    for (table, columns) in &before {
        for row in 1..=3 {
            let value = |column: &String| match column.as_str() {
                "blog_id" | "owner_id" | "author_id" => "1".to_owned(),
                "id" | "post_id" | "stars" => row.to_string(),
                "size" => "7".to_owned(),
                "rating" => "0.5".to_owned(),
                other => format!("'{other} {row}'"),
            };
            if !columns.is_empty() {
                let values: Vec<String> = columns.iter().map(value).collect();
                source.execute_sql_async(RawSql::trusted(INSERT.replace("{table}", table).replace("{columns}", &columns.join(", ")).replace("{values}", &values.join(", ")))).await.unwrap_or_else(|error| panic!("{name}: {error}"));
            }
        }
    }

    add_all::<B>(&folder);
    assert!(!B::has_pending_model_changes(&folder.migrations()).unwrap(), "{name}");
    let probe = Folder::new();
    add_all::<B>(&probe);
    let other = create(target.clone());
    other.ensure_deleted_async().await.unwrap();
    other.migrate_async(&probe.migrations()).await.unwrap();
    let after = columns(target).await;
    let shared: Vec<(String, Vec<String>)> =
        before.iter().zip(&after).map(|((table, old), (_, new))| (table.clone(), old.iter().filter(|column| new.contains(column)).cloned().collect())).filter(|(_, columns): &(_, Vec<String>)| !columns.is_empty()).collect();
    let expected = content(source, &shared).await;
    let start = catalog(source).await;
    context.migrate_async(&folder.migrations()).await.unwrap_or_else(|error| panic!("{name}: {error}\n{}", folder.last()));
    assert_eq!(content(source, &shared).await, expected, "{name}\n{}", folder.last());
    assert_eq!(catalog(source).await, catalog(target).await, "{name}\n{}", folder.last());
    // A default that is for the rows that existed may stay.
    let kept = defaults(source).await;
    assert!(defaults(target).await.iter().all(|default| kept.contains(default)), "{name}\n{}", folder.last());

    // The tables that `ensure_created` makes are the same.
    other.ensure_deleted_async().await.unwrap();
    B::ensure_on(target).await;
    let without_history = |all: Vec<String>| all.into_iter().filter(|line| !line.contains("__linqrs_migrations")).collect::<Vec<_>>();
    assert_eq!(without_history(catalog(target).await), without_history(catalog(source).await), "{name}");

    // The way back, and forward again.
    let all = folder.migrations();
    let first = all[0].id();
    let mut back = context.migrate_to_async(&all, first).await;
    if let Err(error) = &back {
        // A required foreign key that comes back finds no row to refer to.
        assert!(error.to_string().to_lowercase().contains("foreign key"), "{name}: {error}\n{}", all[1].down().unwrap());
        if !KEEPS_TABLES {
            // The statements before the error have changed the tables.
            context.ensure_deleted_async().await.unwrap();
            context.migrate_async(&all).await.unwrap();
        }
        clear(source).await;
        back = context.migrate_to_async(&all, first).await;
    } else {
        assert_eq!(content(source, &shared).await, expected, "{name}\n{}", all[1].down().unwrap());
    }
    assert_eq!(back.unwrap_or_else(|error| panic!("{name}: {error}\n{}", all[1].down().unwrap())), [all[1].id()], "{name}");
    assert_eq!(catalog(source).await, start, "{name}\n{}", all[1].down().unwrap());
    clear(source).await;
    assert_eq!(context.migrate_to_async(&all, all[1].id()).await.unwrap(), [all[1].id()], "{name}");
    assert_eq!(without_history(catalog(source).await), without_history(catalog(target).await), "{name}");
    assert_eq!(context.migrate_to_async(&all, "0").await.unwrap(), [all[1].id(), first], "{name}");
    assert!(catalog(source).await.iter().all(|line| line.contains("__linqrs_migrations")), "{name}");
}

/// Creates the tables of a context that is only known by its type.
trait EnsureOn: DbContext {
    async fn ensure_on(conn: &Shared);
}

impl<C: DbContext> EnsureOn for C {
    async fn ensure_on(conn: &Shared) {
        linqrs::query::AsyncExecutor::create_tables(conn, C::tables()).await.unwrap();
    }
}

/// From every version to every other one, with the rows of the columns that both have.
#[tokio::test]
async fn every_model_becomes_every_other_one_with_its_rows() {
    let (Some(source), Some(target)) = (connect("change_source").await, connect("change_target").await) else {
        return;
    };
    macro_rules! pairs {
        ($($from:ident => $($to:ident)+;)+) => { $($(change::<$from::Db, $to::Db>(&source, &target, $from::Db::new, concat!(stringify!($from), " to ", stringify!($to))).await;)+)+ };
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

#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
enum Kind {
    Draft,
    Done,
}

model! {
    before { site: Site, page: Page, }
    #[entity(table = "sites")]
    pub struct Site { id: i64, title: String, #[entity(unique)] code: Option<String> }
    #[entity(table = "pages")]
    pub struct Page { id: i32, #[entity(foreign_key = Site)] site_id: i64, #[entity(index)] text: String, note: Option<i32>, #[entity(computed = "site_id + 5")] next: i64 }
}

model! {
    after { place: Place, page: Page, }
    #[entity(table = "places")]
    pub struct Place { pub id: i64, pub name: String, #[entity(unique)] pub code: Option<String> }
    #[entity(table = "pages")]
    pub struct Page { pub id: i64, #[entity(foreign_key = Place)] pub site_id: i64, #[entity(index)] pub body: String, pub kind: Kind, #[entity(default = "none")] pub note: String, pub next: i64 }
}

#[tokio::test]
async fn names_and_types_change_with_what_is_there() {
    let (Some(source), Some(target)) = (connect("rename_source").await, connect("rename_target").await) else {
        return;
    };
    let folder = Folder::new();
    let context = before::Db::new(source.clone());
    context.ensure_deleted_async().await.unwrap();
    before::Db::add_migration(&folder.0, "create").unwrap();
    context.migrate_async(&folder.migrations()).await.unwrap();
    context.execute_sql_async(sql!("INSERT INTO sites (title, code) VALUES ('one', 'a')")).await.unwrap();
    context.execute_sql_async(sql!("INSERT INTO pages (site_id, text) VALUES (1, 'x')")).await.unwrap();

    let refused = refusal(after::Db::add_migration(&folder.0, "rename"));
    assert!(refused.contains("the table `sites` is not in the model. If it has a new name, use `.rename(\"sites\", \"places\")`"), "{refused}");
    let wishes = NewMigration::new("rename").rename("sites", "places").rename("sites.title", "name").rename("pages.text", "body");
    let refused = refusal(after::Db::add_migration(&folder.0, wishes.clone()));
    assert!(refused.contains("give the rows of `pages` a value for `kind`"), "{refused}");
    assert!(refusal(after::Db::add_migration(&folder.0, wishes.clone().default_value("pages.kind", "1").rename("pages.none", "more"))).contains("no table or column `pages.none`"));
    after::Db::add_migration(&folder.0, wishes.default_value("pages.kind", "1")).unwrap();
    let context = after::Db::new(source.clone());
    context.migrate_async(&folder.migrations()).await.unwrap_or_else(|error| panic!("{error}\n{}", folder.last()));
    // The key counts on in the renamed table.
    context.page.add(&after::Page { id: 0, site_id: 1, body: "y".into(), kind: Kind::Draft, note: "n".into(), next: 1 });
    context.place.add(&after::Place { id: 0, name: "two".into(), code: None });
    context.save_changes_async().await.unwrap();
    assert_eq!(query!(context.page.order_by(|p| p.id).select(|p| (p.id, p.body, p.kind, p.note, p.next))).to_list_async().await.unwrap(), [(1, "x".into(), Kind::Done, "none".into(), 6), (2, "y".into(), Kind::Draft, "n".into(), 1)]);
    assert_eq!(query!(context.place.order_by(|p| p.id).select(|p| p.name)).to_list_async().await.unwrap(), ["one", "two"]);

    let other = after::Db::new(target.clone());
    other.ensure_deleted_async().await.unwrap();
    other.ensure_created_async().await.unwrap();
    let without_history = |all: Vec<String>| all.into_iter().filter(|line| !line.contains("__linqrs_migrations")).collect::<Vec<_>>();
    assert_eq!(without_history(catalog(&source).await), without_history(catalog(&target).await), "{}", folder.last());

    // Names, types and values come back too.
    let all = folder.migrations();
    // A text that is no number would not become one.
    source.execute_sql_async(RawSql::trusted("UPDATE pages SET note = '7'")).await.unwrap();
    context.migrate_to_async(&all, "CREATE").await.unwrap_or_else(|error| panic!("{error}\n{}", all[1].down().unwrap()));
    let old = before::Db::new(source.clone());
    assert_eq!(texts(&source, "SELECT title FROM sites ORDER BY id".into()).await, ["one", "two"]);
    assert_eq!(texts(&source, "SELECT CONCAT(id, text, next) FROM pages ORDER BY id".into()).await, ["1x6", "2y6"]);
    assert!(old.ensure_created_async().await.is_ok_and(|created| !created));
    context.migrate_async(&all).await.unwrap();

    // Nothing is left, and an empty migration is for SQL by hand.
    assert!(!after::Db::has_pending_model_changes(&folder.migrations()).unwrap());
    after::Db::add_migration(&folder.0, "data").unwrap();
    assert!(folder.last().starts_with("-- The model has not changed."));
    context.migrate_async(&folder.migrations()).await.unwrap();
}

model! {
    read { bill: Bill, }
    #[entity(table = "bills", check("CK_pair", "doubled >= total"))]
    pub struct Bill { pub id: i64, #[entity(index, check = "total >= 0")] pub total: i32, #[entity(index, computed = "total * 2", stored)] pub doubled: i32, #[entity(check = "note <> 'x'")] pub note: String, pub base: i32, #[entity(index, check = "later > 0", computed = "base + 1", stored)] pub later: i32 }
}

model! {
    read_by_its_new_name { bill: Bill, }
    #[entity(table = "bills", check("CK_pair", "doubled >= amount"))]
    pub struct Bill { pub id: i64, #[entity(index, check = "amount >= 0")] pub amount: i64, #[entity(index, computed = "amount * 2", stored)] pub doubled: i64, #[entity(check = "note <> 'x'")] pub note: String, pub base: i32, #[entity(index, check = "later > 0", computed = "base + 2", stored)] pub later: i32 }
}

/// A column gets another name and type although checks, a computed column and indexes have it, and the way back too.
#[tokio::test]
async fn what_reads_a_column_follows_its_new_name() {
    let (Some(source), Some(target)) = (connect("readers_source").await, connect("readers_target").await) else {
        return;
    };
    let folder = Folder::new();
    let old = read::Db::new(source.clone());
    old.ensure_deleted_async().await.unwrap();
    read::Db::add_migration(&folder.0, "create").unwrap();
    old.migrate_async(&folder.migrations()).await.unwrap();
    old.bill.add(&read::Bill { id: 0, total: 4, doubled: 0, note: "n".into(), base: 1, later: 0 });
    old.save_changes_async().await.unwrap();
    let start = catalog(&source).await;

    read_by_its_new_name::Db::add_migration(&folder.0, NewMigration::new("rename").rename("bills.total", "amount")).unwrap();
    let all = folder.migrations();
    assert!(!read_by_its_new_name::Db::has_pending_model_changes(&all).unwrap() && !all[1].sql().contains("CK_bills_note"), "{}", all[1].sql());
    let (new, other) = (read_by_its_new_name::Db::new(source.clone()), read_by_its_new_name::Db::new(target.clone()));
    new.migrate_async(&all).await.unwrap_or_else(|error| panic!("{error}\n{}", all[1].sql()));
    assert_eq!(query!(new.bill.select(|b| (b.amount, b.doubled, b.later))).to_list_async().await.unwrap(), [(4, 8, 3)]);
    other.ensure_deleted_async().await.unwrap();
    other.ensure_created_async().await.unwrap();
    let without_history = |all: Vec<String>| all.into_iter().filter(|line| !line.contains("__linqrs_migrations")).collect::<Vec<_>>();
    assert_eq!(without_history(catalog(&source).await), without_history(catalog(&target).await), "{}", all[1].sql());

    new.migrate_to_async(&all, all[0].id()).await.unwrap_or_else(|error| panic!("{error}\n{}", all[1].down().unwrap()));
    assert_eq!(catalog(&source).await, start, "{}", all[1].down().unwrap());
    assert_eq!(query!(old.bill.select(|b| (b.total, b.doubled, b.later))).to_list_async().await.unwrap(), [(4, 8, 2)]);
}

/// What `cargo linqrs` starts: a program that answers the command in its environment. Without one, it is no test.
#[tokio::test]
async fn answers_cargo_linqrs() {
    if let Ok(folder) = std::env::var("LINQRS_TEST_FOLDER") {
        first::Db::cargo_linqrs_async(folder, async || Ok::<_, QueryError>(first::Db::new(connect("update").await.unwrap()))).await;
    }
}

/// Starts such a program for a command.
fn command(folder: &Folder, command: &[&str]) -> std::process::Child {
    let mut program = std::process::Command::new(std::env::current_exe().unwrap());
    program.args(["--exact", "answers_cargo_linqrs", "--nocapture"]).env("LINQRS_TEST_FOLDER", &folder.0).env("LINQRS_COMMAND", command.join("\u{1f}"));
    program.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
}

/// What it said, and whether it came to its end.
fn answer(program: std::process::Child) -> (bool, String) {
    let output = program.wait_with_output().unwrap();
    (output.status.success(), String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr))
}

/// `database update` runs each migration once by its id, however often and from however many programs it is called.
#[tokio::test]
async fn database_update_can_run_again_and_again() {
    let Some(conn) = connect("update").await else {
        return;
    };
    const UP_TO_DATE: &str = "The database is already up to date.";
    let folder = Folder::new();
    let context = first::Db::new(conn.clone());
    context.ensure_deleted_async().await.unwrap();
    first::Db::add_migration(&folder.0, "create").unwrap();
    // It would leave a second row if it ran twice.
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('once')");
    let update = |target: &[&str]| answer(command(&folder, &[&["database", "update"], target].concat()));
    let rows = async || texts(&conn, "SELECT name FROM authors ORDER BY id".into()).await;

    // Several programs at once: together they apply each one once.
    let running: Vec<_> = (0..4).map(|_| command(&folder, &["database", "update"])).collect();
    let answers: Vec<_> = running.into_iter().map(answer).collect();
    assert!(answers.iter().all(|(is_ok, _)| *is_ok), "{answers:#?}");
    assert_eq!(answers.iter().map(|(_, text)| text.matches("Applied ").count()).sum::<usize>(), 2, "{answers:#?}");
    for _ in 0..3 {
        let (is_ok, text) = update(&[]);
        assert!(is_ok && text.contains(UP_TO_DATE), "{text}");
    }
    assert_eq!(rows().await, ["once"]);

    // One from another branch comes later and has an earlier id: only that one runs.
    folder.write("30000101000000_merged", "INSERT INTO authors (name) VALUES ('merged')");
    let (is_ok, text) = update(&[]);
    assert!(is_ok && text.contains("Applied 30000101000000_merged") && !text.contains("_row"), "{text}");

    // One that fails is no part of the history, and runs once it is right.
    folder.write("30000101000002_wrong", "INSERT INTO authors (name) VALUES ('lost'); INSERT INTO nowhere (name) VALUES ('x')");
    for _ in 0..2 {
        let (is_ok, text) = update(&[]);
        assert!(!is_ok && text.contains("`30000101000002_wrong` failed"), "{text}");
        assert_eq!(rows().await, ["once", "merged"]);
    }
    folder.write("30000101000002_wrong", "INSERT INTO authors (name) VALUES ('right')");
    assert!(update(&[]).1.contains("Applied 30000101000002_wrong"));
    assert!(update(&[]).1.contains(UP_TO_DATE));
    assert_eq!(rows().await, ["once", "merged", "right"]);

    // To one of them, back and forward, also twice.
    for (id, row) in [("30000101000000_merged", "merged"), ("30000101000001_row", "once"), ("30000101000002_wrong", "right")] {
        folder.write(&format!("{id}.down"), &format!("DELETE FROM authors WHERE name = '{row}'"));
    }
    assert!(update(&["merged"]).1.contains("Took back 30000101000001_row"));
    assert!(update(&["merged"]).1.contains(UP_TO_DATE));
    assert_eq!(rows().await, ["merged"]);
    assert_eq!(update(&[]).1.matches("Applied ").count(), 2);
    assert!(update(&[]).1.contains(UP_TO_DATE));
    assert_eq!(rows().await, ["merged", "once", "right"]);
    assert_eq!(context.applied_migrations_async().await.unwrap().len(), 4);

    // One that was changed after it was applied stops everything, unless only its lines end in another way.
    let was = std::fs::read_to_string(folder.0.join("30000101000001_row.sql")).unwrap();
    folder.write("30000101000001_row", &format!("\u{feff}{was}\r\n"));
    assert!(update(&[]).1.contains(UP_TO_DATE));
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('changed')");
    folder.write("30000101000003_new", "INSERT INTO authors (name) VALUES ('new')");
    for target in [&[][..], &["new"], &["row"]] {
        let (is_ok, text) = update(target);
        assert!(!is_ok && text.contains("the SQL of `30000101000001_row` was changed after it was applied"), "{text}");
    }
    assert_eq!(rows().await, ["merged", "once", "right"]);
    let (is_ok, text) = update(&["--accept-changes"]);
    assert!(is_ok && text.contains("Accepted the changes of 30000101000001_row\nApplied 30000101000003_new"), "{text}");
    assert_eq!(rows().await, ["merged", "once", "right", "new"]);
    assert!(update(&["--accept-changes"]).1.contains(UP_TO_DATE));

    // It can also be taken back and applied anew.
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('anew')");
    folder.write("30000101000001_row.down", "DELETE FROM authors WHERE name = 'once'");
    folder.write("30000101000003_new.down", "DELETE FROM authors WHERE name = 'new'");
    assert!(update(&["merged"]).0 && update(&[]).0);
    assert_eq!(rows().await, ["merged", "anew", "right", "new"]);

    // A history from before there were checksums gets them, also from several programs at once, and is safe from then on.
    context.execute_sql_async(RawSql::trusted("ALTER TABLE __linqrs_migrations DROP COLUMN checksum")).await.unwrap();
    assert_eq!(context.applied_migrations_async().await.unwrap().len(), 5);
    let running: Vec<_> = (0..4).map(|_| command(&folder, &["database", "update"])).collect();
    let answers: Vec<_> = running.into_iter().map(answer).collect();
    assert!(answers.iter().all(|(is_ok, text)| *is_ok && text.contains(UP_TO_DATE)), "{answers:#?}");
    folder.write("30000101000001_row", "INSERT INTO authors (name) VALUES ('changed again')");
    assert!(!update(&[]).0);

    // The script records them too.
    folder.write("30000101000004_scripted", "INSERT INTO authors (name) VALUES ('scripted')");
    context.accept_changed_migrations_async(&folder.migrations()).await.unwrap();
    let script = first::Db::migrations_script(&folder.migrations(), Some("new"), None).unwrap();
    context.execute_sql_async(RawSql::trusted(script)).await.unwrap();
    assert!(update(&[]).1.contains(UP_TO_DATE));
    folder.write("30000101000004_scripted", "INSERT INTO authors (name) VALUES ('other')");
    assert!(!update(&[]).0);
}

/// The script that looks into the history can run again, and on a database that has some of the migrations.
#[tokio::test]
async fn an_idempotent_script_runs_what_is_not_there() {
    let Some(conn) = connect("idempotent").await else {
        return;
    };
    let folder = Folder::new();
    let context = first::Db::new(conn.clone());
    context.ensure_deleted_async().await.unwrap();
    first::Db::add_migration(&folder.0, "create").unwrap();
    folder.write("30000101000001_đầu", "-- https://example.org $sql$ $linqrs$ //\nINSERT INTO authors (name) VALUES ('it''s; ok');\nINSERT INTO authors (name) SELECT 'two' FROM authors");
    folder.write("30000101000001_đầu.down", "DELETE FROM authors");
    // It reads a table that it has created itself.
    folder.write("30000101000002_table", "CREATE TABLE extra (id INT NOT NULL);\nINSERT INTO extra (id) VALUES (7) -- without a semicolon");
    folder.write("30000101000002_table.down", "DROP TABLE extra;");
    folder.write("30000101000003_empty", "-- Nothing yet.\n");
    let all = folder.migrations();
    // The client of MySQL knows `DELIMITER`, and not the server.
    let run = async |script: String| {
        let plain: Vec<String> = script.lines().filter(|line| !line.starts_with("DELIMITER")).map(|line| if line.starts_with("END//") { "END;".to_owned() } else { line.to_owned() }).collect();
        conn.execute_sql_async(RawSql::trusted(plain.join("\n"))).await
    };
    let script = |all: &[Migration], from, to| first::Db::idempotent_migrations_script(all, from, to).unwrap();
    let names = async || texts(&conn, "SELECT name FROM authors ORDER BY id".into()).await;

    context.migrate_async(&all[..1]).await.unwrap();
    for _ in 0..3 {
        run(script(&all, None, None)).await.unwrap_or_else(|error| panic!("{error}\n{}", script(&all, None, None)));
        assert_eq!(names().await, ["it's; ok", "two"]);
        assert_eq!(context.applied_migrations_async().await.unwrap(), all.iter().map(|migration| migration.id()).collect::<Vec<_>>());
    }
    assert!(context.migrate_async(&all).await.unwrap().is_empty(), "the checksums are those of the files");

    // One that fails is taken back and not recorded.
    folder.write("30000101000004_wrong", "INSERT INTO authors (name) VALUES ('lost');\nINSERT INTO nowhere (id) VALUES (1)");
    assert!(run(script(&folder.migrations(), None, None)).await.is_err());
    assert_eq!((names().await.len(), context.applied_migrations_async().await.unwrap().len()), (2, 4));

    // The way back, twice, and there again on an empty database.
    for name in ["empty", "wrong"] {
        let id = if name == "empty" { all[3].id() } else { "30000101000004_wrong" };
        folder.write(&format!("{id}.down"), "");
    }
    let every = folder.migrations();
    for _ in 0..2 {
        run(script(&every, Some("wrong"), Some("create"))).await.unwrap();
        assert_eq!((names().await.len(), context.applied_migrations_async().await.unwrap().len()), (0, 1));
    }
    context.ensure_deleted_async().await.unwrap();
    run(script(&all, None, None)).await.unwrap();
    assert_eq!(names().await.len(), 2);
    assert!(!first::Db::has_pending_model_changes(&all).unwrap() && context.migrate_async(&all).await.unwrap().is_empty());
}

/// The script of the migrations does what they do.
#[tokio::test]
async fn a_script_applies_and_records_the_migrations() {
    let Some(conn) = connect("script").await else {
        return;
    };
    let folder = Folder::new();
    first::Db::add_migration(&folder.0, "create").unwrap();
    folder.write("30000101000000_more", "INSERT INTO authors (name) VALUES ('it''s; ok') -- without a semicolon");
    folder.write("30000101000001_last", "UPDATE authors SET name = 'last';");
    let all = folder.migrations();
    let context = first::Db::new(conn.clone());
    context.ensure_deleted_async().await.unwrap();
    conn.execute_sql_async(RawSql::trusted(first::Db::migrations_script(&all[..2], None, None).unwrap())).await.unwrap();
    assert_eq!(context.applied_migrations_async().await.unwrap(), [all[0].id(), all[1].id()]);
    // One without a script of its own keeps all of them where they are.
    let error = context.migrate_to_async(&all, "0").await.unwrap_err();
    assert!(error.to_string().contains("30000101000000_more.down.sql"), "{error}");
    assert_eq!(context.applied_migrations_async().await.unwrap().len(), 2);
    folder.write("30000101000000_more.down", "DELETE FROM authors -- nor here");
    let all = folder.migrations();
    let back = first::Db::migrations_script(&all[..2], Some("more"), Some("0")).unwrap();
    conn.execute_sql_async(RawSql::trusted(back)).await.unwrap();
    assert!(context.applied_migrations_async().await.unwrap().is_empty());
    context.migrate_async(&all[..2]).await.unwrap();
    let last = first::Db::migrations_script(&all, Some("MORE"), None).unwrap();
    assert!(!last.contains("ok"), "{last}");
    conn.execute_sql_async(RawSql::trusted(last)).await.unwrap();
    assert!(context.migrate_async(&all).await.unwrap().is_empty());
    assert_eq!(texts(&conn, "SELECT name FROM authors".into()).await, ["last"]);
    assert!(first::Db::migrations_script(&all, Some("nothing"), None).unwrap_err().to_string().contains("no migration `nothing`"));
}

/// Two branches that each add a column make the model of both.
#[test]
fn migrations_of_two_branches_come_together() {
    let folder = Folder::new();
    first::Db::add_migration(&folder.0, "create").unwrap();
    let start = folder.last();
    let add = |id: &str, column: &str| folder.write(id, &format!("ALTER TABLE blogs ADD {column} integer;\n-- @ column | blogs | {column} | integer | required"));
    add("30000101000000_stars", "stars");
    add("30000101000001_likes", "likes");
    assert!(start.contains("-- @ column | blogs | title | "), "{start}");
    let refused = refusal(first::Db::add_migration(&folder.0, "more"));
    assert!(refused.contains("`blogs.stars` is not in the model") && refused.contains("`blogs.likes` is not in the model"), "{refused}");
    folder.write("30000101000002_wrong", "-- @ column | nothing | id | integer");
    assert!(refusal(first::Db::add_migration(&folder.0, "more")).contains("tells no change of the tables before it"));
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
/// MySQL has shorter texts in an index, which needs consent.
#[tokio::test]
async fn foreign_keys_to_unique_columns_are_migrated() {
    let Some(conn) = connect("alternate").await else {
        return;
    };
    let folder = Folder::new();
    let context = plain::Db::new(conn.clone());
    context.ensure_deleted_async().await.unwrap();
    plain::Db::add_migration(&folder.0, "create").unwrap();
    context.migrate_async(&folder.migrations()).await.unwrap();
    conn.execute_sql_async(RawSql::trusted("INSERT INTO alternate_countries (code, part) VALUES ('vn', 1), ('fr', 2)")).await.unwrap();
    conn.execute_sql_async(RawSql::trusted("INSERT INTO alternate_cities (country_code, part) VALUES ('vn', 1), ('fr', 2)")).await.unwrap();
    let wrong = "INSERT INTO alternate_cities (country_code, part) VALUES ('??', 1)";
    let steps: [fn(&Path); 5] = [
        |folder| drop(by_code::Db::add_migration(folder, NewMigration::new("a").allow_data_loss()).unwrap()),
        |folder| drop(renewed::Db::add_migration(folder, NewMigration::new("b").allow_data_loss()).unwrap()),
        |folder| drop(by_both::Db::add_migration(folder, NewMigration::new("c").allow_data_loss()).unwrap()),
        |folder| drop(by_code::Db::add_migration(folder, NewMigration::new("d").allow_data_loss()).unwrap()),
        |folder| drop(plain::Db::add_migration(folder, NewMigration::new("e").allow_data_loss()).unwrap()),
    ];
    for (position, step) in steps.iter().enumerate() {
        step(&folder.0);
        let all = folder.migrations();
        context.migrate_async(&all).await.unwrap_or_else(|error| panic!("{error}: {}", folder.last()));
        assert_eq!(conn.execute_sql_async(RawSql::trusted(wrong)).await.is_err(), position < 4, "{}", folder.last());
        // Back, and there again.
        if position < 4 {
            context.migrate_to_async(&all, all[position].id()).await.unwrap_or_else(|error| panic!("{error}: {:?}", all[position + 1].id()));
            context.migrate_async(&all).await.unwrap();
        }
    }
    assert!(!plain::Db::has_pending_model_changes(&folder.migrations()).unwrap());
}
