//! The differences between the tables that generated migrations make and those of the model, for the databases on a
//! server.
//!
//! There is no server when a migration is generated, so each one says in comments what it changes, and all of them
//! together tell which tables there are, as the model snapshot of Entity Framework does. Two branches that change
//! different things have no conflict.

use super::changes::{Plan, Problem, Wishes, Written, is_constant, split};
use super::layout::{Check, Column, Indexed, Layout, Reference};
use super::schema::{Database, names as names_in};
use super::table_name::{bare, beside, split as split_schema};
use super::scaffold::{Model, check, leak, refused};
use super::{Migration, QueryError, TableSchema};

/// What the lines that tell the changes begin with.
const MARK: &str = "-- @ ";

const NOTE: &str = "-- What changed, for the next `migrations add`. Keep these lines:\n";

/// Quoted names have a case.
fn same(one: &str, other: &str) -> bool {
    one == other
}

fn contains(names: &[String], name: &str) -> bool {
    names.iter().any(|other| other == name)
}

/// The fields of a line.
fn joined<'a>(fields: impl IntoIterator<Item = &'a str>, separator: &str) -> String {
    let escaped = |field: &str| field.replace('\\', "\\\\").replace('\n', "\\n").replace('|', "\\|").replace(',', "\\,");
    fields.into_iter().map(escaped).collect::<Vec<_>>().join(separator)
}

/// The parts of `text` between the separators that are not escaped, still with their escapes.
fn parts(text: &str, separator: char) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut is_escaped = false;
    for ch in text.chars() {
        if ch == separator && !is_escaped {
            parts.push(String::new());
        } else if let Some(part) = parts.last_mut() {
            part.push(ch);
        }
        is_escaped = ch == '\\' && !is_escaped;
    }
    parts.iter().map(|part| part.trim().to_owned()).collect()
}

fn unescaped(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        plain.push(match ch {
            '\\' => match chars.next() {
                Some('n') => '\n',
                Some(other) => other,
                None => '\\',
            },
            ch => ch,
        });
    }
    plain
}

fn list(text: &str) -> Vec<String> {
    parts(text, ',').iter().map(|name| unescaped(name)).filter(|name| !name.is_empty()).collect()
}

fn names(names: &[String]) -> String {
    joined(names.iter().map(String::as_str), ", ")
}

/// A line that says what `table` has.
trait Noted: Sized + PartialEq {
    const KIND: &'static str;

    fn name(&self) -> &str;

    /// The fields after the name, escaped.
    fn write(&self) -> Vec<String>;

    /// Reads the fields after the name, still with their escapes.
    fn read(name: String, fields: &[String]) -> Option<Self>;

    fn of(table: &mut Layout) -> &mut Vec<Self>;

    fn line(&self, table: &str) -> String {
        let fields = [joined([table, self.name()], " | ")].into_iter().chain(self.write()).collect::<Vec<_>>().join(" | ");
        format!("{MARK}{} | {fields}\n", Self::KIND)
    }

    /// Puts what a line says into `table`.
    fn put(table: &mut Layout, fields: &[String]) -> Option<()> {
        let (name, fields) = fields.split_first()?;
        let new = Self::read(unescaped(name), fields)?;
        let all = Self::of(table);
        match all.iter().position(|old| same(old.name(), new.name())) {
            Some(position) => all[position] = new,
            None => all.push(new),
        }
        Some(())
    }
}

impl Noted for Column {
    const KIND: &'static str = "column";

    fn name(&self) -> &str {
        &self.name
    }

    fn write(&self) -> Vec<String> {
        let mut fields = vec![joined([self.sql_type.as_str()], "")];
        fields.extend(self.is_required.then(|| "required".to_owned()));
        fields.extend(self.is_generated.then(|| "generated".to_owned()));
        fields.extend(self.default.as_ref().map(|sql| format!("default {}", joined([sql.as_str()], ""))));
        fields.extend(self.computed.as_ref().map(|(sql, is_stored)| format!("{} {}", if *is_stored { "stored" } else { "computed" }, joined([sql.as_str()], ""))));
        fields
    }

    fn read(name: String, fields: &[String]) -> Option<Self> {
        let (sql_type, fields) = fields.split_first()?;
        let mut column = Column { name, sql_type: unescaped(sql_type), ..Column::default() };
        for field in fields {
            match field.split_once(' ') {
                None if field == "required" => column.is_required = true,
                None if field == "generated" => column.is_generated = true,
                Some(("default", sql)) => column.default = Some(unescaped(sql)),
                Some((kind @ ("stored" | "computed"), sql)) => column.computed = Some((unescaped(sql), kind == "stored")),
                _ => return None,
            }
        }
        Some(column)
    }

    fn of(table: &mut Layout) -> &mut Vec<Self> {
        &mut table.columns
    }
}

impl Noted for Reference {
    const KIND: &'static str = "foreign key";

    fn name(&self) -> &str {
        &self.name
    }

    fn write(&self) -> Vec<String> {
        vec![names(&self.columns), joined([self.table.as_str()], ""), names(&self.principal), self.on_delete.clone()]
    }

    fn read(name: String, fields: &[String]) -> Option<Self> {
        let [columns, table, principal, on_delete] = fields else {
            return None;
        };
        Some(Reference { name, columns: list(columns), table: unescaped(table), principal: list(principal), on_delete: on_delete.clone() })
    }

    fn of(table: &mut Layout) -> &mut Vec<Self> {
        &mut table.foreign_keys
    }
}

impl Noted for Indexed {
    const KIND: &'static str = "index";

    fn name(&self) -> &str {
        &self.name
    }

    fn write(&self) -> Vec<String> {
        let part = |names: &mut dyn Iterator<Item = &(String, bool)>| joined(names.map(|(name, _)| name.as_str()), ", ");
        let mut fields = vec![part(&mut self.columns.iter())];
        fields.extend(self.columns.iter().any(|(_, descending)| *descending).then(|| format!("descending {}", part(&mut self.columns.iter().filter(|(_, descending)| *descending)))));
        fields.extend(self.is_unique.then(|| "unique".to_owned()));
        fields.extend(self.filter.as_ref().map(|condition| format!("where {}", joined([condition.as_str()], ""))));
        fields
    }

    fn read(name: String, fields: &[String]) -> Option<Self> {
        let (columns, fields) = fields.split_first()?;
        let mut index = Indexed { name, is_unique: false, columns: list(columns).into_iter().map(|name| (name, false)).collect(), filter: None };
        for field in fields {
            match field.split_once(' ') {
                None if field == "unique" => index.is_unique = true,
                Some(("where", condition)) => index.filter = Some(unescaped(condition)),
                Some(("descending", columns)) => {
                    let columns = list(columns);
                    index.columns.iter_mut().for_each(|(name, descending)| *descending = contains(&columns, name));
                }
                _ => return None,
            }
        }
        Some(index)
    }

    fn of(table: &mut Layout) -> &mut Vec<Self> {
        &mut table.indexes
    }
}

impl Noted for Check {
    const KIND: &'static str = "check";

    fn name(&self) -> &str {
        &self.name
    }

    fn write(&self) -> Vec<String> {
        vec![joined([self.condition.as_str()], "")]
    }

    fn read(name: String, fields: &[String]) -> Option<Self> {
        let [condition] = fields else {
            return None;
        };
        Some(Check { name, condition: unescaped(condition) })
    }

    fn of(table: &mut Layout) -> &mut Vec<Self> {
        &mut table.checks
    }
}

fn find<'a>(tables: &'a [Layout], name: &str) -> Option<&'a Layout> {
    tables.iter().find(|table| same(&table.name, name))
}

