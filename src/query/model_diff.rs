//! The differences between the tables that migrations make and those of the model, and the SQL that
//! takes the first to the second, like the model differ of Entity Framework.
//!
//! Both are read from a database in memory, so SQL that was written by hand counts like SQL that was
//! generated, and no snapshot of the model is kept. What the model cannot express, such as a trigger,
//! a view, a `CHECK` without a name or an index on an expression, is no difference, and no migration
//! loses it.

use rusqlite::Connection;

use super::entity::HISTORY_TABLE;
use super::schema::{Piece, Token, names, pieces, quote};
use super::{TableSchema, Value};

/// The tables, views and triggers of a database.
#[derive(Debug)]
pub(super) struct Schema {
    tables: Vec<Table>,
    /// The views and triggers in the order they were created.
    objects: Vec<Object>,
}

/// A view or a trigger.
#[derive(Debug)]
struct Object {
    is_view: bool,
    name: String,
    /// The table or view that a trigger belongs to.
    table: String,
    sql: String,
}

#[derive(Debug)]
struct Table {
    name: String,
    sql: String,
    /// A virtual table, which only its module changes, or one of those that keep its rows.
    is_virtual: bool,
    /// `STRICT` or `WITHOUT ROWID`.
    has_options: bool,
    columns: Vec<Column>,
    foreign_keys: Vec<Reference>,
    indexes: Vec<Index>,
    checks: Vec<Check>,
}

/// A `CHECK` constraint.
#[derive(Debug)]
struct Check {
    name: Option<String>,
    /// The condition as [`plain`] writes it.
    condition: String,
}

#[derive(Debug)]
struct Column {
    name: String,
    sql_type: String,
    not_null: bool,
    /// The place in the primary key, counted from 1, or 0.
    key: i64,
    default: Option<String>,
    /// What the database calculates for the column, as [`plain`] writes it, and whether it is stored.
    computed: Option<(String, bool)>,
}

#[derive(Debug, Clone, PartialEq)]
struct Reference {
    columns: Vec<String>,
    table: String,
    /// The columns it refers to: none for the primary key.
    principal: Vec<String>,
    on_delete: String,
    on_update: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Index {
    /// `None` for the one of a `UNIQUE` constraint.
    name: Option<String>,
    is_unique: bool,
    /// Each column and whether it is descending.
    columns: Vec<(String, bool)>,
    /// The condition of a partial index.
    filter: Option<String>,
    /// Whether an entity can declare it: not one on an expression or with another collation.
    is_expressible: bool,
    sql: String,
}

/// Names have no case in SQLite.
fn same(one: &str, other: &str) -> bool {
    one.eq_ignore_ascii_case(other)
}

fn contains(names: &[String], name: &str) -> bool {
    names.iter().any(|other| same(other, name))
}

impl Schema {
    pub(super) fn read(connection: &Connection) -> rusqlite::Result<Self> {
        let mut tables = Vec::new();
        for row in rows(connection, "SELECT m.name, m.sql, l.type IN ('virtual', 'shadow'), l.wr OR l.strict FROM sqlite_master m JOIN pragma_table_list l ON l.name = m.name AND l.schema = 'main' WHERE m.type = 'table' AND m.name NOT GLOB 'sqlite_*' ORDER BY m.rowid", &[])? {
            let name = text(&row[0]);
            if same(&name, HISTORY_TABLE) {
                continue;
            }
            let parts = Parts::of(&text(&row[1]));
            tables.push(Table {
                columns: columns(connection, &name, &parts)?,
                checks: parts.checks,
                foreign_keys: foreign_keys(connection, &name)?,
                indexes: indexes(connection, &name)?,
                sql: text(&row[1]),
                is_virtual: is_set(&row[2]),
                has_options: is_set(&row[3]),
                name,
            });
        }
        // A foreign key without columns refers to the primary key.
        let keys: Vec<(String, Vec<String>)> = tables.iter().map(|table| (table.name.clone(), table.key())).collect();
        for reference in tables.iter_mut().flat_map(|table| &mut table.foreign_keys).filter(|reference| reference.principal.is_empty()) {
            if let Some((_, key)) = keys.iter().find(|(name, _)| same(name, &reference.table)) {
                reference.principal.clone_from(key);
            }
        }
        let objects = rows(connection, "SELECT type = 'view', name, tbl_name, sql FROM sqlite_master WHERE type IN ('view', 'trigger') ORDER BY rowid", &[])?;
        let objects = objects.iter().map(|row| Object { is_view: is_set(&row[0]), name: text(&row[1]), table: text(&row[2]), sql: text(&row[3]) }).collect();
        Ok(Schema { tables, objects })
    }

    fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|table| same(&table.name, name))
    }

    /// The views and triggers that use one of `tables`, also through another view. SQLite does not
    /// rename a table while one of them names a table that is gone.
    fn users_of(&self, tables: &[&str]) -> Vec<&Object> {
        let mut used: Vec<&str> = tables.to_vec();
        let mut found = vec![false; self.objects.len()];
        loop {
            let next = self.objects.iter().enumerate().find(|(position, object)| {
                let words = names(&object.sql);
                !found[*position] && used.iter().any(|table| same(&object.table, table) || words.iter().any(|word| same(word, table)))
            });
            let Some((position, object)) = next else {
                return self.objects.iter().zip(found).filter_map(|(object, is_found)| is_found.then_some(object)).collect();
            };
            found[position] = true;
            if object.is_view {
                used.push(&object.name);
            }
        }
    }
}

impl Table {
    fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| same(&column.name, name))
    }

    /// The columns of the primary key.
    fn key(&self) -> Vec<String> {
        let mut key: Vec<&Column> = self.columns.iter().filter(|column| column.key > 0).collect();
        key.sort_by_key(|column| column.key);
        key.iter().map(|column| column.name.clone()).collect()
    }

    /// Whether `column` is the key that SQLite generates.
    fn is_rowid(&self, column: &Column) -> bool {
        column.key == 1 && self.columns.iter().all(|other| other.key < 2) && same(&column.sql_type, "INTEGER")
    }

    fn has_word(&self, word: &str) -> bool {
        pieces(&self.sql).iter().any(|piece| !piece.is_quoted && piece.token == Token::Word(word.to_owned()))
    }

    /// Whether it has a check that does the same as `check`, under the same name or without one.
    fn has_check(&self, check: &Check) -> bool {
        self.checks.iter().any(|other| other.condition == check.condition && other.name.as_ref().is_none_or(|name| check.name.as_ref().is_some_and(|check| same(name, check))))
    }

    /// What a rebuild to `model` would lose, since the model does not know it.
    fn unknown_parts(&self, model: &Table) -> Vec<&'static str> {
        let mut parts = Vec::new();
        let is_unknown = |check: &Check| check.name.is_none() && !model.checks.iter().any(|other| other.condition == check.condition);
        parts.extend(self.checks.iter().any(is_unknown).then_some("a `CHECK` constraint without a name"));
        parts.extend(self.has_word("collate").then_some("a `COLLATE`"));
        parts.extend(self.has_word("conflict").then_some("an `ON CONFLICT`"));
        parts.extend(self.has_word("deferrable").then_some("a `DEFERRABLE` foreign key"));

        parts.extend(self.foreign_keys.iter().any(|reference| !same(&reference.on_update, "NO ACTION")).then_some("an `ON UPDATE`"));
        parts.extend(self.has_options.then_some("`STRICT` or `WITHOUT ROWID`"));
        parts
    }
}

fn rows(connection: &Connection, sql: &str, parameters: &[&str]) -> rusqlite::Result<Vec<Vec<Value>>> {
    let mut statement = connection.prepare(sql)?;
    let width = statement.column_count();
    let read = |row: &rusqlite::Row<'_>| {
        (0..width)
            .map(|position| {
                Ok(match row.get_ref(position)? {
                    rusqlite::types::ValueRef::Integer(number) => Value::Int(number),
                    rusqlite::types::ValueRef::Text(text) => Value::Text(String::from_utf8_lossy(text).into_owned()),
                    _ => Value::Null,
                })
            })
            .collect()
    };
    statement.query_map(rusqlite::params_from_iter(parameters), read)?.collect()
}

fn text(value: &Value) -> String {
    if let Value::Text(text) = value { text.clone() } else { String::new() }
}

fn number(value: &Value) -> i64 {
    if let Value::Int(number) = value { *number } else { 0 }
}

fn is_set(value: &Value) -> bool {
    number(value) != 0
}

/// `sql` with its names in lowercase and without quotes, and one space between any two parts, so that
/// two that mean the same are equal.
fn plain(sql: &str) -> String {
    let part = |piece: &Piece| match &piece.token {
        _ if sql[piece.start..].starts_with('\'') => sql[piece.start..piece.end].to_owned(),
        Token::Word(name) => name.clone(),
        Token::Symbol(symbol) => symbol.to_string(),
    };
    pieces(sql).iter().map(part).collect::<Vec<_>>().join(" ")
}

/// What `CREATE TABLE` says that no pragma tells.
#[derive(Default)]
struct Parts {
    checks: Vec<Check>,
    /// The computed columns with what is calculated.
    computed: Vec<(String, String)>,
}

