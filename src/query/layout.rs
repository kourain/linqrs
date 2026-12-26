//! What a table consists of, for the databases on a server: from it come the statements that create the table, and those
//! that take it from one migration to the next.

use super::constraint::DeleteBehavior;
use super::schema::{Database, column_type, index_name, indexes, foreign_key_name, on_delete};
use super::{Dialect, EntityValues, Postgres, StoreType};

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Layout {
    pub(crate) name: String,
    pub(crate) columns: Vec<Column>,
    pub(crate) key: Vec<String>,
    pub(crate) foreign_keys: Vec<Reference>,
    pub(crate) indexes: Vec<Indexed>,
    pub(crate) checks: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Column {
    pub(crate) name: String,
    pub(crate) sql_type: String,
    pub(crate) is_required: bool,
    /// Whether the database counts its values.
    pub(crate) is_generated: bool,
    pub(crate) default: Option<String>,
    /// The SQL that calculates it, and whether the result is stored.
    pub(crate) computed: Option<(String, bool)>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Reference {
    pub(crate) name: String,
    pub(crate) columns: Vec<String>,
    pub(crate) table: String,
    pub(crate) principal: Vec<String>,
    /// What stands after `ON DELETE`, or nothing.
    pub(crate) on_delete: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Indexed {
    pub(crate) name: String,
    pub(crate) is_unique: bool,
    /// The columns, and whether each is in descending order.
    pub(crate) columns: Vec<(String, bool)>,
    pub(crate) filter: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Check {
    pub(crate) name: String,
    pub(crate) condition: String,
}

impl Layout {
    pub(crate) fn of<E: EntityValues>(database: Database) -> Self {
        let named = |positions: &[usize]| positions.iter().map(|&position| E::COLUMNS[position].to_owned()).collect::<Vec<_>>();
        let column = |(position, name): (usize, &&'static str)| {
            let (sql_type, nullable) = column_type::<E>(position);
            Column {
                name: (*name).to_owned(),
                sql_type: database.column_type(E::COLUMN_STORES.get(position).copied().unwrap_or(StoreType::Unknown), sql_type).to_owned(),
                is_required: !nullable,
                is_generated: E::GENERATED == [position],
                default: E::column_default(position).map(|default| database.default_sql(&default)),
                computed: E::COMPUTED.iter().find(|(computed, ..)| *computed == position).map(|(_, sql, is_stored)| ((*sql).to_owned(), *is_stored)),
            }
        };
        let reference = |key: &super::ForeignKey| Reference {
            name: foreign_key_name::<E>(key),
            columns: named(key.columns),
            table: key.principal.table.to_owned(),
            principal: key.principal.key.iter().map(|&position| key.principal.columns[position].to_owned()).collect(),
            on_delete: match on_delete::<E>(key) {
                DeleteBehavior::Cascade => "CASCADE",
                DeleteBehavior::SetNull => "SET NULL",
                DeleteBehavior::Restrict => "RESTRICT",
                DeleteBehavior::NoAction => "",
            }
            .to_owned(),
        };
        let index = |index: &super::Index| Indexed {
            name: index_name::<E>(index),
            is_unique: index.unique,
            columns: index.columns.iter().map(|position| (E::COLUMNS[*position].to_owned(), index.descending.contains(position))).collect(),
            filter: index.filter.map(str::to_owned),
        };
        Layout {
            name: E::TABLE.to_owned(),
            columns: E::COLUMNS.iter().enumerate().map(column).collect(),
            key: named(E::KEY),
            foreign_keys: E::FOREIGN_KEYS.iter().map(reference).collect(),
            indexes: indexes::<E>().iter().map(index).collect(),
            checks: E::CHECKS.iter().map(|(name, condition)| Check { name: (*name).to_owned(), condition: (*condition).to_owned() }).collect(),
        }
    }

    /// What `CREATE TABLE` says of each column, and of the key and the checks.
    pub(crate) fn parts(&self, database: Database) -> Vec<String> {
        let key = format!("{} PRIMARY KEY", database.constraint(&format!("PK_{}", self.name)));
        let columns = self.columns.iter().map(|column| {
            let sql = database.column(column);
            if self.key == [column.name.as_str()] { format!("{sql} {key}") } else { sql }
        });
        let key = (self.key.len() > 1).then(|| format!("{key} ({})", database.names(&self.key)));
        columns.chain(key).chain(self.checks.iter().map(|check| database.check(check))).collect()
    }
}

impl Database {
    pub(crate) fn quote(self, name: &str) -> String {
        match self {
            Database::Sqlite | Database::Postgres => Postgres.quote_identifier(name),
        }
    }

    /// The names, quoted, with commas.
    pub(crate) fn names(self, names: &[String]) -> String {
        names.iter().map(|name| self.quote(name)).collect::<Vec<_>>().join(", ")
    }

    fn constraint(self, name: &str) -> String {
        format!("CONSTRAINT {}", self.quote(name))
    }

    /// What `CREATE TABLE` and `ADD` say of a column.
    pub(crate) fn column(self, column: &Column) -> String {
        let mut sql = self.quote(&column.name);
        if !column.sql_type.is_empty() {
            sql += &format!(" {}", column.sql_type);
        }
        if let Some((computed, _)) = &column.computed {
            // PostgreSQL before 18 only knows stored ones.
            sql += &format!(" GENERATED ALWAYS AS ({computed}) STORED");
        }
        if column.is_required {
            sql += " NOT NULL";
        }
        if let Some(default) = &column.default {
            sql += &format!(" DEFAULT {default}");
        }
        if column.is_generated {
            sql += " GENERATED BY DEFAULT AS IDENTITY";
        }
        sql
    }

    pub(crate) fn check(self, check: &Check) -> String {
        format!("{} CHECK ({})", self.constraint(&check.name), check.condition)
    }

    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn add_key(self, table: &str, key: &[String]) -> String {
        format!("ALTER TABLE {} ADD {} PRIMARY KEY ({})", self.quote(table), self.constraint(&format!("PK_{table}")), self.names(key))
    }

    pub(crate) fn add_foreign_key(self, table: &str, key: &Reference) -> String {
        let on_delete = if key.on_delete.is_empty() { String::new() } else { format!(" ON DELETE {}", key.on_delete) };
        let (name, columns, principal) = (self.constraint(&key.name), self.names(&key.columns), self.names(&key.principal));
        format!("ALTER TABLE {} ADD {name} FOREIGN KEY ({columns}) REFERENCES {} ({principal}){on_delete}", self.quote(table), self.quote(&key.table))
    }

    pub(crate) fn create_index(self, table: &str, index: &Indexed) -> String {
        let columns: Vec<String> = index.columns.iter().map(|(name, descending)| self.quote(name) + if *descending { " DESC" } else { "" }).collect();
        let filter = index.filter.as_ref().map_or_else(String::new, |condition| format!(" WHERE {condition}"));
        format!("CREATE {}INDEX {} ON {} ({}){filter}", if index.is_unique { "UNIQUE " } else { "" }, self.quote(&index.name), self.quote(table), columns.join(", "))
    }
}