/// Gives a table its new name, also where others refer to it.
fn rename_table(tables: &mut [Layout], from: &str, to: &str) {
    for table in tables {
        if same(&table.name, from) {
            to.clone_into(&mut table.name);
        }
        table.foreign_keys.iter_mut().filter(|key| same(&key.table, from)).for_each(|key| to.clone_into(&mut key.table));
    }
}

/// Gives a column its new name, also in keys and indexes.
fn rename_column(tables: &mut [Layout], table: &str, from: &str, to: &str) {
    let rename = |name: &mut String| {
        if same(name, from) {
            to.clone_into(name);
        }
    };
    for other in tables {
        if same(&other.name, table) {
            other.columns.iter_mut().for_each(|column| rename(&mut column.name));
            other.key.iter_mut().for_each(rename);
            other.foreign_keys.iter_mut().flat_map(|key| &mut key.columns).for_each(rename);
            other.indexes.iter_mut().flat_map(|index| &mut index.columns).for_each(|(name, _)| rename(name));
        }
        other.foreign_keys.iter_mut().filter(|key| same(&key.table, table)).flat_map(|key| &mut key.principal).for_each(rename);
    }
}

/// Makes the change that the fields of a line tell.
fn follow(tables: &mut Vec<Layout>, fields: &[String]) -> Option<()> {
    let [verb, name, fields @ ..] = fields else {
        return None;
    };
    let name = unescaped(name);
    match (verb.as_str(), fields) {
        ("rename table", [to]) => rename_table(tables, &name, &unescaped(to)),
        ("rename column", [from, to]) => rename_column(tables, &name, &unescaped(from), &unescaped(to)),
        ("table", []) if find(tables, &name).is_none() => tables.push(Layout { name, ..Layout::default() }),
        ("table", []) => {}
        ("drop table", []) => tables.retain(|table| !same(&table.name, &name)),
        (verb, fields) => {
            let table = tables.iter_mut().find(|table| same(&table.name, &name))?;
            let gone = |other: &str| matches!(fields, [name] if same(other, &unescaped(name)));
            match verb {
                "key" => table.key = list(fields.first()?),
                "column" => Column::put(table, fields)?,
                "foreign key" => Reference::put(table, fields)?,
                "index" => Indexed::put(table, fields)?,
                "check" => Check::put(table, fields)?,
                "drop column" => table.columns.retain(|column| !gone(&column.name)),
                "drop foreign key" => table.foreign_keys.retain(|key| !gone(&key.name)),
                "drop index" => table.indexes.retain(|index| !gone(&index.name)),
                "drop check" => table.checks.retain(|check| !gone(&check.name)),
                _ => return None,
            }
        }
    }
    Some(())
}

/// The tables that `migrations` make, as their comments tell.
fn replay(migrations: &[Migration]) -> Result<Vec<Layout>, String> {
    let mut tables = Vec::new();
    for migration in migrations {
        for line in migration.sql().lines().filter_map(|line| line.trim().strip_prefix(MARK.trim_end())) {
            follow(&mut tables, &parts(line, '|')).ok_or_else(|| format!("`{}` has a line that tells no change of the tables before it: {line}", migration.id()))?;
        }
    }
    Ok(tables)
}

/// The lines that lead from the items of one table to those of another.
fn notes<T: Noted>(old: Option<&Layout>, model: &Layout, items: impl Fn(&Layout) -> &[T], lines: &mut String) {
    let before = old.map_or(&[][..], &items);
    for item in before.iter().filter(|item| !items(model).iter().any(|other| same(other.name(), item.name()))) {
        *lines += &format!("{MARK}drop {} | {}\n", T::KIND, joined([model.name.as_str(), item.name()], " | "));
    }
    for item in items(model).iter().filter(|item| !before.contains(item)) {
        *lines += &item.line(&model.name);
    }
}

/// The lines that tell how the tables change.
fn note(old: &[Layout], model: &[Layout]) -> String {
    let mut lines = String::new();
    for table in old.iter().filter(|table| find(model, &table.name).is_none()) {
        lines += &format!("{MARK}drop table | {}\n", joined([table.name.as_str()], ""));
    }
    for table in model {
        let before = find(old, &table.name);
        if before.is_none() {
            lines += &format!("{MARK}table | {}\n", joined([table.name.as_str()], ""));
        }
        notes(before, table, |table| &table.columns[..], &mut lines);
        if before.map(|before| &before.key) != Some(&table.key) {
            lines += &format!("{MARK}key | {} | {}\n", joined([table.name.as_str()], ""), names(&table.key));
        }
        notes(before, table, |table| &table.foreign_keys[..], &mut lines);
        notes(before, table, |table| &table.indexes[..], &mut lines);
        notes(before, table, |table| &table.checks[..], &mut lines);
    }
    lines
}

/// Whether `sql` may read the column `name`.
fn reads(sql: &str, name: &str) -> bool {
    names_in(sql).contains(&name.to_lowercase())
}

/// Drops the checks, computed columns and indexes whose SQL reads a column that gets another name: that still has the old
/// one, and MySQL and SQL Server refuse the rename meanwhile. What the model has of them is created after it.
fn drop_readers(tables: &mut [Layout], name: &str, column: &str, database: Database, plan: &mut Plan) {
    let Some(table) = tables.iter_mut().find(|table| same(&table.name, name)) else {
        return;
    };
    // What reads such a computed column goes with it.
    let mut gone: Vec<String> = Vec::new();
    while let Some(computed) = table.columns.iter().find(|other| {
        let is_reader = |sql: &str| reads(sql, column) || gone.iter().any(|name| reads(sql, name));
        !contains(&gone, &other.name) && !same(&other.name, column) && other.computed.as_ref().is_some_and(|(sql, _)| is_reader(sql))
    }) {
        gone.insert(0, computed.name.clone());
    }
    let is_gone = |sql: &str| reads(sql, column) || gone.iter().any(|name| reads(sql, name));
    let mut drop = |kind: &str, item: &str, sql: String| {
        plan.changes.push(format!("drop {kind} `{item}` of `{name}`"));
        plan.notes += &format!("{MARK}drop {kind} | {}\n", joined([name, item], " | "));
        plan.script.push(sql);
    };
    table.indexes.retain(|index| {
        let is_kept = !index.filter.as_deref().is_some_and(is_gone) && !index.columns.iter().any(|(column, _)| contains(&gone, column));
        if !is_kept {
            drop(Indexed::KIND, &index.name, database.drop_index(name, &index.name));
        }
        is_kept
    });
    table.checks.retain(|check| {
        let is_kept = !is_gone(&check.condition);
        if !is_kept {
            drop(Check::KIND, &check.name, database.drop_check(name, &check.name));
        }
        is_kept
    });
    for computed in &gone {
        drop(Column::KIND, computed, format!("ALTER TABLE {} DROP COLUMN {}", database.quote_table(name), database.quote(computed)));
    }
    table.columns.retain(|column| !contains(&gone, &column.name));
}

