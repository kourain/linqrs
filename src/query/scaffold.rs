//! Migrations written from the changes of the model, like `dotnet ef migrations add`, and the answers
//! to `cargo linqrs`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::changes::{Plan, Wishes, Written};
#[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
use super::model_diff;
use super::entity::HISTORY_TABLE;
use super::schema::{Step, Token, batches, check_schemas, check_way_back, pieces, place_of};
use super::{Database, Migration, QueryError, TableSchema, server_diff};

#[cfg(not(any(feature = "db-sqlite", feature = "db-sqlite-async")))]
const NO_SQLITE: &str = "the tables of this context are on no connection, so they are taken for SQLite, whose migrations need the feature `db-sqlite` or `db-sqlite-async`";

/// A migration for `add_migration` to write: its name, and what the model does not tell about its
/// changes. A name alone is one too.
///
/// ```no_run
/// use linqrs::query::NewMigration;
///
/// let migration = NewMigration::new("shorter_names")
///     .rename("blogs.title", "name")
///     .default_value("blogs.created_at", "'2024-01-01 00:00:00'")
///     .allow_data_loss();
/// ```
#[derive(Debug, Clone)]
pub struct NewMigration {
    name: String,
    wishes: Wishes,
}

impl NewMigration {
    /// A migration named `name`, of letters, digits, `_` and `-`.
    ///
    /// ```no_run
    /// use linqrs::query::NewMigration;
    ///
    /// let migration = NewMigration::new("add_stars");
    /// ```
    pub fn new(name: impl Into<String>) -> Self {
        NewMigration { name: name.into(), wishes: Wishes::default() }
    }

    /// Renames a table, or a column that is given as `table.column`, with what is in it. A table in a schema is given with
    /// that, `sales.orders`, and moves to another schema when `to` has another one. Without it,
    /// `add_migration` cannot know whether a name that is gone and one that is new are the same.
    /// Entity Framework guesses that they are, when their types are.
    ///
    /// ```no_run
    /// use linqrs::query::NewMigration;
    ///
    /// let migration = NewMigration::new("rename").rename("blogs", "sites").rename("sites.title", "name");
    /// ```
    pub fn rename(mut self, from: impl Into<String>, to: impl Into<String>) -> Self {
        self.wishes.renames.push((from.into(), to.into()));
        self
    }

    /// Gives the rows that exist a value for `column`, written as `table.column`, which is added or
    /// becomes required, like `defaultValueSql`. It is SQL, and may read other columns of the row:
    /// `lower(name)`.
    ///
    /// ```no_run
    /// use linqrs::query::NewMigration;
    ///
    /// let migration = NewMigration::new("add_kind").default_value("blogs.kind", "'draft'");
    /// ```
    pub fn default_value(mut self, column: impl Into<String>, sql: impl Into<String>) -> Self {
        self.wishes.defaults.push((column.into(), sql.into()));
        self
    }

    /// Lets the migration delete tables and columns that the model does not have any more, and
    /// convert columns to a type that may not hold all of their values.
    ///
    /// ```no_run
    /// use linqrs::query::NewMigration;
    ///
    /// let migration = NewMigration::new("remove_url").allow_data_loss();
    /// ```
    pub fn allow_data_loss(mut self) -> Self {
        self.wishes.allow_data_loss = true;
        self
    }
}

impl From<&str> for NewMigration {
    fn from(name: &str) -> Self {
        NewMigration::new(name)
    }
}

impl From<String> for NewMigration {
    fn from(name: String) -> Self {
        NewMigration::new(name)
    }
}

/// The tables of a context, and the names of those that migrations leave alone.
#[derive(Clone)]
pub(super) struct Model {
    pub(super) tables: Vec<TableSchema>,
    pub(super) excluded: &'static [&'static str],
    pub(super) database: Database,
}

pub(super) fn refused(reason: impl Into<String>) -> QueryError {
    QueryError::MigrationNotAdded { reason: reason.into() }
}

/// Refuses a plan with problems, and says what to do.
pub(super) fn check(plan: &Plan, for_command: bool) -> Result<(), QueryError> {
    let reasons: Vec<String> = plan.problems.iter().map(|problem| problem.describe(for_command)).collect();
    if reasons.is_empty() { Ok(()) } else { Err(refused(reasons.join("\n"))) }
}