impl Parts {
    fn of(sql: &str) -> Self {
        let pieces = pieces(sql);
        let is_word = |position: usize, word: &str| pieces.get(position).is_some_and(|piece: &Piece| !piece.is_quoted && piece.token == Token::Word(word.to_owned()));
        let is_symbol = |position: usize, symbol: char| pieces.get(position).is_some_and(|piece| piece.token == Token::Symbol(symbol));
        let name = |position: usize| pieces.get(position).and_then(|piece| if let Token::Word(name) = &piece.token { Some(name.clone()) } else { None });
        // The position of the parenthesis that closes the one at `open`.
        let close = |open: usize| {
            let mut depth = 0;
            (open..pieces.len()).find(|&position| {
                depth += i32::from(is_symbol(position, '(')) - i32::from(is_symbol(position, ')'));
                depth == 0
            })
        };
        let mut found = Parts::default();
        let Some(open) = (0..pieces.len()).find(|&position| is_symbol(position, '(')) else {
            return found;
        };
        let mut column = name(open + 1);
        let mut position = open + 1;
        while position < pieces.len() {
            if !is_symbol(position, '(') {
                if is_symbol(position, ',') {
                    column = name(position + 1);
                }
                position += 1;
                continue;
            }
            let Some(end) = close(position) else {
                break;
            };
            let inside = plain(&sql[pieces[position].end..pieces[end].start]);
            if is_word(position - 1, "check") {
                let is_named = position > 2 && is_word(position - 3, "constraint");
                // The name as it is written, for messages.
                let written = |piece: &Piece| sql[piece.start..piece.end].trim_matches(['"', '`', '[', ']', '\'']).to_owned();
                found.checks.push(Check { name: is_named.then(|| written(&pieces[position - 2])), condition: inside });
            } else if is_word(position - 1, "as") {
                found.computed.extend(column.clone().map(|column| (column, inside)));
            }
            position = end + 1;
        }
        found
    }
}

fn columns(connection: &Connection, table: &str, parts: &Parts) -> rusqlite::Result<Vec<Column>> {
    let rows = rows(connection, "SELECT name, type, \"notnull\", pk, dflt_value, hidden FROM pragma_table_xinfo(?) ORDER BY cid", &[table])?;
    let column = |row: &Vec<Value>| Column {
        name: text(&row[0]),
        sql_type: text(&row[1]),
        not_null: is_set(&row[2]),
        key: number(&row[3]),
        default: (row[4] != Value::Null).then(|| text(&row[4])),
        // It is 2 for a virtual column and 3 for a stored one.
        computed: (number(&row[5]) > 1).then(|| {
            let sql = parts.computed.iter().find(|(column, _)| *column == text(&row[0]).to_lowercase());
            (sql.map_or_else(String::new, |(_, sql)| sql.clone()), number(&row[5]) == 3)
        }),
    };
    Ok(rows.iter().map(column).collect())
}

fn foreign_keys(connection: &Connection, table: &str) -> rusqlite::Result<Vec<Reference>> {
    let mut found: Vec<(i64, Reference)> = Vec::new();
    for row in rows(connection, "SELECT id, \"table\", \"from\", \"to\", on_delete, on_update FROM pragma_foreign_key_list(?) ORDER BY id, seq", &[table])? {
        let id = number(&row[0]);
        if found.last().is_none_or(|(last, _)| *last != id) {
            found.push((id, Reference { columns: Vec::new(), table: text(&row[1]), principal: Vec::new(), on_delete: text(&row[4]), on_update: text(&row[5]) }));
        }
        let (_, reference) = found.last_mut().expect("a foreign key was just added");
        reference.columns.push(text(&row[2]));
        reference.principal.extend((row[3] != Value::Null).then(|| text(&row[3])));
    }
    Ok(found.into_iter().map(|(_, reference)| reference).collect())
}

fn indexes(connection: &Connection, table: &str) -> rusqlite::Result<Vec<Index>> {
    let mut indexes = Vec::new();
    for row in rows(connection, "SELECT l.name, l.\"unique\", l.origin, m.sql FROM pragma_index_list(?) l JOIN sqlite_master m ON m.type = 'index' AND m.name = l.name WHERE l.origin <> 'pk' ORDER BY m.rowid", &[table])? {
        let name = text(&row[0]);
        let sql = text(&row[3]);
        let parts = rows(connection, "SELECT name, \"desc\", coll FROM pragma_index_xinfo(?) WHERE key ORDER BY seqno", &[&name])?;
        indexes.push(Index {
            is_unique: is_set(&row[1]),
            is_expressible: parts.iter().all(|part| part[0] != Value::Null && same(&text(&part[2]), "BINARY")),
            columns: parts.iter().map(|part| (text(&part[0]), is_set(&part[1]))).collect(),
            filter: filter(&sql),
            name: (text(&row[2]) == "c").then_some(name),
            sql,
        });
    }
    Ok(indexes)
}