/// Renames in `tables` what `wishes` says.
fn renames(tables: &mut [Layout], model: &[Layout], wishes: &Wishes, database: Database) -> Plan {
    let mut plan = Plan::default();
    let old = tables.to_vec();
    let mut renamed: Vec<(&str, &str)> = Vec::new();
    for (from, to) in wishes.renames.iter().filter(|(from, _)| find(&old, from).is_some()) {
        if find(model, to).is_none() {
            plan.problems.push(Problem::Wish(format!("the model has no table `{to}`, to which `{from}` is to be renamed.")));
        }
        renamed.push((from, to));
        plan.changes.push(format!("rename table `{from}` to `{to}`"));
        plan.renamed.push((to.clone(), from.clone()));
        plan.script.extend(database.rename_table(from, to));
        plan.notes += &format!("{MARK}rename table | {}\n", joined([from.as_str(), to.as_str()], " | "));
        rename_table(tables, from, to);
    }
    for (from, to) in wishes.renames.iter().filter(|(from, _)| find(&old, from).is_none()) {
        // The table may be given by its new name or by the one that it has had.
        let found = split(from).and_then(|(table, column)| {
            let table = renamed.iter().find(|(from, _)| same(from, table)).map_or(table, |(_, to)| to);
            find(tables, table)?.columns.iter().find(|other| same(&other.name, column)).map(|column| (table.to_owned(), column.name.clone()))
        });
        let Some((table, column)) = found else {
            plan.problems.push(Problem::Wish(format!("the migrations make no table or column `{from}`, which is to be renamed.")));
            continue;
        };
        if !find(model, &table).is_some_and(|model| model.columns.iter().any(|other| same(&other.name, to))) {
            plan.problems.push(Problem::Wish(format!("the model has no column `{table}.{to}`, to which `{from}` is to be renamed.")));
        }
        drop_readers(tables, &table, &column, database, &mut plan);
        plan.changes.push(format!("rename column `{table}.{column}` to `{to}`"));
        plan.renamed.push((format!("{table}.{to}"), column.clone()));
        plan.script.push(database.rename_column(&table, &column, to));
        plan.notes += &format!("{MARK}rename column | {}\n", joined([table.as_str(), column.as_str(), to.as_str()], " | "));
        rename_column(tables, &table, &column, to);
    }
    plan
}

/// The statements of a migration, in the order in which they can run.
#[derive(Default)]
struct Script {
    drop_foreign_keys: Vec<String>,
    /// What SQL Server needs to go before the columns do.
    drop_first: Vec<String>,
    drop_others: Vec<String>,
    create: Vec<String>,
    alter: Vec<String>,
    drop_columns: Vec<String>,
    drop_tables: Vec<String>,
    add: Vec<String>,
    add_foreign_keys: Vec<String>,
}

struct Comparison<'a> {
    database: Database,
    old: &'a [Layout],
    model: &'a [Layout],
    wishes: &'a Wishes,
    used: Vec<bool>,
    plan: Plan,
    script: Script,
    /// Tables and columns, or all with no name, whose foreign keys go before a change and come back after it.
    suspended: Vec<(String, String)>,
}

/// The tables of a model, each with the values for rows that exist in a new column.
type Target = (Layout, Vec<Option<String>>);

fn target_of(definition: &TableSchema) -> Target {
    let zeros = (0..definition.layout.columns.len()).map(|position| definition.zero(position).map(str::to_owned)).collect();
    (definition.layout.clone(), zeros)
}

/// The same for tables that are only known by their layout.
fn way_back(tables: &[Layout], database: Database) -> Vec<Target> {
    tables.iter().map(|table| (table.clone(), table.columns.iter().map(|column| Some(zero_of(database, &column.sql_type).to_owned())).collect())).collect()
}

/// A value of `sql_type` that stands for nothing, like the default of a type in .NET.
fn zero_of(database: Database, sql_type: &str) -> &'static str {
    let (name, size) = type_parts(sql_type);
    match name.trim_end_matches(" unsigned") {
        "tinyint" | "smallint" | "mediumint" | "integer" | "int" | "bigint" | "real" | "double precision" | "numeric" | "year" => "0",
        "float" | "bit" => "0",
        "boolean" => "FALSE",
        "uuid" | "uniqueidentifier" => "'00000000-0000-0000-0000-000000000000'",
        "varbinary" | "binary" if database == Database::SqlServer => "0x",
        "datetimeoffset" => "'0001-01-01 00:00:00 +00:00'",
        "char" if database == Database::MySql && size == [36] => "'00000000-0000-0000-0000-000000000000'",
        "date" => "'0001-01-01'",
        "timestamp without time zone" if database == Database::MySql => "'1970-01-01 00:00:01'",
        "timestamp without time zone" | "datetime" | "datetime2" => "'0001-01-01 00:00:00'",
        "timestamp with time zone" => "'0001-01-01 00:00:00+00'",
        "time without time zone" | "interval" => "'00:00:00'",
        "json" | "jsonb" => "'{}'",
        _ => "''",
    }
}

/// What takes `old` to the tables of `targets`, without those that are `excluded`.
fn plan(old: &[Layout], targets: &[Target], excluded: &[&str], wishes: &Wishes, database: Database) -> Plan {
    let is_excluded = |name: &str| excluded.iter().any(|other| same(&database.table(other), name));
    let (model, zeros): (Vec<Layout>, Vec<&Vec<Option<String>>>) = targets.iter().filter(|(table, _)| !is_excluded(&table.name)).map(|(table, zeros)| (table.clone(), zeros)).unzip();
    // One that is not managed any more stays as it is.
    let old: Vec<Layout> = old.iter().filter(|table| !is_excluded(&table.name)).cloned().collect();
    let mut comparison = Comparison { database, old: &old, model: &model, wishes, used: vec![false; wishes.defaults.len()], plan: Plan::default(), script: Script::default(), suspended: Vec::new() };
    let is_new = |sql: &String| !old.iter().any(|table| database.create_schema(&table.name).as_ref() == Some(sql));
    for sql in model.iter().filter_map(|table| database.create_schema(&table.name)).filter(is_new) {
        if !comparison.script.create.contains(&sql) {
            comparison.script.create.push(sql);
        }
    }
    for (table, zeros) in model.iter().zip(&zeros) {
        match find(&old, &table.name) {
            Some(before) => comparison.compare(before, table, zeros),
            None => {
                comparison.plan.changes.push(format!("create table `{}`", table.name));
                comparison.script.create.push(format!("CREATE TABLE {} (\n    {}\n)", database.quote_table(&table.name), table.parts(database).join(",\n    ")));
                comparison.script.add.extend(table.indexes.iter().map(|index| database.create_index(&table.name, index)));
                comparison.script.add_foreign_keys.extend(table.foreign_keys.iter().map(|key| database.add_foreign_key(&table.name, key)));
            }
        }
    }
    comparison.drop_tables();
    comparison.suspend();
    let Comparison { mut plan, used, script, .. } = comparison;
    for ((name, _), _) in wishes.defaults.iter().zip(used).filter(|(_, used)| !used) {
        plan.problems.push(Problem::Wish(format!("`{name}` is given a value for existing rows, but it is no column that is added or that becomes required.")));
    }
    let Script { drop_foreign_keys, drop_first, drop_others, create, alter, drop_columns, drop_tables, add, add_foreign_keys } = script;
    plan.script = [drop_foreign_keys, drop_first, drop_others, create, alter, drop_columns, drop_tables, add, add_foreign_keys].concat();
    plan.notes = note(&old, &model);
    plan
}

/// What `migrations` lack to make the tables of the model, in words.
pub(super) fn pending(model: &Model, migrations: &[Migration], database: Database) -> Result<Vec<String>, QueryError> {
    let old = replay(migrations).map_err(refused)?;
    Ok(plan(&old, &model.targets(database), model.excluded, &Wishes::default(), database).changes)
}

