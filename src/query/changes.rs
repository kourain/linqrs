//! What a new migration changes, what has to be told for it, and why it is not written.

/// What the caller has said about changes that the two schemas do not tell.
#[derive(Debug, Clone, Default)]
pub(super) struct Wishes {
    /// A table and its new name, or `table.column` and the new name of the column.
    pub(super) renames: Vec<(String, String)>,
    /// `table.column` and the SQL of the value that existing rows get.
    pub(super) defaults: Vec<(String, String)>,
    pub(super) allow_data_loss: bool,
    /// Whether this is the way back of a migration, whose rows get a value wherever one is needed.
    pub(super) is_way_back: bool,
}

/// Why no migration is generated.
#[derive(Debug, PartialEq)]
pub(super) enum Problem {
    DropTable { table: String, added: Vec<String> },
    DropColumn { table: String, column: String, added: Vec<String> },
    Conversion { table: String, column: String, from: String, to: String },
    Value { table: String, column: String, reason: &'static str },
    Calculated { table: String, column: String },
    #[cfg_attr(not(any(feature = "db-sqlite", feature = "db-sqlite-async")), expect(dead_code))]
    Rebuild { table: String, parts: Vec<&'static str>, reasons: Vec<String> },
    Wish(String),
}

impl Problem {
    /// The problem and what to do, for `cargo linqrs` or for a caller of `add_migration`.
    pub(super) fn describe(&self, for_command: bool) -> String {
        let rename = |from: &str, to: &str| if for_command { format!("`--rename {from}={to}`") } else { format!("`.rename(\"{from}\", \"{to}\")`") };
        let allow = if for_command { "`--allow-data-loss`" } else { "`.allow_data_loss()`" };
        let renames = |from: &str, added: &[String]| match added {
            [] => String::new(),
            added => format!(" If it has a new name, use {}.", added.iter().map(|to| rename(from, to)).collect::<Vec<_>>().join(" or ")),
        };
        match self {
            Problem::DropTable { table, added } => format!(
                "the table `{table}` is not in the model.{} To delete it with its rows, use {allow}. If the context does not manage it, name it in `#[db_context(exclude_from_migrations(\"{table}\"))]`.",
                renames(table, added)
            ),
            Problem::DropColumn { table, column, added } => {
                format!("the column `{table}.{column}` is not in the model.{} To delete it with its values, use {allow}.", renames(&format!("{table}.{column}"), added))
            }
            Problem::Conversion { table, column, from, to } => {
                format!("`{table}.{column}` changes from {from} to {to}, and a value that does not convert could not be read any more. If all of them do, use {allow}.")
            }
            Problem::Value { table, column, reason } => {
                let option = if for_command { format!("`--default {table}.{column}=<sql>`") } else { format!("`.default_value(\"{table}.{column}\", \"<sql>\")`") };
                format!("{reason}: give the rows of `{table}` a value for `{column}` with {option}.")
            }
            Problem::Calculated { table, column } => {
                format!("`{table}.{column}` becomes a computed column, which replaces its values. To delete them, use {allow}.")
            }
            Problem::Rebuild { table, parts, reasons } => {
                format!("to {}, SQLite needs `{table}` rebuilt, which would lose {}. Write this migration by hand, as a file in the same folder.", reasons.join(" and "), parts.join(" and "))
            }
            Problem::Wish(text) => text.clone(),
        }
    }
}

/// What takes a database to the model.
#[derive(Debug, Default)]
pub(super) struct Plan {
    /// The differences in words, one a line.
    pub(super) changes: Vec<String>,
    pub(super) problems: Vec<Problem>,
    /// The statements, each with its semicolon and perhaps a comment before it.
    pub(super) script: Vec<String>,
    /// The renames that take the ones here back, as `Wishes` have them.
    pub(super) renamed: Vec<(String, String)>,
    /// The comments that tell what changes, for a database on a server.
    pub(super) notes: String,
}

/// The table and the column of `table.column`.
pub(super) fn split(name: &str) -> Option<(&str, &str)> {
    name.rsplit_once('.')
}

/// Whether SQLite takes `sql` as the default of an added column.
pub(super) fn is_constant(sql: &str) -> bool {
    let sql = sql.trim();
    let quoted = sql.strip_prefix(['x', 'X']).unwrap_or(sql);
    let is_text = quoted.len() > 1 && quoted.starts_with('\'') && quoted.ends_with('\'') && !quoted[1..quoted.len() - 1].replace("''", "").contains('\'');
    is_text || sql.parse::<f64>().is_ok_and(f64::is_finite)
}

impl Wishes {
    /// What takes the renames back, and everything else that a migration does.
    pub(super) fn way_back(renamed: &[(String, String)]) -> Self {
        Wishes { renames: renamed.to_vec(), defaults: Vec::new(), allow_data_loss: true, is_way_back: true }
    }
}

/// What a new migration does.
pub(super) struct Written {
    /// The changes in words.
    pub(super) changes: Vec<String>,
    pub(super) script: String,
    /// The script that takes the changes back, or why there is none.
    pub(super) down: Result<String, String>,
}
