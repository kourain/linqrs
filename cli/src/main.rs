//! `cargo linqrs`: writes migrations from the entities of a program and applies them, like
//! `dotnet ef`.
//!
//! Only the program knows its entities, so this tool builds and starts it with the command in its
//! environment, and `cargo_linqrs` at the start of `main` answers it.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const USAGE: &str = "\
Migrations of a linqrs context, like `dotnet ef`

Usage:
  cargo linqrs migrations add <NAME> [--rename <OLD>=<NEW>]... [--default <COLUMN>=<SQL>]... [--allow-data-loss]
  cargo linqrs migrations remove [--force]
  cargo linqrs migrations list
  cargo linqrs migrations has-pending-model-changes
  cargo linqrs migrations script [<FROM> [<TO>]] [--idempotent]
  cargo linqrs database update [<TARGET>] [--accept-changes]
  cargo linqrs dbcontext scaffold <URL> [--context <NAME>] [--schema <NAME>]... [--table <NAME>]... [--output <FILE>]

`script` prints the SQL that leads from the migration FROM to TO, or of all. With --idempotent, it only runs what the
database does not have, but not for SQLite. `update` goes forward or back to TARGET.
`0` is before the first migration. `update` can run again: it applies each migration once, by its name. It refuses one whose
SQL was changed after it was applied, unless --accept-changes records that the database is right.

`scaffold` writes the entities for the tables of a database, whose URL is `postgres://...`, `mysql://...`, `Server=...;Database=...` or the path of an
SQLite file, and prints them without --output. --schema takes all tables of a schema, --table one: --table sales.orders

Options of `migrations add`:
  --rename blogs=sites           Renames a table, or a column: --rename blogs.title=name
  --default blogs.kind=\"'new'\"   The SQL value of a new or newly required column in rows that exist
  --allow-data-loss              Lets the migration delete tables and columns

Options of every command:
  --context <NAME>               The context, for a program with several
  -p, --package, --bin, --example, --features, --all-features, --no-default-features,
  --manifest-path, --profile, --release, --target-dir, --locked, --offline
                                 Which program to build, as in `cargo run`

The program answers with `AppDb::cargo_linqrs(\"migrations\", open)` as the first line of its `main`.";

/// The arguments of `dbcontext scaffold`.
#[derive(Debug, PartialEq)]
struct Scaffold {
    url: String,
    context: String,
    schemas: Vec<String>,
    tables: Vec<String>,
    output: Option<PathBuf>,
}

impl Scaffold {
    /// The arguments after `dbcontext scaffold`, or `None` for another command.
    fn parse(arguments: &[String]) -> Option<Result<Self, String>> {
        let ["dbcontext", "scaffold"] = arguments.get(..2)?.iter().map(String::as_str).collect::<Vec<_>>()[..] else {
            return None;
        };
        Some(Self::parse_options(&arguments[2..]))
    }

