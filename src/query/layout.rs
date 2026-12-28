//! What a table consists of, for the databases on a server: from it come the statements that create the table, and those
//! that take it from one migration to the next.

use super::constraint::DeleteBehavior;
use super::schema::{Database, column_type, index_name, indexes, foreign_key_name, on_delete};
use super::table_name::{bare, qualified, split};
use super::{Dialect, EntityValues, MySql, Postgres, SqlServer};

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Layout {
    pub(crate) name: String,
    pub(crate) columns: Vec<Column>,
    pub(crate) key: Vec<String>,
    pub(crate) foreign_keys: Vec<Reference>,
    pub(crate) indexes: Vec<Indexed>,
    pub(crate) checks: Vec<Check>,
}

/// A table or view of a database.
#[cfg(any(feature = "db-sqlite", feature = "_async"))]
#[derive(Debug, Clone)]
pub struct Found {
    pub(crate) layout: Layout,
    /// The name of its schema also when the connection uses that one, or nothing where there are none.
    pub(crate) schema: String,
    pub(crate) is_view: bool,
    /// What an entity cannot declare, in words.
    pub(crate) left_out: Vec<String>,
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
                sql_type: match E::COLUMN_STORES.get(position).copied().unwrap_or_default() {
                    (_, true) => sql_type,
                    (store, false) => database.column_type(store, sql_type),
                }
                .to_owned(),
                is_required: !nullable,
                is_generated: E::GENERATED == [position],
                default: E::column_default(position).map(|default| database.default_sql(&default)),
                computed: E::COMPUTED.iter().find(|(computed, ..)| *computed == position).map(|(_, sql, is_stored)| ((*sql).to_owned(), *is_stored)),
            }
        };
        let reference = |key: &super::ForeignKey| Reference {
            name: foreign_key_name::<E>(key),
            columns: named(key.columns),
            table: database.table(key.principal.table),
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
        let mut layout = Layout {
            name: database.table(E::TABLE),
            columns: E::COLUMNS.iter().enumerate().map(column).collect(),
            key: named(E::KEY),
            foreign_keys: E::FOREIGN_KEYS.iter().map(reference).collect(),
            indexes: indexes::<E>().iter().map(index).collect(),
            checks: E::CHECKS.iter().map(|(name, condition)| Check { name: (*name).to_owned(), condition: (*condition).to_owned() }).collect(),
        };
        if matches!(database, Database::MySql | Database::SqlServer) {
            layout.shorten_keys();
        }
        if database == Database::SqlServer {
            layout.fit_sqlserver();
        }
        layout
    }

    /// Gives the columns of keys and indexes a type of limited length, as MySQL needs and Entity Framework does there.
    fn shorten_keys(&mut self) {
        let indexed = self.indexes.iter().flat_map(|index| index.columns.iter().map(|(name, _)| name));
        let names: Vec<&String> = self.key.iter().chain(self.foreign_keys.iter().flat_map(|key| &key.columns)).chain(indexed).collect();
        for column in self.columns.iter_mut().filter(|column| names.contains(&&column.name)) {
            match column.sql_type.as_str() {
                "longtext" => "varchar(255)".clone_into(&mut column.sql_type),
                "longblob" => "varbinary(255)".clone_into(&mut column.sql_type),
                "nvarchar(max)" => "nvarchar(450)".clone_into(&mut column.sql_type),
                "varbinary(max)" => "varbinary(900)".clone_into(&mut column.sql_type),
                _ => {}
            }
        }
    }

    /// What Entity Framework does there: a unique index leaves the rows out that have `NULL`, of which there could be only
    /// one, and `RESTRICT` is what a foreign key does without a word.
    fn fit_sqlserver(&mut self) {
        let optional: Vec<&String> = self.columns.iter().filter(|column| !column.is_required).map(|column| &column.name).collect();
        for index in self.indexes.iter_mut().filter(|index| index.is_unique && index.filter.is_none()) {
            let conditions: Vec<String> = index.columns.iter().filter(|(name, _)| optional.contains(&name)).map(|(name, _)| format!("{} IS NOT NULL", Database::SqlServer.quote(name))).collect();
            index.filter = (!conditions.is_empty()).then(|| conditions.join(" AND "));
        }
        self.foreign_keys.iter_mut().filter(|key| key.on_delete == "RESTRICT").for_each(|key| key.on_delete.clear());
    }

    /// What `CREATE TABLE` says of each column, and of the key and the checks.
    pub(crate) fn parts(&self, database: Database) -> Vec<String> {
        let key = format!("{} PRIMARY KEY", database.constraint(&format!("PK_{}", bare(&self.name))));
        let columns = self.columns.iter().map(|column| {
            let sql = database.column(column);
            if self.key == [column.name.as_str()] && database != Database::MySql { format!("{sql} {key}") } else { sql }
        });
        // MySQL has no name for the constraint of a column.
        let is_apart = self.key.len() > 1 || self.key.len() == 1 && database == Database::MySql;
        let key = is_apart.then(|| format!("{key} ({})", database.names(&self.key)));
        columns.chain(key).chain(self.checks.iter().map(|check| database.check(check))).collect()
    }
}