/// The condition of a `CREATE INDEX`, with one space for any number of them.
fn filter(sql: &str) -> Option<String> {
    let start = pieces(sql).into_iter().find(|piece| !piece.is_quoted && piece.token == Token::Word("where".to_owned()))?;
    let condition: Vec<&str> = sql[start.start + "where".len()..].split_whitespace().collect();
    Some(condition.join(" "))
}

impl Index {
    /// Whether both index the same rows in the same order.
    fn is_like(&self, other: &Index) -> bool {
        let is_same = |(one, other): (&(String, bool), &(String, bool))| same(&one.0, &other.0) && one.1 == other.1;
        self.is_unique == other.is_unique && self.filter == other.filter && self.columns.len() == other.columns.len() && self.columns.iter().zip(&other.columns).all(is_same)
    }
}

impl Reference {
    fn is_like(&self, other: &Reference) -> bool {
        let are_same = |one: &[String], other: &[String]| one.len() == other.len() && one.iter().zip(other).all(|(one, other)| same(one, other));
        same(&self.table, &other.table) && same(&self.on_delete, &other.on_delete) && are_same(&self.columns, &other.columns) && are_same(&self.principal, &other.principal)
    }
}

/// How SQLite converts what is written to a column.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Affinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

impl Affinity {
    fn of(sql_type: &str) -> Self {
        let sql_type = sql_type.to_ascii_uppercase();
        let has = |parts: &[&str]| parts.iter().any(|part| sql_type.contains(part));
        if has(&["INT"]) {
            Affinity::Integer
        } else if has(&["CHAR", "CLOB", "TEXT"]) {
            Affinity::Text
        } else if sql_type.is_empty() || has(&["BLOB"]) {
            Affinity::Blob
        } else if has(&["REAL", "FLOA", "DOUB"]) {
            Affinity::Real
        } else {
            Affinity::Numeric
        }
    }

    /// Whether every value can still be read after the copy to a column of `to`.
    fn converts_to(self, to: Self) -> bool {
        matches!(
            (self, to),
            (Affinity::Integer, Affinity::Real | Affinity::Numeric | Affinity::Text) | (Affinity::Real, Affinity::Numeric | Affinity::Text) | (Affinity::Numeric, Affinity::Text)
        )
    }
}

/// What the caller has said about changes that the two schemas do not tell.
#[derive(Debug, Clone, Default)]
pub(super) struct Wishes {
    /// A table and its new name, or `table.column` and the new name of the column.
    pub(super) renames: Vec<(String, String)>,
    /// `table.column` and the SQL of the value that existing rows get.
    pub(super) defaults: Vec<(String, String)>,
    pub(super) allow_data_loss: bool,
}

