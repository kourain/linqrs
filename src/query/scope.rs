//! The names that qualify columns in SQL, for every translator of this crate.
//!
//! The query that a statement is about names its columns alone, as long as it reads one table. A
//! subquery in one of its expressions has names of its own for its tables, `t0`, `t1` and so on, and
//! qualifies every column: its own, and those of the queries around it, also when both read the same
//! table.

use super::Source;
use super::table_name::bare;

/// The names of a statement, and the query whose expressions are written now.
#[derive(Debug, Default)]
pub(crate) struct Scopes {
    /// How many of the names `t0`, `t1` and so on are given.
    aliases: usize,
    scopes: Vec<Scope>,
    now: Position,
}

/// The query that an expression belongs to, and where the expression stands.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Position {
    scope: Option<usize>,
    /// Whether it stands in a subquery of that query.
    is_inside: bool,
}

#[derive(Debug)]
struct Scope {
    names: Names,
    /// The query around a subquery.
    outer: Option<usize>,
}

#[derive(Debug)]
enum Names {
    /// The table that the statement is about.
    Table(&'static str),
    /// The subquery that the statement reads, by its number, which it gets when something needs it.
    Subquery(Option<usize>),
    /// `j0`, `j1` and so on, by the position in a join.
    Joined,
    /// The tables of a subquery in an expression: `t{first}`, `t{first + 1}` and so on.
    Numbered(usize),
}

impl Scopes {
    /// Starts a query that reads `source`, and returns the position to [`leave`](Self::leave) it for.
    /// `is_subquery` tells one in an expression of the query before it from one in its `FROM`, which
    /// sees the same queries around it.
    pub(crate) fn enter(&mut self, source: &Source, is_subquery: bool) -> Position {
        let outer = if is_subquery { self.now.scope } else { self.now.scope.and_then(|scope| self.scopes[scope].outer) };
        let names = match source {
            _ if outer.is_some() => {
                let first = self.aliases;
                self.aliases += source.tables();
                Names::Numbered(first)
            }
            Source::Table { name, alias: None, .. } => {
                self.aliases = self.aliases.max(first_alias_beside(&bare(name)));
                Names::Table(name)
            }
            Source::Subquery { alias: None, .. } | Source::Compound { .. } => Names::Subquery(None),
            _ => Names::Joined,
        };
        self.scopes.push(Scope { names, outer });
        let scope = Some(self.scopes.len() - 1);
        std::mem::replace(&mut self.now, Position { scope, is_inside: false })
    }

    /// Goes to the query around this one, for an expression that a subquery takes from it.
    pub(crate) fn outer(&mut self) -> Position {
        let outer = self.now.scope.and_then(|scope| self.scopes[scope].outer);
        let scope = Some(outer.expect("a query that uses the columns of another one is a subquery of it"));
        std::mem::replace(&mut self.now, Position { scope, is_inside: true })
    }

    pub(crate) fn leave(&mut self, before: Position) {
        self.now = before;
    }

    /// A new name: `t0`, `t1` and so on.
    pub(crate) fn alias(&mut self) -> String {
        self.aliases += 1;
        format!("t{}", self.aliases - 1)
    }

    /// What qualifies a column of the table at `position` of a join, or of the only table.
    pub(crate) fn qualifier(&mut self, position: Option<u8>) -> Option<String> {
        let is_alone = matches!(self.scopes[self.now.scope?].names, Names::Table(_) | Names::Subquery(_)) && !self.now.is_inside;
        (!is_alone).then(|| self.name(position))
    }

    /// The name after `AS` for the table at `position` of a join, or for the only one. The table that
    /// a statement is about keeps its own name.
    pub(crate) fn table(&mut self, position: Option<u8>) -> Option<String> {
        let keeps_name = self.now.scope.is_some_and(|scope| matches!(self.scopes[scope].names, Names::Table(_)));
        (!keeps_name).then(|| self.name(position))
    }

    fn name(&mut self, position: Option<u8>) -> String {
        let position = position.unwrap_or(0);
        let Some(scope) = self.now.scope else {
            return format!("j{position}");
        };
        match &mut self.scopes[scope].names {
            // The schema is not part of the name in an expression.
            Names::Table(name) => bare(name),
            Names::Subquery(number) => {
                let number = *number.get_or_insert_with(|| {
                    self.aliases += 1;
                    self.aliases - 1
                });
                format!("t{number}")
            }
            Names::Joined => format!("j{position}"),
            Names::Numbered(first) => format!("t{}", *first + usize::from(position)),
        }
    }
}

/// The first number whose name, and no later one, is that of `table`: a subquery beside the table `t0`
/// starts with `t1`. SQLite does not tell the case of names apart.
fn first_alias_beside(table: &str) -> usize {
    let number = table.strip_prefix(['t', 'T']).and_then(|number| number.parse::<usize>().ok());
    number.map_or(0, |number| number.saturating_add(1))
}