impl Database {
    pub(crate) fn quote(self, name: &str) -> String {
        match self {
            Database::Sqlite | Database::Postgres => Postgres.quote_identifier(name),
            Database::MySql => MySql.quote_identifier(name),
            Database::SqlServer => SqlServer.quote_identifier(name),
        }
    }

    pub(crate) fn has_schemas(self) -> bool {
        matches!(self, Database::Postgres | Database::SqlServer)
    }

    /// The name of a table as this database tells it apart: without its schema where there are none.
    pub(crate) fn table(self, name: &str) -> String {
        if self.has_schemas() { name.to_owned() } else { qualified(None, &bare(name)) }
    }

    /// Quotes the name of a table, with its schema.
    pub(crate) fn quote_table(self, name: &str) -> String {
        match split(name) {
            (Some(schema), table) if self.has_schemas() => format!("{}.{}", self.quote(&schema), self.quote(&table)),
            (_, table) => self.quote(&table),
        }
    }

    /// The statement that creates the schema of `table` unless it is there, if it has one.
    pub(crate) fn create_schema(self, table: &str) -> Option<String> {
        let schema = split(table).0.filter(|_| self.has_schemas())?;
        let text = |text: &str| text.replace('\'', "''");
        Some(match self {
            Database::SqlServer => format!("IF SCHEMA_ID(N'{}') IS NULL EXEC(N'CREATE SCHEMA {}')", text(&schema), text(&self.quote(&schema))),
            // `IF NOT EXISTS` needs the right to create schemas also when there is nothing to create.
            _ => {
                let body = format!("BEGIN IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = '{}') THEN CREATE SCHEMA {}; END IF; END", text(&schema), self.quote(&schema));
                format!("DO '{}'", text(&body))
            }
        })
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
        if let (Database::SqlServer, Some((computed, is_stored))) = (self, &column.computed) {
            // It has the type of the calculation.
            return sql + &format!(" AS ({computed})") + if *is_stored { " PERSISTED" } else { "" };
        }
        if !column.sql_type.is_empty() {
            sql += &format!(" {}", column.sql_type);
        }
        if let Some((computed, is_stored)) = &column.computed {
            // PostgreSQL before 18 only knows stored ones.
            let kind = if *is_stored || self == Database::Postgres { "STORED" } else { "VIRTUAL" };
            sql += &format!(" GENERATED ALWAYS AS ({computed}) {kind}");
        }
        if column.is_required {
            sql += " NOT NULL";
        } else if self == Database::SqlServer {
            // Without a word, the settings of the connection would decide.
            sql += " NULL";
        }
        if let Some(default) = &column.default {
            sql += &format!(" DEFAULT {default}");
        }
        if column.is_generated {
            sql += match self {
                Database::MySql => " AUTO_INCREMENT",
                Database::SqlServer => " IDENTITY",
                _ => " GENERATED BY DEFAULT AS IDENTITY",
            };
        }
        sql
    }

    pub(crate) fn check(self, check: &Check) -> String {
        format!("{} CHECK ({})", self.constraint(&check.name), check.condition)
    }

    #[cfg(any(feature = "db-sqlite", feature = "_async"))]
    pub(crate) fn add_key(self, table: &str, key: &[String]) -> String {
        format!("ALTER TABLE {} ADD {} PRIMARY KEY ({})", self.quote_table(table), self.constraint(&format!("PK_{}", bare(table))), self.names(key))
    }

    pub(crate) fn add_foreign_key(self, table: &str, key: &Reference) -> String {
        let on_delete = if key.on_delete.is_empty() { String::new() } else { format!(" ON DELETE {}", key.on_delete) };
        let (name, columns, principal) = (self.constraint(&key.name), self.names(&key.columns), self.names(&key.principal));
        format!("ALTER TABLE {} ADD {name} FOREIGN KEY ({columns}) REFERENCES {} ({principal}){on_delete}", self.quote_table(table), self.quote_table(&key.table))
    }

    pub(crate) fn create_index(self, table: &str, index: &Indexed) -> String {
        let columns: Vec<String> = index.columns.iter().map(|(name, descending)| self.quote(name) + if *descending { " DESC" } else { "" }).collect();
        let filter = index.filter.as_ref().map_or_else(String::new, |condition| format!(" WHERE {condition}"));
        format!("CREATE {}INDEX {} ON {} ({}){filter}", if index.is_unique { "UNIQUE " } else { "" }, self.quote(&index.name), self.quote_table(table), columns.join(", "))
    }
}