    fn parse_options(arguments: &[String]) -> Result<Self, String> {
        let (mut url, mut context, mut schemas, mut tables, mut output) = (None, "AppDb".to_owned(), Vec::new(), Vec::new(), None);
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            let (option, mut inline) = match argument.split_once('=') {
                Some((option, value)) if option.starts_with("--") => (option, Some(value.to_owned())),
                _ => (argument.as_str(), None),
            };
            let mut value = || inline.take().or_else(|| arguments.next().cloned()).ok_or(format!("{option} needs a value"));
            match option {
                "--context" => context = value()?,
                "--schema" => schemas.push(value()?),
                "--table" | "-t" => tables.push(value()?),
                "--output" | "-o" => output = Some(PathBuf::from(value()?)),
                other if other.starts_with('-') => return Err(format!("unknown option {other}")),
                _ if url.is_some() => return Err(format!("`{argument}` is one argument too many: a table is given with --table")),
                _ => url = Some(argument.clone()),
            }
        }
        let url = url.ok_or("a scaffold needs the URL of a database, as in `cargo linqrs dbcontext scaffold postgres://localhost/shop`")?;
        Ok(Scaffold { url, context, schemas, tables, output })
    }

    /// Reads the database and returns the program.
    #[cfg(feature = "scaffold")]
    fn program(&self) -> Result<String, String> {
        use linqrs::query::{BlockingConnection, SharedConnection};

        let tables: Vec<&str> = self.tables.iter().map(String::as_str).collect();
        let schemas: Vec<&str> = self.schemas.iter().map(String::as_str).collect();
        let program = if self.url.starts_with("postgres://") || self.url.starts_with("postgresql://") {
            BlockingConnection::open_postgres(&self.url).and_then(|conn| conn.scaffold_schemas(&self.context, &schemas, &tables))
        } else if self.url.starts_with("mysql://") {
            BlockingConnection::open_mysql(&self.url).and_then(|conn| conn.scaffold_schemas(&self.context, &schemas, &tables))
        } else if ["server=", "data source="].iter().any(|key| self.url.to_lowercase().starts_with(key)) {
            BlockingConnection::open_sqlserver(&self.url).and_then(|conn| conn.scaffold_schemas(&self.context, &schemas, &tables))
        } else {
            let path = self.url.strip_prefix("sqlite:").unwrap_or(&self.url).trim_start_matches("//");
            if !Path::new(path).is_file() {
                return Err(format!("there is no database `{path}`: another one than SQLite begins with `postgres://`, `mysql://` or `Server=`"));
            }
            if !schemas.is_empty() {
                return Err("SQLite has no schemas: choose tables with --table".to_owned());
            }
            SharedConnection::open(path).and_then(|conn| conn.scaffold(&self.context, &tables))
        };
        program.map_err(|error| error.to_string())
    }

    #[cfg(not(feature = "scaffold"))]
    fn program(&self) -> Result<String, String> {
        Err("this `cargo linqrs` was installed without the feature `scaffold`".to_owned())
    }

    fn run(&self) -> Result<u8, String> {
        if let Some(path) = self.output.as_ref().filter(|path| path.exists()) {
            return Err(format!("`{}` is there already, and is not overwritten", path.display()));
        }
        let program = self.program()?;
        match &self.output {
            Some(path) => {
                std::fs::write(path, program).map_err(|error| format!("cannot write `{}`: {error}", path.display()))?;
                println!("Created {}", path.display());
            }
            None => print!("{program}"),
        }
        Ok(0)
    }
}

/// How long the program may take until it answers.
const PATIENCE: Duration = Duration::from_secs(30);

/// The separator of the arguments for the program.
const SEPARATOR: &str = "\u{1f}";

#[derive(Debug, Default, PartialEq)]
struct Options {
    /// The command and its options, for the program.
    command: Vec<String>,
    /// The options for `cargo build`.
    cargo: Vec<String>,
    context: Option<String>,
}

fn parse(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut found = Options::default();
    let mut words = 0;
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        // `--name=value` is `--name value`, but the value of an option has a `=` of its own.
        let (option, mut inline) = match argument.split_once('=') {
            Some((option, value)) if option.starts_with("--") => (option.to_owned(), Some(value.to_owned())),
            _ => (argument, None),
        };
        let mut value = || inline.take().or_else(|| arguments.next()).ok_or(format!("{option} needs a value"));
        match option.as_str() {
            "--rename" | "--default" => {
                let value = value()?;
                if !value.contains('=') {
                    return Err(format!("{option} takes two parts with a `=`, not `{value}`"));
                }
                found.command.extend([option, value]);
            }
            "--allow-data-loss" | "--force" | "--accept-changes" | "--idempotent" => found.command.push(option),
            "--context" => found.context = Some(value()?),
            "-p" | "--package" | "--bin" | "--example" | "-F" | "--features" | "--manifest-path" | "--profile" | "--target-dir" => {
                let value = value()?;
                found.cargo.extend([option, value]);
            }
            "--release" | "--all-features" | "--no-default-features" | "--locked" | "--offline" => found.cargo.push(option),
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            _ => {
                // The words come first, wherever the options were.
                found.command.insert(words, option);
                words += 1;
            }
        }
    }
    let words: Vec<&str> = found.command[..words].iter().map(String::as_str).collect();
    let options: Vec<&str> = found.command[words.len()..].iter().map(String::as_str).filter(|option| option.starts_with("--")).collect();
    let allowed: &[&str] = match words.as_slice() {
        ["migrations", "add", _] => &["--rename", "--default", "--allow-data-loss"],
        ["migrations", "add"] => return Err("a migration needs a name, as in `cargo linqrs migrations add add_stars`".to_owned()),
        ["migrations", "remove"] => &["--force"],
        ["migrations", "list" | "has-pending-model-changes"] => &[],
        ["migrations", "script"] | ["migrations", "script", _] | ["migrations", "script", _, _] => &["--idempotent"],
        ["database", "update"] | ["database", "update", _] => &["--accept-changes"],
        other => return Err(format!("unknown command `{}`: see `cargo linqrs --help`", other.join(" "))),
    };
    match options.iter().find(|option| !allowed.contains(option)) {
        Some(option) => Err(format!("`{}` has no option {option}", words[..2].join(" "))),
        None => Ok(found),
    }
}