/// The changes since `migrations`, and the scripts for them.
pub(super) fn changes(model: &Model, migrations: &[Migration], wishes: &Wishes, for_command: bool, database: Database) -> Result<Written, QueryError> {
    let targets = model.targets(database);
    let layouts: Vec<Layout> = targets.iter().map(|(table, _)| table.clone()).collect();
    let old = replay(migrations).map_err(refused)?;
    let mut tables = old.clone();
    let renamed = renames(&mut tables, &layouts, wishes, database);
    check(&renamed, for_command)?;
    let changed = plan(&tables, &targets, model.excluded, wishes, database);
    check(&changed, for_command)?;

    let mut script = text_of(&[&renamed, &changed], database);
    let notes = renamed.notes.clone() + &changed.notes;
    if !notes.is_empty() {
        script += &format!("\n{NOTE}{notes}");
    }
    // Nothing is written that leads elsewhere.
    let mut all = migrations.to_vec();
    all.push(Migration::new("the new migration", leak(script.clone())));
    let left = pending(model, &all, database)?;
    if !left.is_empty() {
        return Err(refused(format!("the migration would not make these changes, so write it by hand: {}", left.join(", "))));
    }

    // The way back first undoes the changes, and then the renames.
    let back = Wishes::way_back(&renamed.renamed);
    let made = replay(&all).map_err(refused)?;
    let undone = plan(&made, &way_back(&tables, database), model.excluded, &Wishes::way_back(&[]), database);
    let mut restored = tables.clone();
    let unnamed = renames(&mut restored, &old, &back, database);
    // What read a column by its former name comes back last.
    let last = plan(&restored, &way_back(&old, database), model.excluded, &Wishes::way_back(&[]), database);
    let problems: Vec<String> = [&undone, &unnamed, &last].iter().flat_map(|plan| &plan.problems).map(|problem| problem.describe(for_command)).collect();
    let down = if problems.is_empty() { Ok(text_of(&[&undone, &unnamed, &last], database)) } else { Err(problems.join("\n")) };
    Ok(Written { changes: renamed.changes.into_iter().chain(changed.changes).collect(), script, down })
}

/// The statements of several plans. SQL Server reads all of a part at once, in which a column may not be there yet.
fn text_of(plans: &[&Plan], database: Database) -> String {
    let end = if database == Database::SqlServer { ";\nGO\n" } else { ";\n" };
    plans.iter().flat_map(|plan| &plan.script).map(|sql| format!("{sql}{end}")).collect()
}

impl Model {
    fn targets(&self, database: Database) -> Vec<Target> {
        self.tables.iter().map(|table| target_of(&table.for_database(database))).collect()
    }
}