/// Why no migration is generated.
#[derive(Debug, PartialEq)]
pub(super) enum Problem {
    DropTable { table: String, added: Vec<String> },
    DropColumn { table: String, column: String, added: Vec<String> },
    Conversion { table: String, column: String, from: String, to: String },
    Value { table: String, column: String, reason: &'static str },
    Calculated { table: String, column: String },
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
}

/// The table and the column of `table.column`.
fn split(name: &str) -> Option<(&str, &str)> {
    name.rsplit_once('.')
}

/// The statements for the renames that the caller has asked for. They run before the two schemas are
/// compared.
pub(super) fn renames(old: &Schema, model: &Schema, wishes: &Wishes) -> Plan {
    let mut plan = Plan::default();
    let mut tables: Vec<(&str, &str)> = Vec::new();
    for (from, to) in wishes.renames.iter().filter(|(from, _)| old.table(from).is_some()) {
        if model.table(to).is_none() {
            plan.problems.push(Problem::Wish(format!("the model has no table `{to}`, to which `{from}` is to be renamed.")));
        }
        tables.push((from, to));
        plan.changes.push(format!("rename table `{from}` to `{to}`"));
        plan.script.push(format!("ALTER TABLE {} RENAME TO {};", quote(from), quote(to)));
    }
    for (from, to) in wishes.renames.iter().filter(|(from, _)| old.table(from).is_none()) {
        // The table may be given by its new name or by the one that it has had.
        let found = split(from).and_then(|(table, column)| {
            let renamed = tables.iter().find(|(from, to)| same(from, table) || same(to, table));
            let (before, after) = renamed.copied().unwrap_or((table, table));
            old.table(before)?.column(column).map(|column| (after, column))
        });
        let Some((table, column)) = found else {
            plan.problems.push(Problem::Wish(format!("the migrations make no table or column `{from}`, which is to be renamed.")));
            continue;
        };
        if model.table(table).is_none_or(|model| model.column(to).is_none()) {
            plan.problems.push(Problem::Wish(format!("the model has no column `{table}.{to}`, to which `{from}` is to be renamed.")));
        }
        plan.changes.push(format!("rename column `{table}.{}` to `{to}`", column.name));
        plan.script.push(format!("ALTER TABLE {} RENAME COLUMN {} TO {};", quote(table), quote(&column.name), quote(to)));
    }
    plan
}

/// Whether SQLite takes `sql` as the default of an added column.
fn is_constant(sql: &str) -> bool {
    let sql = sql.trim();
    let quoted = sql.strip_prefix(['x', 'X']).unwrap_or(sql);
    let is_text = quoted.len() > 1 && quoted.starts_with('\'') && quoted.ends_with('\'') && !quoted[1..quoted.len() - 1].replace("''", "").contains('\'');
    is_text || sql.parse::<f64>().is_ok_and(f64::is_finite)
}

/// Compares `old`, which the migrations make, with `model`, which `definitions` make.
pub(super) fn plan(old: &Schema, model: &Schema, definitions: &[TableSchema], excluded: &[&str], wishes: &Wishes) -> Plan {
    let is_excluded = |name: &str| excluded.iter().any(|other| same(other, name));
    let mut comparison = Comparison { wishes, used: vec![false; wishes.defaults.len()], plan: Plan::default(), alters: Vec::new(), dropped_indexes: Vec::new(), indexes: Vec::new(), rebuilt: Vec::new() };
    let mut creates = Vec::new();
    let added: Vec<String> = definitions.iter().map(TableSchema::name).filter(|name| old.table(name).is_none()).map(str::to_owned).collect();
    for definition in definitions.iter().filter(|definition| !is_excluded(definition.name())) {
        let name = definition.name();
        let Some(target) = model.table(name) else {
            continue;
        };
        match old.table(name) {
            Some(table) if table.is_virtual => {}
            Some(table) => comparison.compare(table, target, definition),
            // A view stands for the table.
            None if old.objects.iter().any(|object| object.is_view && same(&object.name, name)) => {}
            None => {
                comparison.plan.changes.push(format!("create table `{name}`"));
                creates.push(definition.script(name, |_| None));
                comparison.indexes.extend(definition.index_sql().iter().map(|sql| format!("{sql};")));
            }
        }
    }

    let gone: Vec<&Table> = old.tables.iter().filter(|table| !table.is_virtual && model.table(&table.name).is_none() && !is_excluded(&table.name)).collect();
    for table in &gone {
        comparison.plan.changes.push(format!("drop table `{}`", table.name));
        if !wishes.allow_data_loss {
            comparison.plan.problems.push(Problem::DropTable { table: table.name.clone(), added: added.clone() });
        }
    }
    let Comparison { mut plan, used, alters, dropped_indexes, indexes, rebuilt, .. } = comparison;
    for ((name, _), _) in wishes.defaults.iter().zip(used).filter(|(_, used)| !used) {
        plan.problems.push(Problem::Wish(format!("`{name}` is given a value for existing rows, but it is no column that is added or that becomes required.")));
    }

    // SQLite deletes the rows of a dropped table first, and with them those that refer to it.
    let is_referred_to = |table: &&Table| old.tables.iter().any(|other| !same(&other.name, &table.name) && other.foreign_keys.iter().any(|key| same(&key.table, &table.name)));
    if !rebuilt.is_empty() || gone.iter().any(is_referred_to) {
        plan.script.push("PRAGMA foreign_keys = OFF;".to_owned());
    }
    let users = if rebuilt.is_empty() { Vec::new() } else { old.users_of(&rebuilt) };
    // A trigger goes with its table or view.
    let is_dropped_alone = |object: &&&Object| object.is_view || !rebuilt.iter().any(|table| same(table, &object.table)) && !users.iter().any(|other| other.is_view && same(&other.name, &object.table));
    plan.script.extend(users.iter().filter(is_dropped_alone).map(|object| format!("DROP {} {};", if object.is_view { "VIEW" } else { "TRIGGER" }, quote(&object.name))));
    plan.script.extend(dropped_indexes);
    plan.script.extend(creates);
    plan.script.extend(alters);
    plan.script.extend(gone.iter().map(|table| format!("DROP TABLE {};", quote(&table.name))));
    plan.script.extend(indexes);
    plan.script.extend(users.iter().map(|object| format!("{};", object.sql)));
    plan
}

/// The comparison of two schemas on its way.
struct Comparison<'a> {
    wishes: &'a Wishes,
    /// Which of the given values were asked for.
    used: Vec<bool>,
    plan: Plan,
    alters: Vec<String>,
    dropped_indexes: Vec<String>,
    indexes: Vec<String>,
    /// The names of the tables that are created anew.
    rebuilt: Vec<&'a str>,
}