/// The text of `"key":"..."` in a line of JSON that cargo wrote, or `None` when it has none.
fn json_text(line: &str, key: &str) -> Option<String> {
    let start = line.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let mut text = String::new();
    let mut chars = line[start..].chars();
    loop {
        match chars.next()? {
            '"' => return Some(text),
            '\\' => match chars.next()? {
                'n' => text.push('\n'),
                't' => text.push('\t'),
                'u' => {
                    let code: String = chars.by_ref().take(4).collect();
                    text.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
                }
                other => text.push(other),
            },
            other => text.push(other),
        }
    }
}

/// A program that cargo has built, and the folder of its package.
struct Program {
    path: PathBuf,
    package: PathBuf,
}

/// The value of `default-run` in a manifest.
fn default_run(manifest: &str) -> Option<String> {
    let value = manifest.lines().find_map(|line| line.trim().strip_prefix("default-run")?.trim_start().strip_prefix('='))?;
    value.trim().strip_prefix('"')?.split('"').next().map(str::to_owned)
}

/// Builds the program and finds it.
fn build(options: &[String]) -> Result<Program, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build.args(["build", "--message-format=json-render-diagnostics"]).args(options).stdout(Stdio::piped());
    let mut child = build.spawn().map_err(|error| format!("cannot start cargo: {error}"))?;
    let output = child.stdout.take().ok_or("cargo has no output")?;
    let mut programs = Vec::new();
    for line in BufReader::new(output).lines() {
        let line = line.map_err(|error| format!("cannot read the output of cargo: {error}"))?;
        if let (true, Some(path), Some(manifest)) = (line.contains("\"reason\":\"compiler-artifact\""), json_text(&line, "executable"), json_text(&line, "manifest_path")) {
            let package = Path::new(&manifest).parent().unwrap_or(Path::new(".")).to_owned();
            programs.push(Program { path: path.into(), package });
        }
    }
    if !child.wait().map_err(|error| error.to_string())?.success() {
        return Err("the program does not compile".to_owned());
    }
    // `cargo run` starts the one that `default-run` names.
    let default = programs.first().and_then(|program| default_run(&std::fs::read_to_string(program.package.join("Cargo.toml")).ok()?));
    if let Some(position) = default.and_then(|name| programs.iter().position(|program| program.path.file_stem().is_some_and(|stem| *stem == *name))) {
        return Ok(programs.swap_remove(position));
    }
    if programs.len() > 1 {
        let names: Vec<String> = programs.iter().filter_map(|program| Some(format!("--bin {}", program.path.file_stem()?.to_str()?))).collect();
        return Err(format!("there are several programs: choose one with {}", names.join(" or ")));
    }
    programs.pop().ok_or_else(|| "there is no program here: a library needs a `main` that calls `cargo_linqrs`, such as an example with --example".to_owned())
}

/// Starts the program with the command, and returns its exit code.
fn ask(program: &Program, options: &Options) -> Result<u8, String> {
    const SILENT: &str = "does not answer `cargo linqrs`: call `AppDb::cargo_linqrs(\"migrations\", open)` first in its `main`, and see whether --context names the context";
    let answer = std::env::temp_dir().join(format!("cargo-linqrs-{}", std::process::id()));
    let _ = std::fs::remove_file(&answer);
    let mut command = Command::new(&program.path);
    command.current_dir(&program.package).env("CARGO_MANIFEST_DIR", &program.package).env("LINQRS_COMMAND", options.command.join(SEPARATOR)).env("LINQRS_ANSWER", &answer);
    match &options.context {
        Some(context) => command.env("LINQRS_CONTEXT", context),
        None => command.env_remove("LINQRS_CONTEXT"),
    };
    let mut child = command.spawn().map_err(|error| format!("cannot start `{}`: {error}", program.path.display()))?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status;
        }
        if answer.exists() {
            break child.wait().map_err(|error| error.to_string())?;
        }
        if start.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("the program was stopped, since it {SILENT}"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if std::fs::remove_file(&answer).is_err() {
        return Err(format!("the program {SILENT}"));
    }
    Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1))
}