impl<'a> Comparison<'a> {
    fn given(&mut self, table: &str, column: &str) -> Option<&'a str> {
        let is_it = |(name, _): &(String, String)| split(name).is_some_and(|name| same(name.0, table) && same(name.1, column));
        let position = self.wishes.defaults.iter().position(is_it)?;
        self.used[position] = true;
        Some(&self.wishes.defaults[position].1)
    }

    fn drop_tables(&mut self) {
        let (database, old, model) = (self.database, self.old, self.model);
        let added: Vec<String> = model.iter().filter(|table| find(old, &table.name).is_none()).map(|table| table.name.clone()).collect();
        for table in old.iter().filter(|table| find(model, &table.name).is_none()) {
            self.plan.changes.push(format!("drop table `{}`", table.name));
            if !self.wishes.allow_data_loss {
                self.plan.problems.push(Problem::DropTable { table: table.name.clone(), added: added.clone() });
            }
            // Two tables that go may refer to each other.
            let others = table.foreign_keys.iter().filter(|key| !same(&key.table, &table.name));
            self.script.drop_foreign_keys.extend(others.map(|key| database.drop_foreign_key(&table.name, &key.name)));
            self.script.drop_tables.push(format!("DROP TABLE {}", database.quote_table(&table.name)));
        }
    }

    /// Drops the foreign keys that stand in the way of a change, and adds them again.
    fn suspend(&mut self) {
        for table in self.old {
            for key in &table.foreign_keys {
                let is_concerned = self.suspended.iter().any(|(name, column)| {
                    let is_on = |table: &str, columns: &[String]| same(table, name) && (column.is_empty() || contains(columns, column));
                    is_on(&table.name, &key.columns) || is_on(&key.table, &key.principal)
                });
                let kept = find(self.model, &table.name).and_then(|table| table.foreign_keys.iter().find(|other| *other == key));
                if let (true, Some(kept)) = (is_concerned, kept) {
                    self.script.drop_foreign_keys.push(self.database.drop_foreign_key(&table.name, &key.name));
                    self.script.add_foreign_keys.push(self.database.add_foreign_key(&table.name, kept));
                }
            }
        }
    }

    fn compare(&mut self, old: &'a Layout, model: &'a Layout, zeros: &[Option<String>]) {
        let (database, name) = (self.database, &model.name);
        let table = database.quote_table(name);
        let is_foreign = |column: &Column| model.foreign_keys.iter().any(|key| contains(&key.columns, &column.name));
        let find_in = |columns: &'a [Column], name: &str| columns.iter().find(|column| same(&column.name, name));
        let added: Vec<String> = model.columns.iter().filter(|column| find_in(&old.columns, &column.name).is_none()).map(|column| column.name.clone()).collect();
        // A calculation cannot stay when a column changes that it may read.
        let is_changed = |before: &Column| before.computed.is_none() && find_in(&model.columns, &before.name).is_none_or(|column| !same_type(&before.sql_type, &column.sql_type) || column.computed.is_some());
        // SQL Server never lets a column that is there count, so that the table is made anew.
        let is_remade = database == Database::SqlServer && old.columns.iter().any(|before| before.computed.is_none() && !before.is_generated && find_in(&model.columns, &before.name).is_some_and(|column| column.is_generated));
        let recalculates = is_remade || old.columns.iter().any(is_changed);
        let mut touched: Vec<&str> = Vec::new();
        // Computed columns that are dropped and come back, with what drops them and others.
        let (mut replaced, mut computed_drops): (Vec<&str>, Vec<String>) = (Vec::new(), Vec::new());
        let is_rekeyed = old.key.len() != model.key.len() || !old.key.iter().zip(&model.key).all(|(one, other)| same(one, other));
        // MySQL only counts in a column that is a key at every moment.
        let counts_later = is_rekeyed && database == Database::MySql;
        let mut key_parts = Vec::new();
        let mut counted = Vec::new();

        let mut computed_adds = Vec::new();
        for (position, column) in model.columns.iter().enumerate() {
            let full_name = format!("{name}.{}", column.name);
            let quoted = database.quote(&column.name);
            let Some(before) = find_in(&old.columns, &column.name) else {
                self.plan.changes.push(format!("add column `{full_name}`"));
                if column.is_generated && counts_later {
                    key_parts.push(format!("ADD {}", database.column(column)));
                    continue;
                }
                let add = |column: &Column| format!("ALTER TABLE {table} ADD {}", database.column(column));
                if column.computed.is_some() {
                    computed_adds.push(add(column));
                    continue;
                }
                let given = self.given(name, &column.name);
                let is_way_back = self.wishes.is_way_back;
                let natural = zeros.get(position).cloned().flatten().filter(|_| (is_way_back || !is_foreign(column)) && column.default.is_none() && column.is_required && !column.is_generated);
                // MySQL takes the default of a long text only as an expression.
                let as_default = |value: &str| if database == Database::MySql { format!("({value})") } else { value.to_owned() };
                if column.is_required && given.is_none() && natural.is_none() && column.default.is_none() && !column.is_generated {
                    let reason = if is_foreign(column) { "a new required foreign key needs a row to refer to" } else { "a new required column has no value that fits every row" };
                    self.plan.problems.push(Problem::Value { table: name.clone(), column: column.name.clone(), reason });
                }
                match (given, natural) {
                    // The database reads the other columns only once this one is there.
                    (Some(value), _) if !is_constant(value) || column.default.is_some() => {
                        self.script.alter.push(add(&Column { is_required: false, default: None, ..column.clone() }));
                        self.script.alter.push(format!("UPDATE {table} SET {quoted} = {value}"));
                        self.script.alter.extend(database.alter_column(name, &Column { is_required: false, default: None, ..column.clone() }, column));
                    }
                    (Some(value), _) => self.script.alter.push(add(&Column { default: Some(as_default(value.trim())), ..column.clone() })),
                    (None, Some(value)) => {
                        let comment = format!("-- The rows that exist get {value} in {quoted}.\n");
                        self.script.alter.push(comment + &add(&Column { default: Some(as_default(&value)), ..column.clone() }));
                    }
                    (None, None) => self.script.alter.push(add(column)),
                }
                continue;
            };

            if before.computed.is_some() || column.computed.is_some() {
                let is_alike = match (&before.computed, &column.computed) {
                    (Some((sql, is_stored)), Some((new_sql, new_is_stored))) => sql == new_sql && (is_stored == new_is_stored || database == Database::Postgres),
                    _ => false,
                };
                let is_same = is_alike && same_type(&before.sql_type, &column.sql_type) && before.is_required == column.is_required;
                if !is_same || recalculates {
                    touched.push(&column.name);
                }
                if !is_same {
                    let (change, reason) = match (&before.computed, &column.computed) {
                        (None, _) => ("make", "a computed column"),
                        (_, None) => ("make", "a column that is not computed"),
                        _ => ("change what is computed for", ""),
                    };
                    self.plan.changes.push(format!("{change} `{full_name}` {reason}").trim_end().to_owned());
                    if before.computed.is_none() && !self.wishes.allow_data_loss {
                        self.plan.problems.push(Problem::Calculated { table: name.clone(), column: column.name.clone() });
                    }
                }
                match (&before.computed, &column.computed) {
                    // What is computed gives the values.
                    (Some((_, is_stored)), None) => {
                        if database == Database::MySql && !is_stored {
                            replaced.push(&column.name);
                        }
                        self.script.alter.extend(database.keep_computed(name, column, *is_stored));
                    }
                    _ if is_same && !recalculates => {}
                    _ => {
                        replaced.push(&column.name);
                        computed_drops.push(format!("ALTER TABLE {table} DROP COLUMN {quoted}"));
                        computed_adds.push(format!("ALTER TABLE {table} ADD {}", database.column(column)));
                    }
                }
                continue;
            }

            let mut is_altered = false;
            // What the rows without a value get before the column is required.
            let mut filled = None;
            if !same_type(&before.sql_type, &column.sql_type) {
                is_altered = true;
                let (from, to) = (before.sql_type.clone(), column.sql_type.clone());
                self.plan.changes.push(format!("change the type of `{full_name}` from {from} to {to}"));
                if !widens(&from, &to) && !self.wishes.allow_data_loss {
                    self.plan.problems.push(Problem::Conversion { table: name.clone(), column: column.name.clone(), from, to });
                }
                self.suspended.push((name.clone(), column.name.clone()));
            }
            if before.default != column.default {
                is_altered = true;
                let verb = match (&before.default, &column.default) {
                    (None, _) => "add",
                    (_, None) => "drop",
                    _ => "change",
                };
                self.plan.changes.push(format!("{verb} the default of `{full_name}`"));
            }
            if before.is_generated != column.is_generated {
                is_altered = true;
                self.plan.changes.push(format!("make `{full_name}` {}", if column.is_generated { "generated by the database" } else { "a value that the program gives" }));
            }
            if before.is_required != column.is_required {
                is_altered = true;
                self.plan.changes.push(format!("make `{full_name}` {}", if column.is_required { "required" } else { "optional" }));
                if column.is_required {
                    let zero = zeros.get(position).and_then(Option::as_deref).filter(|_| self.wishes.is_way_back);
                    match self.given(name, &column.name).or(column.default.as_deref()).or(zero) {
                        Some(value) => filled = Some(format!("UPDATE {table} SET {quoted} = {value} WHERE {quoted} IS NULL")),
                        None => self.plan.problems.push(Problem::Value { table: name.clone(), column: column.name.clone(), reason: "a column that is NULL in some rows becomes required" }),
                    }
                }
            }
            if !same_type(&before.sql_type, &column.sql_type) || (before.is_generated, before.is_required) != (column.is_generated, column.is_required) {
                touched.push(&column.name);
                if database == Database::SqlServer {
                    self.suspended.push((name.clone(), column.name.clone()));
                }
            }
            let mut before = before.clone();
            let mut column = column.clone();
            if counts_later && before.is_generated {
                let uncounted = Column { is_generated: false, ..before.clone() };
                self.script.drop_others.extend(database.alter_column(name, &before, &uncounted));
                before = uncounted;
            }
            if counts_later && column.is_generated {
                let uncounted = Column { is_generated: false, ..column.clone() };
                counted.extend(database.alter_column(name, &uncounted, &column));
                column = uncounted;
            }
            if is_altered && database == Database::MySql {
                self.suspended.push((name.clone(), column.name.clone()));
            }
            if let Some(update) = filled {
                // The value is one of the new type.
                let optional = Column { is_required: false, ..column.clone() };
                self.script.alter.extend(database.alter_column(name, &before, &optional));
                self.script.alter.push(update);
                self.script.alter.extend(database.alter_column(name, &optional, &column));
            } else if is_altered {
                self.script.alter.extend(database.alter_column(name, &before, &column));
            }
        }
        self.script.add.extend(computed_adds);

        for column in old.columns.iter().filter(|column| find_in(&model.columns, &column.name).is_none()) {
            self.plan.changes.push(format!("drop column `{name}.{}`", column.name));
            if !self.wishes.allow_data_loss {
                // A column of another type is hardly the same one.
                let is_alike = |name: &&String| find_in(&model.columns, name).is_some_and(|other| same_type(&other.sql_type, &column.sql_type));
                self.plan.problems.push(Problem::DropColumn { table: name.clone(), column: column.name.clone(), added: added.iter().filter(is_alike).cloned().collect() });
            }
            if counts_later && column.is_generated {
                self.script.drop_others.extend(database.alter_column(name, column, &Column { is_generated: false, ..column.clone() }));
            }
            touched.push(&column.name);
            let drop = format!("ALTER TABLE {table} DROP COLUMN {}", database.quote(&column.name));
            if column.computed.is_some() {
                computed_drops.push(drop);
            } else {
                self.script.drop_columns.extend((database == Database::SqlServer).then(|| database.drop_default(name, &column.name)));
                self.script.drop_columns.push(drop);
            }
        }
        let is_touched = |column: &String| is_remade || touched.iter().any(|name| same(name, column));
        if is_remade {
            self.suspended.push((name.clone(), String::new()));
            self.script.drop_columns.extend(database.remake(model));
        }
        if database == Database::SqlServer && !is_rekeyed && old.key.iter().any(is_touched) {
            self.script.drop_first.push(database.drop_key(name));
            let add = database.add_key(name, &model.key);
            if is_remade { self.script.drop_columns.push(add) } else { self.script.alter.push(add) }
        }
        // Indexes and checks go and come back when a column of theirs is made anew, and on SQL Server also when it changes.
        let changing: Vec<&str> = match database {
            _ if is_remade => old.columns.iter().map(|column| column.name.as_str()).collect(),
            Database::SqlServer => touched,
            _ => replaced,
        };
        let drops = if database == Database::SqlServer { &mut self.script.drop_first } else { &mut self.script.drop_others };
        for index in old.indexes.iter().filter(|index| model.indexes.contains(index) && index.reads_any(&changing)) {
            drops.push(database.drop_index(name, &index.name));
            self.script.add.push(database.create_index(name, index));
        }
        for check in old.checks.iter().filter(|check| model.checks.contains(check) && check.reads_any(&changing)) {
            drops.push(database.drop_check(name, &check.name));
            self.script.add.push(format!("ALTER TABLE {table} ADD {}", database.check(check)));
        }

        if is_rekeyed {
            self.plan.changes.push(format!("change the primary key of `{name}` from ({}) to ({})", old.key.join(", "), model.key.join(", ")));
            if database == Database::SqlServer {
                self.script.drop_first.push(database.drop_key(name));
            } else {
                self.script.drop_others.push(database.drop_key(name));
            }
            // The key is there before the columns of the old one go, and after those of the new one come.
            let add = database.add_key(name, &model.key);
            // A column that MySQL counts in comes in one statement with its key.
            let add = if key_parts.is_empty() { add } else { add.replacen(" ADD ", &format!(" {}, ADD ", key_parts.join(", ")), 1) };
            if is_remade { self.script.drop_columns.push(add) } else { self.script.alter.push(add) }
            self.script.alter.extend(counted);
            self.suspended.push((name.clone(), String::new()));
        }
        if database == Database::MySql {
            // A foreign key needs an index, and keeps it from being dropped.
            let gone = old.indexes.iter().filter(|index| !model.indexes.contains(index));
            self.suspended.extend(gone.flat_map(|index| &index.columns).map(|(column, _)| (name.clone(), column.clone())));
        } else {
            // Nor can a unique index go to whose columns a foreign key refers.
            let keys: Vec<&Reference> = self.old.iter().flat_map(|table| &table.foreign_keys).filter(|key| same(&key.table, name)).collect();
            let gone = old.indexes.iter().filter(|index| index.is_unique && !model.indexes.contains(index) && keys.iter().any(|key| index.columns.iter().map(|(column, _)| column).eq(&key.principal)));
            self.suspended.extend(gone.flat_map(|index| &index.columns).map(|(column, _)| (name.clone(), column.clone())));
        }


        self.compare_items(old, model, &changing, |table| &table.checks[..], |table, check| format!("ALTER TABLE {} ADD {}", database.quote_table(table), database.check(check)), Database::drop_check);
        self.compare_items(old, model, &changing, |table| &table.indexes[..], |table, index| database.create_index(table, index), Database::drop_index);
        self.compare_items(old, model, &changing, |table| &table.foreign_keys[..], |table, key| database.add_foreign_key(table, key), Database::drop_foreign_key);
        // They go once nothing reads them any more.
        self.script.drop_others.extend(computed_drops);
    }

    /// Checks, indexes or foreign keys, which are dropped and created and not changed. One with none of the columns
    /// that are `changing` may get another name instead.
    fn compare_items<T: Noted + Clone + Named>(&mut self, old: &Layout, model: &Layout, changing: &[&str], items: impl Fn(&Layout) -> &[T], add: impl Fn(&str, &T) -> String, drop: impl Fn(Database, &str, &str) -> String) {
        let (database, table) = (self.database, &model.name);
        let is_foreign_key = T::KIND == Reference::KIND;
        let has = |all: &[T], item: &T| all.iter().any(|other| same(other.name(), item.name()));
        let mut new: Vec<&T> = items(model).iter().filter(|item| !items(old).contains(item)).collect();
        for item in items(old).iter().filter(|item| !items(model).contains(item)) {
            // After a rename of its table or column, it only has another name.
            let renamed = new.iter().position(|other| !has(items(old), other) && item.is_like(other)).filter(|_| !has(items(model), item) && !item.reads_any(changing));
            if let Some((position, sql)) = renamed.and_then(|position| Some((position, database.rename(T::KIND, table, item.name(), new[position].name())?))) {
                self.plan.changes.push(format!("rename {} `{}` to `{}`", T::KIND, item.name(), new[position].name()));
                self.script.drop_others.push(sql);
                new.remove(position);
                continue;
            }
            if !has(items(model), item) {
                self.plan.changes.push(format!("drop {} `{}` of `{table}`", T::KIND, item.name()));
            }
            let sql = drop(database, table, item.name());
            let first = database == Database::SqlServer;
            if is_foreign_key { self.script.drop_foreign_keys.push(sql) } else if first { self.script.drop_first.push(sql) } else { self.script.drop_others.push(sql) }
        }
        for item in new {
            self.plan.changes.push(format!("{} {} `{}` of `{table}`", if has(items(old), item) { "change" } else { "add" }, T::KIND, item.name()));
            let sql = add(table, item);
            if is_foreign_key { self.script.add_foreign_keys.push(sql) } else { self.script.add.push(sql) }
        }
    }
}