impl<'a> Comparison<'a> {
    /// The value for the rows of `table` that was given for `column`.
    fn given(&mut self, table: &str, column: &str) -> Option<&'a str> {
        let is_it = |(name, _): &(String, String)| split(name).is_some_and(|name| same(name.0, table) && same(name.1, column));
        let position = self.wishes.defaults.iter().position(is_it)?;
        self.used[position] = true;
        Some(&self.wishes.defaults[position].1)
    }

    fn compare(&mut self, old: &'a Table, model: &Table, definition: &TableSchema) {
        let name = &old.name;
        // What `ALTER TABLE` cannot do on SQLite.
        let mut reasons: Vec<String> = Vec::new();
        let mut alters = Vec::new();
        let mut computed_adds = Vec::new();
        // The columns that a rebuild copies, and the SQL of their values.
        let mut copied: Vec<(String, String)> = Vec::new();
        let added: Vec<String> = model.columns.iter().filter(|column| old.column(&column.name).is_none()).map(|column| column.name.clone()).collect();

        // A computed column may read any other one, so it is added last.
        let (stored, computed): (Vec<_>, Vec<_>) = model.columns.iter().enumerate().partition(|(_, column)| column.computed.is_none());
        for (position, column) in stored.into_iter().chain(computed) {
            let full_name = format!("{name}.{}", column.name);
            let default = definition.default(position);
            let is_foreign = model.foreign_keys.iter().any(|key| contains(&key.columns, &column.name));
            if let Some(before) = old.column(&column.name) {
                let is_retyped = !column.sql_type.is_empty() && (Affinity::of(&before.sql_type) != Affinity::of(&column.sql_type) || column.key > 0 && before.key > 0 && old.is_rowid(before) != model.is_rowid(column));
                if is_retyped {
                    let or_none = |sql_type: &str| if sql_type.is_empty() { "no type".to_owned() } else { sql_type.to_owned() };
                    let (from, to) = (or_none(&before.sql_type), column.sql_type.clone());
                    self.plan.changes.push(format!("change the type of `{full_name}` from {from} to {to}"));
                    reasons.push(format!("change the type of `{}`", column.name));
                    let (is, becomes) = (Affinity::of(&before.sql_type), Affinity::of(&column.sql_type));
                    if is != becomes && !is.converts_to(becomes) && !self.wishes.allow_data_loss {
                        self.plan.problems.push(Problem::Conversion { table: name.clone(), column: column.name.clone(), from, to });
                    }
                }
                let quoted = quote(&column.name);
                if before.computed != column.computed {
                    let (change, reason) = match (&before.computed, &column.computed) {
                        (None, _) => ("make", "a computed column"),
                        (_, None) => ("make", "a column that is not computed"),
                        _ => ("change what is computed for", ""),
                    };
                    self.plan.changes.push(format!("{change} `{full_name}` {reason}").trim_end().to_owned());
                    reasons.push(format!("{change} `{}` {reason}", column.name).trim_end().to_owned());
                    if before.computed.is_none() && !self.wishes.allow_data_loss {
                        self.plan.problems.push(Problem::Calculated { table: name.clone(), column: column.name.clone() });
                    }
                }
                if column.default.is_some() && before.default.as_deref().map(plain) != column.default.as_deref().map(plain) {
                    self.plan.changes.push(format!("change the default of `{full_name}`"));
                    reasons.push(format!("change the default of `{}`", column.name));
                }
                if column.computed.is_some() {
                    continue;
                }
                // A key is never `NULL`.
                if before.not_null != column.not_null && before.key == 0 && column.key == 0 {
                    self.plan.changes.push(format!("make `{full_name}` {}", if column.not_null { "required" } else { "optional" }));
                    reasons.push(format!("make `{}` {}", column.name, if column.not_null { "required" } else { "optional" }));
                    if column.not_null {
                        match self.given(name, &column.name).or(default) {
                            Some(value) => {
                                copied.push((quoted.clone(), format!("IFNULL({quoted}, {value})")));
                                continue;
                            }
                            None => self.plan.problems.push(Problem::Value { table: name.clone(), column: column.name.clone(), reason: "a column that is NULL in some rows becomes required" }),
                        }
                    }
                }
                copied.push((quoted.clone(), quoted));
                continue;
            }

            self.plan.changes.push(format!("add column `{full_name}`"));
            if let Some((_, is_stored)) = column.computed {
                if is_stored {
                    reasons.push(format!("add `{}`, which is computed and stored", column.name));
                }
                computed_adds.push(format!("ALTER TABLE {} ADD {};", quote(name), definition.column_sql(position)));
                continue;
            }
            let given = self.given(name, &column.name);
            let natural = definition.zero(position).filter(|_| !is_foreign && default.is_none());
            let value = given.or(default).or(natural.filter(|_| column.not_null));
            if column.not_null && value.is_none() {
                let reason = if is_foreign { "a new required foreign key needs a row to refer to" } else { "a new required column has no value that fits every row" };
                self.plan.problems.push(Problem::Value { table: name.clone(), column: column.name.clone(), reason });
            }
            if let Some(value) = value {
                copied.push((quote(&column.name), value.to_owned()));
            }
            if column.key > 0 {
                continue;
            }
            match value {
                Some(_) if is_foreign => reasons.push(format!("add the foreign key `{}` with a value", column.name)),
                Some(value) if !is_constant(value) => reasons.push(format!("add `{}` with a calculated value", column.name)),
                Some(value) if default.is_some_and(|default| default != value) => reasons.push(format!("add `{}` with another value than its default", column.name)),
                value => {
                    let value = value.filter(|_| default.is_none());
                    let comment = if given.is_none() && value.is_some() { format!("-- The rows that exist get {} in {}.\n", value.unwrap_or_default(), quote(&column.name)) } else { String::new() };
                    let default = value.map_or_else(String::new, |value| format!(" DEFAULT {}", value.trim()));
                    alters.push(format!("{comment}ALTER TABLE {} ADD {}{default}{};", quote(name), definition.column_sql(position), definition.inline_references(position)));
                }
            }
        }

        alters.extend(computed_adds);

        // A computed column goes before those that it reads.
        let mut gone: Vec<&Column> = old.columns.iter().filter(|column| model.column(&column.name).is_none()).collect();
        gone.sort_by_key(|column| column.computed.is_none());
        let constraints: Vec<&Index> = old.indexes.iter().filter(|index| index.name.is_none()).collect();
        for column in &gone {
            self.plan.changes.push(format!("drop column `{name}.{}`", column.name));
            if !self.wishes.allow_data_loss {
                // A column of another type is hardly the same one.
                let is_alike = |name: &&String| model.column(name).is_some_and(|other| Affinity::of(&other.sql_type) == Affinity::of(&column.sql_type));
                self.plan.problems.push(Problem::DropColumn { table: name.clone(), column: column.name.clone(), added: added.iter().filter(is_alike).cloned().collect() });
            }
            let is_constrained = column.key > 0 || old.foreign_keys.iter().any(|key| contains(&key.columns, &column.name)) || constraints.iter().any(|index| index.columns.iter().any(|(other, _)| same(other, &column.name)));
            if is_constrained {
                reasons.push(format!("drop `{}`, which a constraint uses", column.name));
            }
            alters.push(format!("ALTER TABLE {} DROP COLUMN {};", quote(name), quote(&column.name)));
        }

        let (key, new_key) = (old.key(), model.key());
        if key.len() != new_key.len() || !key.iter().zip(&new_key).all(|(one, other)| same(one, other)) {
            self.plan.changes.push(format!("change the primary key of `{name}` from ({}) to ({})", key.join(", "), new_key.join(", ")));
            reasons.push("change the primary key".to_owned());
        }

        for (one, other, verb) in [(model, old, "add"), (old, model, "drop")] {
            for key in one.foreign_keys.iter().filter(|key| !other.foreign_keys.iter().any(|other| key.is_like(other))) {
                self.plan.changes.push(format!("{verb} foreign key `{name}` ({}) to `{}`", key.columns.join(", "), key.table));
                // A new column brings its foreign key, and one that is dropped has a reason of its own.
                let is_with_column = match key.columns.as_slice() {
                    [column] => if verb == "add" { contains(&added, column) } else { gone.iter().any(|gone| same(&gone.name, column)) },
                    _ => false,
                };
                if !is_with_column {
                    reasons.push(format!("{verb} a foreign key"));
                }
            }
        }

        for check in model.checks.iter().filter(|check| !old.has_check(check)) {
            let check_name = check.name.as_deref().unwrap_or_default();
            let verb = if old.checks.iter().any(|other| other.name.as_deref().is_some_and(|other| same(other, check_name))) { "change" } else { "add" };
            self.plan.changes.push(format!("{verb} check `{check_name}` of `{name}`"));
            reasons.push(format!("{verb} a check"));
        }
        for check_name in old.checks.iter().filter_map(|check| check.name.as_deref()) {
            if !model.checks.iter().any(|other| other.name.as_deref().is_some_and(|other| same(other, check_name))) {
                self.plan.changes.push(format!("drop check `{check_name}` of `{name}`"));
                reasons.push("drop a check".to_owned());
            }
        }

        let is_met = |index: &Index| constraints.iter().any(|constraint| constraint.is_like(index));
        for constraint in &constraints {
            if !model.indexes.iter().any(|index| constraint.is_like(index)) {
                let columns: Vec<&str> = constraint.columns.iter().map(|(column, _)| column.as_str()).collect();
                self.plan.changes.push(format!("drop the unique constraint of `{name}` ({})", columns.join(", ")));
                reasons.push("drop a unique constraint".to_owned());
            }
        }
        let is_kept = |index: &Index| !index.is_expressible || model.indexes.iter().any(|other| same_name(index, other) && index.is_like(other));
        let changed: Vec<&Index> = model.indexes.iter().filter(|index| !is_met(index) && !old.indexes.iter().any(|other| same_name(index, other) && index.is_like(other))).collect();
        for index in &changed {
            let verb = if old.indexes.iter().any(|other| same_name(index, other)) { "change" } else { "add" };
            self.plan.changes.push(format!("{verb} index `{}`", index.name.as_deref().unwrap_or_default()));
        }
        let mut dropped_indexes = Vec::new();
        for index in old.indexes.iter().filter(|index| index.name.is_some()) {
            let is_replaced = changed.iter().any(|other| same_name(index, other));
            if is_kept(index) && !is_replaced {
                continue;
            }
            let index_name = index.name.as_deref().unwrap_or_default();
            if !is_replaced {
                self.plan.changes.push(format!("drop index `{index_name}`"));
            }
            dropped_indexes.push(format!("DROP INDEX {};", quote(index_name)));
        }

        if reasons.is_empty() {
            self.dropped_indexes.extend(dropped_indexes);
            self.alters.extend(alters);
            self.indexes.extend(changed.iter().map(|index| format!("{};", index.sql)));
            return;
        }
        reasons.dedup();
        let parts = old.unknown_parts(model);
        if !parts.is_empty() {
            self.plan.problems.push(Problem::Rebuild { table: name.clone(), parts, reasons: reasons.clone() });
        }
        self.rebuilt.push(name);
        self.alters.push(rebuild(old, model, definition, &copied, &reasons));
        self.indexes.extend(definition.index_sql().iter().map(|sql| format!("{sql};")));
        let is_lost = |index: &&Index| !index.is_expressible && !changed.iter().any(|other| same_name(index, other)) && index.name.is_some();
        self.indexes.extend(old.indexes.iter().filter(is_lost).map(|index| format!("{};", index.sql)));
    }
}