impl Model {
    /// What `migrations` lack to make the tables of the model, in words.
    pub(super) fn pending(&self, migrations: &[Migration]) -> Result<Vec<String>, QueryError> {
        check_schemas(&self.tables, self.database)?;
        match self.database {
            #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
            Database::Sqlite => model_diff::pending(self, migrations),
            #[cfg(not(any(feature = "db-sqlite", feature = "db-sqlite-async")))]
            Database::Sqlite => Err(refused(NO_SQLITE)),
            database => server_diff::pending(self, migrations, database),
        }
    }

    /// The changes since `migrations`, and the script for them.
    fn changes(&self, migrations: &[Migration], wishes: &Wishes, for_command: bool) -> Result<Written, QueryError> {
        check_schemas(&self.tables, self.database)?;
        match self.database {
            #[cfg(any(feature = "db-sqlite", feature = "db-sqlite-async"))]
            Database::Sqlite => model_diff::changes(self, migrations, wishes, for_command),
            #[cfg(not(any(feature = "db-sqlite", feature = "db-sqlite-async")))]
            Database::Sqlite => Err(refused(NO_SQLITE)),
            database => server_diff::changes(self, migrations, wishes, for_command, database),
        }
    }

    /// Writes the migration for the changes since those in `folder`, and returns its path and what
    /// it does.
    pub(super) fn add(&self, folder: &Path, migration: &NewMigration, for_command: bool) -> Result<(PathBuf, Written), QueryError> {
        let name = &migration.name;
        if name.is_empty() || !name.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-') {
            return Err(refused(format!("`{name}` is no name for a migration, which has letters, digits, `_` and `-`")));
        }
        let migrations = if folder.exists() { read_migrations(folder)? } else { Vec::new() };
        if let Some(other) = migrations.iter().find(|other| other.id().split_once('_').is_some_and(|(_, other)| other.eq_ignore_ascii_case(name))) {
            return Err(refused(format!("`{}` has this name already", other.id())));
        }
        let mut written = self.changes(&migrations, &migration.wishes, for_command)?;
        if written.changes.is_empty() {
            written.script = "-- The model has not changed. Write the SQL of this migration here, such as a change of the data.\n".to_owned();
            written.down = Ok("-- Write the SQL here that takes back what the migration does.\n".to_owned());
        }

        // It comes after all others, also after one from a computer whose clock is ahead.
        let last = migrations.iter().filter_map(|migration| migration.id().get(..14)?.parse::<u64>().ok()).max();
        let stamp = timestamp(SystemTime::now()).max(last.map_or(0, |last| last + 1));
        let path = folder.join(format!("{stamp:014}_{name}.sql"));
        let write = |path: &Path, script: &str| {
            let written = fs::create_dir_all(folder).and_then(|()| fs::OpenOptions::new().write(true).create_new(true).open(path)?.write_all(script.as_bytes()));
            written.map_err(|error| refused(format!("cannot write `{}`: {error}", path.display())))
        };
        write(&path, &written.script)?;
        if let Ok(down) = &written.down {
            write(&down_path(folder, &format!("{stamp:014}_{name}")), down)?;
        }
        Ok((path, written))

    }
}

/// Text for the rest of the program: a tool reads the migrations once, and a [`Migration`] is made for
/// constants.
pub(super) fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// The file with the script that takes the migration `id` back.
fn down_path(folder: &Path, id: &str) -> PathBuf {
    folder.join(format!("{id}.down.sql"))
}