/// What may be the same but for its name.
trait Named {
    fn is_like(&self, other: &Self) -> bool;

    /// Whether it has the column `name`, or SQL that may read it.
    fn reads(&self, name: &str) -> bool;

    fn reads_any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.reads(name))
    }
}

impl Named for Check {
    fn is_like(&self, other: &Self) -> bool {
        self.condition == other.condition
    }

    fn reads(&self, name: &str) -> bool {
        reads(&self.condition, name)
    }
}

impl Named for Indexed {
    fn is_like(&self, other: &Self) -> bool {
        Indexed { name: String::new(), ..self.clone() } == Indexed { name: String::new(), ..other.clone() }
    }

    fn reads(&self, name: &str) -> bool {
        self.columns.iter().any(|(column, _)| same(column, name)) || self.filter.as_deref().is_some_and(|sql| reads(sql, name))
    }
}

impl Named for Reference {
    fn is_like(&self, other: &Self) -> bool {
        Reference { name: String::new(), ..self.clone() } == Reference { name: String::new(), ..other.clone() }
    }

    fn reads(&self, name: &str) -> bool {
        contains(&self.columns, name)
    }
}

/// The name of a type without what is in parentheses, and that.
pub(super) fn type_parts(sql_type: &str) -> (String, Vec<u64>) {
    let lower = sql_type.to_lowercase();
    let (name, size) = match (lower.find('('), lower.find(')')) {
        (Some(open), Some(close)) if open < close => (format!("{} {}", &lower[..open], &lower[close + 1..]), lower[open + 1..close].split(',').filter_map(|part| part.trim().parse().ok()).collect()),
        _ => (lower.clone(), Vec::new()),
    };
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = match name.as_str() {
        "int" | "int4" => "integer",
        "int8" => "bigint",
        "int2" => "smallint",
        "decimal" => "numeric",
        "character varying" => "varchar",
        "character" => "char",
        "bool" => "boolean",
        "float8" => "double precision",
        "float4" => "real",
        "timestamp" => "timestamp without time zone",
        "timestamptz" => "timestamp with time zone",
        "double" => "double precision",
        "time" => "time without time zone",
        other => other,
    };
    (name.to_owned(), size)
}

fn same_type(one: &str, other: &str) -> bool {
    type_parts(one) == type_parts(other)
}

/// Whether every value of the type `from` is one of the type `to`.
fn widens(from: &str, to: &str) -> bool {
    let ((from, from_size), (to, to_size)) = (type_parts(from), type_parts(to));
    if from == to {
        return match (from_size.as_slice(), to_size.as_slice()) {
            (_, []) => true,
            ([from], [to]) => from <= to,
            // The digits before the point and after it.
            ([digits, scale], [new_digits, new_scale]) => scale <= new_scale && digits - scale.min(digits) <= new_digits - new_scale.min(new_digits),
            _ => false,
        };
    }
    let is_free = to_size.is_empty();
    match (from.as_str(), to.as_str()) {
        ("smallint", "integer" | "bigint" | "numeric" | "real" | "double precision" | "float") => is_free,
        ("integer", "bigint" | "numeric" | "double precision") | ("bigint", "numeric") | ("real" | "float", "double precision") | ("real", "float") => is_free,
        ("date", "timestamp without time zone" | "datetime" | "datetime2") => true,
        ("varbinary", "nvarchar") => false,
        (_, "nvarchar") => is_free,
        ("varchar" | "char", "varchar") => from_size.first().is_some_and(|from| to_size.first().is_none_or(|to| from <= to)) || is_free,
        ("bytea" | "longblob" | "varbinary" | "longtext", "text") | ("longblob" | "varbinary", "longtext") => false,
        ("varbinary", "longblob") | (_, "text" | "longtext") => true,
        _ => false,
    }
}