fn same_name(one: &Index, other: &Index) -> bool {
    matches!((&one.name, &other.name), (Some(one), Some(other)) if same(one, other))
}

/// The statements that create `old` anew as `model`, with its rows, as SQLite recommends it.
fn rebuild(old: &Table, model: &Table, definition: &TableSchema, copied: &[(String, String)], reasons: &[String]) -> String {
    let temporary = format!("linqrs_new_{}", old.name);
    let (quoted, new) = (quote(&old.name), quote(&temporary));
    // Defaults are for rows that others insert, since `add` writes every column.
    let default = |position: usize| old.column(&model.columns[position].name).filter(|_| model.columns[position].default.is_none() && model.columns[position].computed.is_none()).and_then(|column| column.default.clone());
    let create = definition.script(&temporary, default);
    let (columns, values): (Vec<&str>, Vec<&str>) = copied.iter().map(|(column, value)| (column.as_str(), value.as_str())).unzip();
    let copy = format!("INSERT INTO {new} ({}) SELECT {} FROM {quoted};", columns.join(", "), values.join(", "));
    // Without it, a key that a deleted row has had would be given again.
    let sequence = if old.has_word("autoincrement") && model.has_word("autoincrement") {
        let text = |name: &str| format!("'{}'", name.replace('\'', "''"));
        let (new, old) = (text(&temporary), text(&old.name));
        format!("DELETE FROM sqlite_sequence WHERE name = {new};\nINSERT INTO sqlite_sequence (name, seq) SELECT {new}, seq FROM sqlite_sequence WHERE name = {old};\n")
    } else {
        String::new()
    };
    format!("-- {quoted} is created anew, to {}.\n{create}\n{copy}\n{sequence}DROP TABLE {quoted};\nALTER TABLE {new} RENAME TO {quoted};", reasons.join(" and ").replace('`', "\""))
}