/// The migrations of a folder in the order of their names, as `migrations!` has them.
pub(super) fn read_migrations(folder: &Path) -> Result<Vec<Migration>, QueryError> {
    let failed = |path: &Path, error: std::io::Error| refused(format!("cannot read `{}`: {error}", path.display()));
    let mut migrations = Vec::new();
    for file in fs::read_dir(folder).map_err(|error| failed(folder, error))? {
        let path = file.map_err(|error| failed(folder, error))?.path();
        if let (Some(id), true) = (path.file_stem(), path.extension().is_some_and(|extension| extension == "sql")) {
            let sql = fs::read_to_string(&path).map_err(|error| failed(&path, error))?;
            let id = id.to_string_lossy().into_owned();
            if id.ends_with(".down") {
                continue;
            }
            let down = down_path(folder, &id);
            let migration = Migration::new(leak(id), leak(sql));
            migrations.push(if down.is_file() { migration.with_down(leak(fs::read_to_string(&down).map_err(|error| failed(&down, error))?)) } else { migration });
        }
    }
    migrations.sort_by_key(Migration::id);
    Ok(migrations)
}

/// The time in UTC as the number `yyyyMMddHHmmss`.
fn timestamp(time: SystemTime) -> u64 {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |duration| duration.as_secs());
    let (days, second) = (seconds / 86_400, seconds % 86_400);
    // The days since 0000-03-01, in eras of 400 years.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    let year = era * 400 + year + u64::from(month < 3);
    ((year * 100 + month) * 100 + day) * 1_000_000 + second / 3_600 * 10_000 + second / 60 % 60 * 100 + second % 60
}

/// What leads from the migration named `from` to the one named `to`, where `0` is before the first one.
pub(super) fn between<'m>(migrations: &'m [Migration], from: Option<&str>, to: Option<&str>) -> Result<Vec<Step<'m>>, QueryError> {
    let start = from.map_or(Ok(0), |name| place_of(migrations, name))?;
    let end = to.map_or(Ok(migrations.len()), |name| place_of(migrations, name))?;
    let steps: Vec<Step<'m>> = if start <= end {
        migrations[start..end].iter().map(Step::apply).collect()
    } else {
        migrations[end..start].iter().rev().map(|migration| Step { migration, is_back: true }).collect()
    };
    check_way_back(&steps)?;
    Ok(steps)
}