impl Database {
    fn rename_table(self, from: &str, to: &str) -> Vec<String> {
        let ((schema, old), (new_schema, new)) = (split_schema(from), split_schema(to));
        let (key, new_key) = (format!("PK_{old}"), format!("PK_{new}"));
        // It first gets its name where it is, and then moves with all that belongs to it.
        let renamed = beside(from, &new);
        let mut statements = Vec::new();
        if old != new && self == Database::SqlServer {
            statements.extend([self.rename_object(&self.quote_table(from), &new, ""), self.rename_object(&self.quote_table(&beside(from, &key)), &new_key, "")]);
        } else if old != new {
            statements.push(format!("ALTER TABLE {} RENAME TO {}", self.quote_table(from), self.quote(&new)));
            statements.extend((self != Database::MySql).then(|| format!("ALTER TABLE {} RENAME CONSTRAINT {} TO {}", self.quote_table(&renamed), self.quote(&key), self.quote(&new_key))));
        }
        if schema != new_schema {
            statements.extend(self.create_schema(to));
            statements.push(self.move_table(&renamed, new_schema.as_deref()));
        }
        statements
    }

    /// Gives a table another schema: `schema`, or the one that the connection uses.
    fn move_table(self, table: &str, schema: Option<&str>) -> String {
        let text = |text: &str| text.replace('\'', "''");
        let table = self.quote_table(table);
        match (self, schema) {
            (Database::SqlServer, Some(schema)) => format!("ALTER SCHEMA {} TRANSFER {table}", self.quote(schema)),
            (Database::SqlServer, None) => format!("DECLARE @move nvarchar(max) = N'ALTER SCHEMA ' + QUOTENAME(SCHEMA_NAME()) + N' TRANSFER {}'; EXEC(@move)", text(&table)),
            (_, Some(schema)) => format!("ALTER TABLE {table} SET SCHEMA {}", self.quote(schema)),
            (_, None) => format!("DO '{}'", text(&format!("BEGIN EXECUTE '{}' || quote_ident(current_schema()); END", text(&format!("ALTER TABLE {table} SET SCHEMA "))))),
        }
    }

    /// Gives a column, an index or another thing of SQL Server the name `to`, which is not quoted there.
    fn rename_object(self, from: &str, to: &str, kind: &str) -> String {
        let text = |text: &str| format!("N'{}'", text.replace('\'', "''"));
        format!("EXEC sp_rename {}, {}{}", text(from), text(to), if kind.is_empty() { String::new() } else { format!(", N'{kind}'") })
    }

    fn rename_column(self, table: &str, from: &str, to: &str) -> String {
        if self == Database::SqlServer {
            return self.rename_object(&format!("{}.{}", self.quote_table(table), self.quote(from)), to, "COLUMN");
        }
        format!("ALTER TABLE {} RENAME COLUMN {} TO {}", self.quote_table(table), self.quote(from), self.quote(to))
    }

    /// Drops the default of a column of SQL Server, whose name the server may have chosen.
    fn drop_default(self, table: &str, column: &str) -> String {
        let text = |text: &str| text.replace('\'', "''");
        let table = self.quote_table(table);
        format!(
            "DECLARE @drop nvarchar(max) = (SELECT N'ALTER TABLE {} DROP CONSTRAINT ' + QUOTENAME(name) FROM sys.default_constraints WHERE parent_object_id = OBJECT_ID(N'{0}') AND COL_NAME(parent_object_id, parent_column_id) = N'{}'); IF @drop IS NOT NULL EXEC(@drop)",
            text(&table),
            text(column)
        )
    }

    /// Makes a table of SQL Server anew with the columns of `model` that are not computed, and its rows.
    fn remake(self, model: &Layout) -> Vec<String> {
        let new = beside(&model.name, &format!("linqrs_new_{}", bare(&model.name)));
        let columns: Vec<&Column> = model.columns.iter().filter(|column| column.computed.is_none()).collect();
        let names = columns.iter().map(|column| self.quote(&column.name)).collect::<Vec<_>>().join(", ");
        let definitions = columns.iter().map(|column| self.column(column)).collect::<Vec<_>>().join(",\n    ");
        let (table, new_table) = (self.quote_table(&model.name), self.quote_table(&new));
        vec![
            format!("CREATE TABLE {new_table} (\n    {definitions}\n)"),
            format!("SET IDENTITY_INSERT {new_table} ON; INSERT INTO {new_table} ({names}) SELECT {names} FROM {table}; SET IDENTITY_INSERT {new_table} OFF"),
            format!("DROP TABLE {table}"),
            self.rename_object(&new_table, &bare(&model.name), ""),
        ]
    }

    /// The statement that only gives a check, an index or a foreign key another name, if there is one.
    fn rename(self, kind: &str, table: &str, from: &str, to: &str) -> Option<String> {
        if self == Database::SqlServer {
            let is_index = kind == Indexed::KIND;
            let from = if is_index { format!("{}.{}", self.quote_table(table), self.quote(from)) } else { self.quote_table(&beside(table, from)) };
            return Some(self.rename_object(&from, to, if is_index { "INDEX" } else { "" }));
        }
        if (self, kind) == (Database::Postgres, Indexed::KIND) {
            return Some(format!("ALTER INDEX {} RENAME TO {}", self.quote_table(&beside(table, from)), self.quote(to)));
        }
        let (from, to) = (self.quote(from), self.quote(to));
        if self == Database::MySql {
            return (kind == Indexed::KIND).then(|| format!("ALTER TABLE {} RENAME INDEX {from} TO {to}", self.quote_table(table)));
        }
        Some(format!("ALTER TABLE {} RENAME CONSTRAINT {from} TO {to}", self.quote_table(table)))
    }

    fn drop_foreign_key(self, table: &str, name: &str) -> String {
        let kind = if self == Database::MySql { "FOREIGN KEY" } else { "CONSTRAINT" };
        format!("ALTER TABLE {} DROP {kind} {}", self.quote_table(table), self.quote(name))
    }

    fn drop_check(self, table: &str, name: &str) -> String {
        let kind = if self == Database::MySql { "CHECK" } else { "CONSTRAINT" };
        format!("ALTER TABLE {} DROP {kind} {}", self.quote_table(table), self.quote(name))
    }

    fn drop_index(self, table: &str, name: &str) -> String {
        if matches!(self, Database::MySql | Database::SqlServer) { format!("DROP INDEX {} ON {}", self.quote(name), self.quote_table(table)) } else { format!("DROP INDEX {}", self.quote_table(&beside(table, name))) }
    }

    fn drop_key(self, table: &str) -> String {
        if self == Database::MySql {
            return format!("ALTER TABLE {} DROP PRIMARY KEY", self.quote_table(table));
        }
        format!("ALTER TABLE {} DROP CONSTRAINT {}", self.quote_table(table), self.quote(&format!("PK_{}", bare(table))))
    }