fn main() -> ExitCode {
    // Cargo passes on the name of the command.
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.first().is_some_and(|first| first == "linqrs") {
        arguments.remove(0);
    }
    if arguments.is_empty() || arguments.iter().any(|argument| argument == "--help" || argument == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match Scaffold::parse(&arguments) {
        Some(scaffold) => scaffold.and_then(|scaffold| scaffold.run()),
        None => parse(arguments).and_then(|options| ask(&build(&options.cargo)?, &options)),
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> Result<Options, String> {
        parse(line.split(' ').map(str::to_owned))
    }

    #[test]
    fn options_go_to_the_program_or_to_cargo() {
        let options = run("migrations --release add --rename blogs.title=name stars --default=blogs.kind='a=b' -p shop --context AppDb --allow-data-loss").unwrap();
        assert_eq!(options.command, ["migrations", "add", "stars", "--rename", "blogs.title=name", "--default", "blogs.kind='a=b'", "--allow-data-loss"]);
        assert_eq!(options.cargo, ["--release", "-p", "shop"]);
        assert_eq!(options.context.as_deref(), Some("AppDb"));
        assert_eq!(run("database update").unwrap().command, ["database", "update"]);
        assert_eq!(run("database update --accept-changes add_stars").unwrap().command, ["database", "update", "add_stars", "--accept-changes"]);
        assert!(run("migrations list --accept-changes").is_err());
        assert_eq!(run("migrations script --idempotent 0 b").unwrap().command, ["migrations", "script", "0", "b", "--idempotent"]);
        assert_eq!(run("migrations script 0 add_stars --release").unwrap().command, ["migrations", "script", "0", "add_stars"]);
    }

    #[test]
    fn a_scaffold_has_its_own_options() {
        let scaffold = |line: &str| Scaffold::parse(&line.split(' ').map(str::to_owned).collect::<Vec<_>>());
        let expected = Scaffold { url: "app.db".into(), context: "Shop".into(), schemas: vec!["hr".into()], tables: vec!["a".into(), "b".into()], output: Some("src/model.rs".into()) };
        assert_eq!(scaffold("dbcontext scaffold --table a app.db --context=Shop --schema hr -t b --output src/model.rs"), Some(Ok(expected)));
        assert!(scaffold("migrations add x").is_none());
        for (line, message) in [("dbcontext scaffold", "needs the URL"), ("dbcontext scaffold a b", "too many"), ("dbcontext scaffold a --force", "unknown option"), ("dbcontext scaffold a --table", "needs a value")] {
            assert!(scaffold(line).unwrap().unwrap_err().contains(message), "{line}");
        }
        let missing = scaffold("dbcontext scaffold nothing-here.db").unwrap().unwrap().run().unwrap_err();
        assert!(missing.contains(if cfg!(feature = "scaffold") { "no database" } else { "without the feature" }), "{missing}");
    }

    #[test]
    fn what_no_command_takes_is_an_error() {
        for (line, message) in [
            ("migrations add", "needs a name"),
            ("migrations add a b", "unknown command"),
            ("migrations", "unknown command"),
            ("migrations add a --rename title", "two parts"),
            ("migrations add a --rename", "needs a value"),
            ("migrations add a --force", "has no option --force"),
            ("database update --allow-data-loss", "has no option"),
            ("migrations list --verbose", "unknown option --verbose"),
        ] {
            assert!(run(line).unwrap_err().contains(message), "{line}");
        }
    }

    #[test]
    fn the_default_program_is_read_from_the_manifest() {
        assert_eq!(default_run("[package]\nname = \"a\"\ndefault-run = \"web\" # the server\n").as_deref(), Some("web"));
        assert_eq!(default_run("[package]\nname = \"a\"\n"), None);
    }

    #[test]
    fn paths_are_read_from_the_messages_of_cargo() {
        let line = r#"{"reason":"compiler-artifact","manifest_path":"C:\\caf\u00e9 x\\Cargo.toml","executable":"C:\\a \"b\"\\app.exe"}"#;
        assert_eq!(json_text(line, "manifest_path").as_deref(), Some("C:\\café x\\Cargo.toml"));
        assert_eq!(json_text(line, "executable").as_deref(), Some("C:\\a \"b\"\\app.exe"));
        assert_eq!(json_text(r#"{"executable":null}"#, "executable"), None);
    }
}