/// The SQL that takes the `steps` which the database needs, and records them: each looks into the history first.
pub(super) fn idempotent_script(steps: &[Step<'_>], database: Database) -> Result<String, QueryError> {
    if database == Database::Sqlite {
        return Err(QueryError::database("SQLite has no SQL that looks into the history before it runs a migration: let `migrate` or `cargo linqrs database update` apply them, or make the script from the migration that the database has"));
    }
    let go = if database == Database::SqlServer { "GO\n" } else { "" };
    let mut script = format!("{};\n{go}{};\n{go}", database.create_history(), database.add_checksums());
    for step in steps {
        let id = id_literal(step, database);
        let is_needed = format!("{} (SELECT 1 FROM {} WHERE {} = {id})", if step.is_back { "EXISTS" } else { "NOT EXISTS" }, database.quote(HISTORY_TABLE), database.quote("id"));
        let record = step.record_sql(database, &id, Some(&format!("'{}'", step.migration.checksum())));
        let sql = step.sql().trim_start_matches('\u{feff}').trim_end();
        // What the migration runs has to end before the record.
        let end = if pieces(sql).last().is_none_or(|piece| piece.token == Token::Symbol(';')) { "" } else { "\n;" };
        let part = match database {
            Database::SqlServer => {
                // Each part is read when the ones before it have run. What fails is taken back, and what comes after it does not run.
                let parts: String = batches(sql).iter().filter(|part| !part.trim().is_empty()).map(|part| format!("EXEC(N'{}');\n", part.trim_end().replace('\'', "''"))).collect();
                format!("IF {is_needed}\nBEGIN\nBEGIN TRY\nBEGIN TRANSACTION;\n{parts}{record};\nCOMMIT;\nEND TRY\nBEGIN CATCH\nIF @@TRANCOUNT > 0 ROLLBACK;\nTHROW;\nEND CATCH\nEND;\nGO\n")
            }
            Database::MySql => {
                let delimiter = unused(sql, |number| if number == 0 { "//".to_owned() } else { format!("//{number}") });
                format!(
                    "DROP PROCEDURE IF EXISTS `__linqrs_migrate`;\nDELIMITER {delimiter}\nCREATE PROCEDURE `__linqrs_migrate`()\nBEGIN\nDECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN ROLLBACK; RESIGNAL; END;\nIF {is_needed} THEN\nSTART TRANSACTION;\n{sql}{end}\n{record};\nCOMMIT;\nEND IF;\nEND{delimiter}\nDELIMITER ;\nCALL `__linqrs_migrate`();\nDROP PROCEDURE `__linqrs_migrate`;\n"
                )
            }
            _ => {
                let inner = unused(sql, |number| if number == 0 { "$sql$".to_owned() } else { format!("$sql{number}$") });
                let outer = unused(sql, |number| if number == 0 { "$linqrs$".to_owned() } else { format!("$linqrs{number}$") });
                format!("DO {outer}\nBEGIN\nIF {is_needed} THEN\nEXECUTE {inner}\n{sql}\n{inner};\n{record};\nEND IF;\nEND\n{outer};\n")
            }
        };
        script += &format!("\n-- {}{}\n{part}", if step.is_back { "Takes back " } else { "" }, step.migration.id());
    }
    Ok(script)
}

/// The first one of `names` that `sql` does not have.
fn unused(sql: &str, names: impl Fn(usize) -> String) -> String {
    (0..).map(names).find(|name| !sql.contains(name.as_str())).unwrap_or_default()
}

fn id_literal(step: &Step<'_>, database: Database) -> String {
    // Without `N`, SQL Server would lose letters.
    format!("{}'{}'", if database == Database::SqlServer { "N" } else { "" }, step.migration.id().replace('\'', "''"))
}

/// The SQL that takes the `steps` and records them, each in a transaction.
pub(super) fn script(steps: &[Step<'_>], database: Database) -> String {
    // The tools of SQL Server send what is before each `GO`, and read it at once.
    let go = if database == Database::SqlServer { "GO\n" } else { "" };
    let mut script = format!("{};\n{go}", database.create_history());
    // SQLite has no statement for a column that may be there. The next `migrate` records the checksums there.
    let has_checksums = database != Database::Sqlite;
    if has_checksums {
        script += &format!("{};\n{go}", database.add_checksums());
    }
    for step in steps {
        let off = database == Database::Sqlite && step.turns_foreign_keys_off();
        let id = id_literal(step, database);
        let checksum = format!("'{}'", step.migration.checksum());
        let record = step.record_sql(database, &id, has_checksums.then_some(&checksum)) + ";";
        let sql = step.sql().trim_end();
        // The last statement needs no semicolon in a file of its own, and may have a comment after it.
        let end = if pieces(sql).last().is_none_or(|piece| piece.token == Token::Symbol(';')) { "" } else { "\n;" };
        let begin = match database {
            Database::MySql => "START TRANSACTION",
            Database::SqlServer => "BEGIN TRANSACTION",
            _ => "BEGIN",
        };
        // `GO` ends a statement, and is no part of the next one.
        let end = if database == Database::SqlServer { "\nGO" } else { end };
        let (before, after) = if off { ("PRAGMA foreign_keys = OFF;\n", "PRAGMA foreign_keys = ON;\n") } else { ("", "") };
        script += &format!("\n-- {}{}\n{before}{begin};\n{go}{sql}{end}\n{record}\n{go}COMMIT;\n{go}{after}", if step.is_back { "Takes back " } else { "" }, step.migration.id());
    }
    script
}

// `cargo linqrs`

/// The separator of the arguments that `cargo linqrs` passes on.
const SEPARATOR: char = '\u{1f}';

/// What `cargo linqrs` asks of the program.
pub(super) enum Command {
    Add(NewMigration),
    Remove { force: bool },
    List,
    HasPendingModelChanges,
    /// The SQL of the migrations after the first one, up to the second, and whether it looks which ones the database has.
    Script(Option<String>, Option<String>, bool),
    /// Applies the migrations up to one, or all, and may first accept changes of those that are applied.
    Update { target: Option<String>, accepts_changes: bool },
}

/// What to print, and the exit code.
pub(super) type Answer = Result<(String, i32), String>;

impl Command {
    /// The command for the context whose type is named `context`, if `cargo linqrs` has started the
    /// program and asks this one.
    pub(super) fn requested(context: &str) -> Option<Result<Self, String>> {
        let arguments = std::env::var("LINQRS_COMMAND").ok()?;
        let context = context.split('<').next().unwrap_or(context);
        if std::env::var("LINQRS_CONTEXT").is_ok_and(|asked| context.rsplit("::").next() != Some(&asked)) {
            return None;
        }
        // It tells `cargo linqrs` that the program does not run as usual.
        if let Ok(path) = std::env::var("LINQRS_ANSWER") {
            let _ = fs::write(path, context);
        }
        Some(Command::parse(&arguments.split(SEPARATOR).collect::<Vec<_>>()))
    }

    fn parse(arguments: &[&str]) -> Result<Self, String> {
        match arguments {
            ["migrations", "add", name, options @ ..] => {
                let mut migration = NewMigration::new(*name);
                let mut options = options.iter();
                while let Some(option) = options.next() {
                    let mut pair = || options.next().and_then(|value| value.split_once('=')).ok_or(format!("{option} needs a value such as `blogs.title=...`"));
                    migration = match *option {
                        "--rename" => pair().map(|(from, to)| migration.rename(from, to))?,
                        "--default" => pair().map(|(column, sql)| migration.default_value(column, sql))?,
                        "--allow-data-loss" => migration.allow_data_loss(),
                        other => return Err(format!("this version of linqrs does not know the option {other}")),
                    };
                }
                Ok(Command::Add(migration))
            }
            ["migrations", "remove"] => Ok(Command::Remove { force: false }),
            ["migrations", "remove", "--force"] => Ok(Command::Remove { force: true }),
            ["migrations", "list"] => Ok(Command::List),
            ["migrations", "has-pending-model-changes"] => Ok(Command::HasPendingModelChanges),
            ["migrations", "script", rest @ ..] => {
                let (options, names): (Vec<&str>, Vec<&str>) = rest.iter().partition(|argument| argument.starts_with("--"));
                let name = |position: usize| names.get(position).map(|name| (*name).to_owned());
                match options.as_slice() {
                    [] | ["--idempotent"] if names.len() < 3 => Ok(Command::Script(name(0), name(1), !options.is_empty())),
                    _ => Err(format!("this version of linqrs does not know the command migrations script {}", rest.join(" "))),
                }
            }
            ["database", "update", rest @ ..] => {
                let (options, targets): (Vec<&str>, Vec<&str>) = rest.iter().partition(|argument| argument.starts_with("--"));
                match (options.as_slice(), targets.as_slice()) {
                    ([] | ["--accept-changes"], [] | [_]) => Ok(Command::Update { target: targets.first().map(|target| (*target).to_owned()), accepts_changes: !options.is_empty() }),
                    _ => Err(format!("this version of linqrs does not know the command database update {}", rest.join(" "))),
                }
            }
            other => Err(format!("this version of linqrs does not know the command {}", other.join(" "))),
        }
    }

    /// Whether the answer depends on what was applied to the database.
    pub(super) fn reads_history(&self) -> bool {
        matches!(self, Command::Remove { force: false } | Command::List)
    }

    /// Answers a command other than [`Update`](Command::Update), where `applied` are the ids of the
    /// applied migrations or why they cannot be read.
    pub(super) fn answer(&self, model: &Model, folder: &Path, applied: Option<Result<Vec<String>, String>>) -> Answer {
        let text = |error: QueryError| match error {
            QueryError::MigrationNotAdded { reason } => reason,
            other => other.to_string(),
        };
        let list = |changes: &[String]| changes.iter().map(|change| format!("\n  {change}")).collect::<String>();
        // Before the first migration, there may be no folder.
        let migrations = || if folder.exists() { read_migrations(folder).map_err(text) } else { Ok(Vec::new()) };
        match self {
            Command::Add(migration) => {
                let (path, written) = model.add(folder, migration, true).map_err(text)?;
                let changes = &written.changes;
                let summary = if changes.is_empty() { "The model has not changed: the migration is empty.".to_owned() } else { format!("It contains:{}", list(changes)) };
                let down = written.down.map_or_else(|reason| format!("\nIt has no way back, so `database update` cannot take it back until you write its .down.sql: {reason}"), |_| String::new());
                Ok((format!("Created {}\n{summary}{down}", path.display()), 0))

            }
            Command::Remove { .. } => {
                let migrations = migrations()?;
                let last = migrations.last().ok_or("there is no migration to remove")?;
                match applied {
                    Some(Ok(applied)) if applied.iter().any(|id| id == last.id()) => {
                        return Err(format!("`{}` was applied to the database: take it back with `database update` and the name of the one before it, or `0`, or remove the file with --force", last.id()));
                    }
                    Some(Err(error)) => return Err(format!("cannot tell whether `{}` was applied to the database: {error}\nUse --force to remove it without asking the database.", last.id())),
                    _ => {}
                }
                let path = folder.join(format!("{}.sql", last.id()));
                fs::remove_file(&path).map_err(|error| format!("cannot remove `{}`: {error}", path.display()))?;
                let down = down_path(folder, last.id());
                if down.is_file() {
                    fs::remove_file(&down).map_err(|error| format!("cannot remove `{}`: {error}", down.display()))?;
                }
                Ok((format!("Removed {}", path.display()), 0))
            }
            Command::List => {
                let (applied, warning) = match applied {
                    Some(Ok(applied)) => (Some(applied), String::new()),
                    Some(Err(error)) => (None, format!("\nCannot tell which ones were applied to the database: {error}")),
                    None => (None, String::new()),
                };
                let is_pending = |id: &str| applied.as_ref().is_some_and(|applied| !applied.iter().any(|other| other == id));
                let lines: Vec<String> = migrations()?.iter().map(|migration| format!("{}{}", migration.id(), if is_pending(migration.id()) { " (Pending)" } else { "" })).collect();
                let lines = if lines.is_empty() { "No migrations were found.".to_owned() } else { lines.join("\n") };
                Ok((lines + &warning, 0))
            }
            Command::HasPendingModelChanges => match model.pending(&migrations()?).map_err(text)?.as_slice() {
                [] => Ok(("No changes have been made to the model since the last migration.".to_owned(), 0)),
                changes => Ok((format!("Changes have been made to the model since the last migration. Add a new migration.{}", list(changes)), 1)),
            },
            Command::Script(from, to, is_idempotent) => {
                let migrations = migrations()?;
                let steps = between(&migrations, from.as_deref(), to.as_deref()).map_err(text)?;
                let script = if *is_idempotent { idempotent_script(&steps, model.database).map_err(text)? } else { script(&steps, model.database) };
                Ok((script.trim_end().to_owned(), 0))
            }
            Command::Update { .. } => Err("the database is updated by the context".to_owned()),
        }
    }
}

/// Prints what `cargo linqrs` asked for, and ends the program.
pub(super) fn finish(answer: Answer) -> ! {
    let code = match answer {
        Ok((text, code)) => {
            println!("{text}");
            code
        }
        Err(text) => {
            eprintln!("error: {text}");
            2
        }
    };
    std::process::exit(code)
}

/// The answer to `database update` that `accepted` changes and ran the migrations with these `ids` to come to `target`.
pub(super) fn updated(migrations: &[Migration], accepted: &[&str], ids: &[&str], target: Option<&str>) -> Answer {
    let place = target.and_then(|target| place_of(migrations, target).ok()).unwrap_or(migrations.len());
    let is_after = |id: &str| migrations[place..].iter().any(|migration| migration.id() == id);
    let mut lines: Vec<String> = accepted.iter().map(|id| format!("Accepted the changes of {id}")).collect();
    lines.extend(ids.iter().map(|id| format!("{} {id}", if is_after(id) { "Took back" } else { "Applied" })));
    Ok((if lines.is_empty() { "No migrations were applied. The database is already up to date.".to_owned() } else { lines.join("\n") }, 0))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_timestamp_is_the_date_and_time_in_utc() {
        for (seconds, expected) in [(0, 19700101000000), (951_782_399, 20000228235959), (951_782_400, 20000229000000), (1_709_251_199, 20240229235959), (1_735_689_599, 20241231235959), (4_107_542_400, 21000301000000)] {
            assert_eq!(timestamp(UNIX_EPOCH + Duration::from_secs(seconds)), expected);
        }
    }
}