    /// Makes a computed column a common one with the values that it has.
    fn keep_computed(self, table: &str, column: &Column, is_stored: bool) -> Vec<String> {
        let before = Column { default: None, ..column.clone() };
        if self == Database::SqlServer {
            return self.replace_column(table, column);
        }
        if self == Database::MySql {
            let (table, new) = (self.quote_table(table), Column { name: format!("linqrs_new_{}", column.name), ..column.clone() });
            if is_stored {
                return vec![format!("ALTER TABLE {table} MODIFY COLUMN {}", self.column(column))];
            }
            // A column that is not stored has no values to keep.
            let (name, new_name) = (self.quote(&column.name), self.quote(&new.name));
            let copied = Column { is_required: false, default: None, ..new };
            return vec![
                format!("ALTER TABLE {table} ADD {}", self.column(&copied)),
                format!("UPDATE {table} SET {new_name} = {name}"),
                format!("ALTER TABLE {table} DROP COLUMN {name}"),
                format!("ALTER TABLE {table} CHANGE COLUMN {new_name} {}", self.column(column)),
            ];
        }
        let drop = format!("ALTER TABLE {} ALTER COLUMN {} DROP EXPRESSION", self.quote_table(table), self.quote(&column.name));
        [drop].into_iter().chain(self.alter_column(table, &before, column)).collect()
    }

    /// Puts a column of SQL Server in the place of the one of the same name, with the values of that.
    fn replace_column(self, table: &str, column: &Column) -> Vec<String> {
        let (table_name, name, new) = (self.quote_table(table), self.quote(&column.name), format!("linqrs_new_{}", column.name));
        let copied = Column { name: new.clone(), is_required: false, is_generated: false, default: None, ..column.clone() };
        let mut statements = vec![
            format!("ALTER TABLE {table_name} ADD {}", self.column(&copied)),
            format!("UPDATE {table_name} SET {} = {name}", self.quote(&new)),
            self.drop_default(table, &column.name),
            format!("ALTER TABLE {table_name} DROP COLUMN {name}"),
            self.rename_column(table, &new, &column.name),
        ];
        statements.extend(column.is_required.then(|| format!("ALTER TABLE {table_name} ALTER COLUMN {name} {} NOT NULL", column.sql_type)));
        statements.extend(column.default.as_ref().map(|default| format!("ALTER TABLE {table_name} ADD DEFAULT {default} FOR {name}")));
        statements
    }

    /// The statements that change `old` into `new`, which has the same name.
    fn alter_column(self, table: &str, old: &Column, new: &Column) -> Vec<String> {
        let (table_name, name) = (self.quote_table(table), self.quote(&new.name));
        if self == Database::SqlServer {
            if old.is_generated && !new.is_generated {
                return self.replace_column(table, new);
            }
            let is_changed = !same_type(&old.sql_type, &new.sql_type) || old.is_required != new.is_required;
            // One that is new may have got a default for the rows that were there.
            let drop = (is_changed || old.default != new.default).then(|| self.drop_default(table, &new.name));
            let alter = is_changed.then(|| format!("ALTER TABLE {table_name} ALTER COLUMN {name} {} {}", new.sql_type, if new.is_required { "NOT NULL" } else { "NULL" }));
            let default = new.default.as_ref().filter(|_| is_changed || old.default != new.default);
            return drop.into_iter().chain(alter).chain(default.map(|default| format!("ALTER TABLE {table_name} ADD DEFAULT {default} FOR {name}"))).collect();
        }
        if self == Database::MySql {
            return if old == new { Vec::new() } else { vec![format!("ALTER TABLE {table_name} MODIFY COLUMN {}", self.column(new))] };
        }
        let alter = |what: String| format!("ALTER TABLE {table_name} ALTER COLUMN {name} {what}");
        let mut statements = Vec::new();
        let is_retyped = !same_type(&old.sql_type, &new.sql_type);
        // The old default may be no value of the new type.
        if old.default.is_some() && (new.default.is_none() || is_retyped) {
            statements.push(alter("DROP DEFAULT".to_owned()));
        }
        if old.is_generated && !new.is_generated {
            statements.push(alter("DROP IDENTITY".to_owned()));
        }
        if is_retyped {
            statements.push(alter(format!("TYPE {} USING CAST({name} AS {})", new.sql_type, new.sql_type)));
        }
        if let Some(default) = new.default.as_ref().filter(|_| is_retyped || old.default != new.default) {
            statements.push(alter(format!("SET DEFAULT {default}")));
        }
        if old.is_required != new.is_required {
            statements.push(alter(if new.is_required { "SET NOT NULL" } else { "DROP NOT NULL" }.to_owned()));
        }
        if new.is_generated && !old.is_generated {
            statements.push(alter("ADD GENERATED BY DEFAULT AS IDENTITY".to_owned()));
            let text = |name: &str| format!("'{}'", name.replace('\'', "''"));
            // It counts on from the rows that exist.
            statements.push(format!("SELECT setval(pg_get_serial_sequence({}, {}), COALESCE(MAX({name}), 0) + 1, false) FROM {table_name}", text(&table_name), text(&new.name)));
        }
        statements
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_as_they_were_written() {
        let table = Layout {
            name: "a | b".into(),
            columns: vec![
                Column { name: "id".into(), sql_type: "bigint".into(), is_required: true, is_generated: true, default: None, computed: None },
                Column { name: "x, \\y".into(), sql_type: "numeric(10,2)".into(), is_required: false, is_generated: false, default: Some("'a | b\nc'".into()), computed: None },
                Column { name: "sum".into(), sql_type: "text".into(), is_required: true, is_generated: false, default: None, computed: Some(("\"id\" || ', '".into(), true)) },
            ],
            key: vec!["id".into(), "x, \\y".into()],
            foreign_keys: vec![Reference { name: "FK".into(), columns: vec!["x, \\y".into()], table: "a | b".into(), principal: vec!["id".into()], on_delete: "SET NULL".into() }],
            indexes: vec![Indexed { name: "IX".into(), is_unique: true, columns: vec![("sum".into(), false), ("x, \\y".into(), true)], filter: Some("a > 1".into()) }],
            checks: vec![Check { name: "CK".into(), condition: "a || b <> 'x'".into() }],
        };
        let other = Layout { name: "c".into(), columns: vec![Column { name: "id".into(), sql_type: "uuid".into(), ..Column::default() }], key: vec!["id".into()], ..Layout::default() };
        let sql = |old: &[Layout], new: &[Layout]| Migration::new("m", Box::leak(note(old, new).into_boxed_str()));
        let (one, both) = (vec![other.clone()], vec![other, table]);
        assert_eq!(replay(&[sql(&[], &both)]).unwrap(), both);
        assert_eq!(replay(&[sql(&[], &one), sql(&one, &both)]).unwrap(), both);
        assert_eq!(replay(&[sql(&[], &both), sql(&both, &one)]).unwrap(), one);
        assert!(note(&both, &both).is_empty());
        for line in ["-- @ column | nowhere | id | bigint", "-- @ colum | c | id | bigint", "-- @ column | c | id | bigint | requird", "-- @"] {
            assert!(replay(&[sql(&[], &one), Migration::new("wrong", line)]).unwrap_err().contains("wrong"), "{line}");
        }
    }

    #[test]
    fn types_that_hold_every_value() {
        for (from, to, expected) in [
            ("integer", "bigint", true),
            ("bigint", "integer", false),
            ("integer", "real", false),
            ("numeric(10,2)", "numeric(12,4)", true),
            ("numeric(10,2)", "numeric(10,4)", false),
            ("numeric(10, 2)", "numeric", true),
            ("varchar(10)", "character varying(20)", true),
            ("varchar(20)", "varchar(10)", false),
            ("text", "varchar(10)", false),
            ("uuid", "text", true),
            ("date", "timestamp", true),
            ("timestamp", "timestamp with time zone", false),
            ("int", "longtext", true),
            ("longtext", "varchar(255)", false),
            ("varchar(255)", "longtext", true),
            ("longblob", "longtext", false),
            ("float", "double", true),
            ("datetime(6)", "datetime(3)", false),
        ] {
            assert_eq!(widens(from, to), expected, "{from} to {to}");
        }
        assert!(same_type("INT", "integer") && same_type("numeric (10, 2)", "NUMERIC(10,2)") && !same_type("numeric(10,2)", "numeric"));
    }
}
