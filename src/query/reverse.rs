//! Entities written from the tables of a database, like `dotnet ef dbcontext scaffold`.

// Only the servers are read with queries.
#![cfg_attr(not(feature = "_async"), allow(dead_code))]

use super::layout::{Check, Column, Found, Indexed, Layout, Reference};
use super::schema::Database;
use super::server_diff::type_parts;
use super::table_name::{self, qualified, split};
use super::{QueryError, StoreType, Value};

fn text(value: Option<&Value>) -> String {
    optional(value).unwrap_or_default()
}

fn optional(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Text(text) => Some(text.clone()),
        // MySQL has some texts of its catalog as bytes.
        Value::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

fn is_set(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(true))) || matches!(value, Some(Value::Int(number)) if *number != 0)
}

/// What separates the names of one text that a query returns.
const SEPARATOR: char = '\u{1f}';

fn list(value: Option<&Value>) -> Vec<String> {
    text(value).split(SEPARATOR).filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// The queries that tell what a database on a server consists of, for [`read`]: the columns, the constraints and the
/// indexes, all ordered by table.
pub(crate) fn queries(database: Database) -> [&'static str; 3] {
    match database {
        Database::MySql => [
            "SELECT c.table_name, c.column_name, c.column_type, c.is_nullable = 'NO', c.extra LIKE '%auto_increment%', \
                IF(c.column_default IS NULL, NULL, CONVERT(IF(c.extra LIKE '%DEFAULT_GENERATED%', c.column_default, IF(c.data_type LIKE '%char%' OR c.data_type LIKE '%text%' OR c.data_type IN ('enum', 'set', 'date', 'datetime', 'time', 'timestamp'), QUOTE(c.column_default), c.column_default)) USING utf8mb4)), \
                IF(c.generation_expression = '', NULL, CONVERT(c.generation_expression USING utf8mb4)), c.extra LIKE '%STORED%', t.table_type = 'VIEW', c.extra LIKE '%DEFAULT_GENERATED%' \
                FROM information_schema.columns c JOIN information_schema.tables t ON t.table_schema = c.table_schema AND t.table_name = c.table_name WHERE c.table_schema = DATABASE() ORDER BY c.table_name, c.ordinal_position",
            "SELECT k.table_name, k.constraint_name, IF(MAX(r.constraint_name) IS NULL, 'p', 'f'), GROUP_CONCAT(k.column_name ORDER BY k.ordinal_position SEPARATOR '\u{1f}'), MAX(k.referenced_table_name), \
                GROUP_CONCAT(k.referenced_column_name ORDER BY k.ordinal_position SEPARATOR '\u{1f}'), REPLACE(MAX(r.delete_rule), 'NO ACTION', ''), NULL \
                FROM information_schema.key_column_usage k LEFT JOIN information_schema.referential_constraints r ON r.constraint_schema = k.constraint_schema AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name \
                WHERE k.table_schema = DATABASE() AND (k.constraint_name = 'PRIMARY' OR r.constraint_name IS NOT NULL) GROUP BY k.table_name, k.constraint_name \
             UNION ALL SELECT t.table_name, t.constraint_name, 'c', '', NULL, NULL, NULL, CONVERT(c.check_clause USING utf8mb4) FROM information_schema.table_constraints t \
                JOIN information_schema.check_constraints c ON c.constraint_schema = t.constraint_schema AND c.constraint_name = t.constraint_name WHERE t.table_schema = DATABASE() AND t.constraint_type = 'CHECK' ORDER BY 1, 3, 2",
            "SELECT table_name, index_name, MIN(non_unique) = 0, GROUP_CONCAT(column_name ORDER BY seq_in_index SEPARATOR '\u{1f}'), GROUP_CONCAT(IF(collation = 'D', column_name, NULL) ORDER BY seq_in_index SEPARATOR '\u{1f}'), NULL, \
                COUNT(expression) = 0 AND COUNT(sub_part) = 0 AND MIN(index_type) = 'BTREE' FROM information_schema.statistics WHERE table_schema = DATABASE() AND index_name <> 'PRIMARY' GROUP BY table_name, index_name ORDER BY 1, 2",
        ],
        Database::SqlServer => [
            "SELECT CONCAT(SCHEMA_NAME(o.schema_id), NCHAR(31), o.name), c.name, \
                CASE WHEN y.name IN (N'nvarchar', N'nchar') THEN y.name + CASE c.max_length WHEN -1 THEN N'(max)' ELSE CONCAT(N'(', c.max_length / 2, N')') END \
                    WHEN y.name IN (N'varchar', N'char', N'varbinary', N'binary') THEN y.name + CASE c.max_length WHEN -1 THEN N'(max)' ELSE CONCAT(N'(', c.max_length, N')') END \
                    WHEN y.name IN (N'decimal', N'numeric') THEN CONCAT(y.name, N'(', c.precision, N',', c.scale, N')') \
                    WHEN y.name IN (N'datetime2', N'datetimeoffset', N'time') AND c.scale <> 7 THEN CONCAT(y.name, N'(', c.scale, N')') ELSE y.name END, \
                IIF(c.is_nullable = 0, 1, 0), c.is_identity, d.definition, k.definition, k.is_persisted, IIF(o.type = 'V', 1, 0), SCHEMA_NAME() \
                FROM sys.objects o JOIN sys.columns c ON c.object_id = o.object_id JOIN sys.types y ON y.user_type_id = c.system_type_id LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id \
                LEFT JOIN sys.computed_columns k ON k.object_id = c.object_id AND k.column_id = c.column_id WHERE o.type IN ('U', 'V') AND o.is_ms_shipped = 0 ORDER BY IIF(o.schema_id = SCHEMA_ID(), 0, 1), SCHEMA_NAME(o.schema_id), o.name, c.column_id",
            "SELECT CONCAT(SCHEMA_NAME(k.schema_id), NCHAR(31), OBJECT_NAME(k.parent_object_id)), k.name, 'p', (SELECT STRING_AGG(COL_NAME(x.object_id, x.column_id), NCHAR(31)) WITHIN GROUP (ORDER BY x.key_ordinal) FROM sys.index_columns x WHERE x.object_id = k.parent_object_id AND x.index_id = k.unique_index_id AND x.key_ordinal > 0), NULL, NULL, NULL, NULL \
                FROM sys.key_constraints k WHERE k.type = 'PK' \
             UNION ALL SELECT CONCAT(SCHEMA_NAME(f.schema_id), NCHAR(31), OBJECT_NAME(f.parent_object_id)), f.name, 'f', (SELECT STRING_AGG(COL_NAME(x.parent_object_id, x.parent_column_id), NCHAR(31)) WITHIN GROUP (ORDER BY x.constraint_column_id) FROM sys.foreign_key_columns x WHERE x.constraint_object_id = f.object_id), \
                CONCAT(OBJECT_SCHEMA_NAME(f.referenced_object_id), NCHAR(31), OBJECT_NAME(f.referenced_object_id)), (SELECT STRING_AGG(COL_NAME(x.referenced_object_id, x.referenced_column_id), NCHAR(31)) WITHIN GROUP (ORDER BY x.constraint_column_id) FROM sys.foreign_key_columns x WHERE x.constraint_object_id = f.object_id), \
                CASE f.delete_referential_action WHEN 1 THEN 'CASCADE' WHEN 2 THEN 'SET NULL' WHEN 3 THEN 'SET DEFAULT' ELSE '' END, NULL FROM sys.foreign_keys f \
             UNION ALL SELECT CONCAT(SCHEMA_NAME(c.schema_id), NCHAR(31), OBJECT_NAME(c.parent_object_id)), c.name, 'c', NULL, NULL, NULL, NULL, c.definition FROM sys.check_constraints c ORDER BY 1, 3, 2",
            "SELECT CONCAT(SCHEMA_NAME(o.schema_id), NCHAR(31), o.name), i.name, i.is_unique, (SELECT STRING_AGG(COL_NAME(x.object_id, x.column_id), NCHAR(31)) WITHIN GROUP (ORDER BY x.key_ordinal) FROM sys.index_columns x WHERE x.object_id = i.object_id AND x.index_id = i.index_id AND x.key_ordinal > 0), \
                (SELECT STRING_AGG(COL_NAME(x.object_id, x.column_id), NCHAR(31)) WITHIN GROUP (ORDER BY x.key_ordinal) FROM sys.index_columns x WHERE x.object_id = i.object_id AND x.index_id = i.index_id AND x.key_ordinal > 0 AND x.is_descending_key = 1), \
                i.filter_definition, IIF(i.type IN (1, 2) AND NOT EXISTS (SELECT 1 FROM sys.index_columns x WHERE x.object_id = i.object_id AND x.index_id = i.index_id AND x.is_included_column = 1), 1, 0) \
                FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id WHERE o.type = 'U' AND o.is_ms_shipped = 0 AND i.is_primary_key = 0 AND i.name IS NOT NULL ORDER BY 1, 2",
        ],
        _ => [
            "SELECT concat(n.nspname, chr(31), c.relname), a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull, a.attidentity <> '' OR COALESCE(pg_get_expr(d.adbin, d.adrelid), '') LIKE 'nextval(%', \
                CASE WHEN a.attgenerated = '' AND pg_get_expr(d.adbin, d.adrelid) NOT LIKE 'nextval(%' THEN pg_get_expr(d.adbin, d.adrelid) END, CASE WHEN a.attgenerated <> '' THEN pg_get_expr(d.adbin, d.adrelid) END, a.attgenerated = 's', c.relkind IN ('v', 'm'), current_schema()::text \
                FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
                WHERE n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%' AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition \
                AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend e WHERE e.classid = 'pg_catalog.pg_class'::regclass AND e.objid = c.oid AND e.deptype = 'e') ORDER BY n.nspname <> current_schema(), n.nspname, c.relname, a.attnum",
            "SELECT concat(n.nspname, chr(31), c.relname), k.conname::text, k.contype::text, (SELECT string_agg(a.attname, chr(31) ORDER BY o.place) FROM unnest(k.conkey) WITH ORDINALITY o(number, place) JOIN pg_catalog.pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = o.number), \
                CASE WHEN p.oid IS NOT NULL THEN concat(m.nspname, chr(31), p.relname) END, (SELECT string_agg(a.attname, chr(31) ORDER BY o.place) FROM unnest(k.confkey) WITH ORDINALITY o(number, place) JOIN pg_catalog.pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = o.number), \
                CASE k.confdeltype WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL' WHEN 'r' THEN 'RESTRICT' WHEN 'd' THEN 'SET DEFAULT' ELSE '' END, CASE WHEN k.contype = 'c' THEN pg_get_expr(k.conbin, k.conrelid) END \
                FROM pg_catalog.pg_constraint k JOIN pg_catalog.pg_class c ON c.oid = k.conrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace LEFT JOIN pg_catalog.pg_class p ON p.oid = k.confrelid LEFT JOIN pg_catalog.pg_namespace m ON m.oid = p.relnamespace \
                WHERE n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%' AND k.contype IN ('p', 'f', 'c') ORDER BY 1, 3, 2",
            "SELECT concat(n.nspname, chr(31), c.relname), i.relname::text, x.indisunique, (SELECT string_agg(a.attname, chr(31) ORDER BY o.place) FROM unnest(x.indkey::int2[]) WITH ORDINALITY o(number, place) JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = o.number WHERE o.place <= x.indnkeyatts), \
                (SELECT string_agg(a.attname, chr(31) ORDER BY o.place) FROM unnest(x.indkey::int2[], x.indoption::int2[]) WITH ORDINALITY o(number, flags, place) JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = o.number WHERE o.flags & 1 = 1), \
                pg_get_expr(x.indpred, x.indrelid), x.indexprs IS NULL AND x.indnatts = x.indnkeyatts AND m.amname = 'btree' FROM pg_catalog.pg_index x JOIN pg_catalog.pg_class c ON c.oid = x.indrelid JOIN pg_catalog.pg_class i ON i.oid = x.indexrelid \
                JOIN pg_catalog.pg_am m ON m.oid = i.relam JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname <> 'information_schema' AND n.nspname NOT LIKE 'pg\\_%' AND NOT x.indisprimary ORDER BY 1, 2",
        ],
    }
}

/// `sql` without the backslashes that MySQL puts before quotes, once.
fn unescaped(sql: &str) -> String {
    let mut plain = String::new();
    let mut chars = sql.chars();
    while let Some(ch) = chars.next() {
        plain.extend(if ch == '\\' { chars.next() } else { Some(ch) });
    }
    plain
}

/// The tables and views that the rows of the [`queries`] tell.
pub(crate) fn read(database: Database, rows: [Vec<Vec<Value>>; 3]) -> Vec<Found> {
    let [columns, constraints, indexes] = rows;
    // In its catalog, MySQL writes an expression like a text.
    let expression = |sql: String| if database == Database::MySql { unescaped(&sql) } else { sql };
    // Where there are schemas, their names come first, and only those that the connection does not use are written.
    let current = if database.has_schemas() { text(columns.first().and_then(|row| row.get(9))) } else { String::new() };
    let named = |value: Option<&Value>| {
        let name = text(value);
        let (schema, table) = name.split_once(SEPARATOR).unwrap_or(("", &name));
        qualified(Some(schema).filter(|schema| !schema.is_empty() && *schema != current), table)
    };
    let mut found: Vec<Found> = Vec::new();
    for row in &columns {
        let name = named(row.first());
        if found.last().is_none_or(|table| table.layout.name != name) {
            let schema = split(&name).0.unwrap_or_else(|| current.clone());
            found.push(Found { layout: Layout { name, ..Layout::default() }, schema, is_view: is_set(row.get(8)), left_out: Vec::new() });
        }
        if let Some(table) = found.last_mut() {
            if database == Database::SqlServer && text(row.get(2)) == "timestamp" {
                table.left_out.push(format!("the column `{}`, a `rowversion` that only the database writes", text(row.get(1))));
                continue;
            }
            table.layout.columns.push(Column {
                name: text(row.get(1)),
                sql_type: text(row.get(2)),
                is_required: is_set(row.get(3)),
                is_generated: is_set(row.get(4)),
                default: optional(row.get(5)).map(|sql| if is_set(row.get(9)) { expression(sql) } else { sql }),
                computed: optional(row.get(6)).map(|sql| (expression(sql), is_set(row.get(7)))),
            });
        }
    }
    for row in &constraints {
        let Some(table) = found.iter_mut().find(|table| table.layout.name == named(row.first())) else {
            continue;
        };
        let name = text(row.get(1));
        match text(row.get(2)).as_str() {
            "p" => table.layout.key = list(row.get(3)),
            "c" => table.layout.checks.push(Check { name, condition: expression(text(row.get(7))) }),
            _ => table.layout.foreign_keys.push(Reference { name, columns: list(row.get(3)), table: named(row.get(4)), principal: list(row.get(5)), on_delete: text(row.get(6)) }),
        }
    }
    for row in &indexes {
        let Some(table) = found.iter_mut().find(|table| table.layout.name == named(row.first())) else {
            continue;
        };
        let (name, descending) = (text(row.get(1)), list(row.get(4)));
        if is_set(row.get(6)) {
            let columns: Vec<(String, bool)> = list(row.get(3)).into_iter().map(|column| (column.clone(), descending.contains(&column))).collect();
            let is_unique = is_set(row.get(2));
            // A unique index has such a condition without a word there.
            let is_optional = |name: &str| table.layout.columns.iter().any(|column| column.name == name && !column.is_required);
            let own: Vec<String> = columns.iter().filter(|(name, _)| is_optional(name)).map(|(name, _)| format!("{} IS NOT NULL", database.quote(name))).collect();
            let is_own = |filter: &String| database == Database::SqlServer && is_unique && bare(filter) == own.join(" AND ");
            table.layout.indexes.push(Indexed { name, is_unique, columns, filter: optional(row.get(5)).filter(|filter| !is_own(filter)) });
        } else {
            table.left_out.push(format!("the index `{name}`"));
        }
    }
    found
}

/// A type of a field.
struct Kind {
    /// The Rust type, without `Option`.
    name: &'static str,
    /// Whether the database gives a field of this type the type that the column has.
    is_natural: bool,
    /// Whether the type has a `Default`, which stands for "not set" beside a default of the database.
    has_default: bool,
}

/// The Rust type for a column of `sql_type`.
fn kind_of(database: Database, column: &Column, is_indexed: bool) -> Kind {
    let (name, size) = type_parts(&column.sql_type);
    let has = |part: &str| name.contains(part);
    let (rust, store) = match (database, name.as_str()) {
        (Database::MySql, "tinyint") if size == [1] => ("bool", StoreType::Bool),
        (Database::Postgres, "timestamp with time zone") | (Database::MySql, "timestamp without time zone") => ("UtcDateTime", StoreType::Instant),
        (Database::MySql, "char") if size == [36] => ("Uuid", StoreType::Uuid),
        (_, "boolean") | (Database::SqlServer, "bit") => ("bool", StoreType::Bool),
        (Database::SqlServer, "tinyint") => ("u8", StoreType::Int16),
        (_, "smallint" | "tinyint") => ("i16", StoreType::Int16),
        (Database::Postgres | Database::MySql | Database::SqlServer, "integer" | "mediumint") => ("i32", StoreType::Int32),
        (Database::SqlServer, "datetimeoffset") => ("OffsetDateTime", StoreType::Instant),
        (Database::SqlServer, "datetime2" | "smalldatetime") => ("PlainDateTime", StoreType::DateTime),
        (Database::SqlServer, "money" | "smallmoney") => ("Decimal", StoreType::Decimal),
        (Database::SqlServer, "uniqueidentifier") => ("Uuid", StoreType::Uuid),
        (Database::SqlServer, "image") => ("Vec<u8>", StoreType::Blob),
        (_, "int unsigned") => ("u32", StoreType::Int64),
        (_, "bigint unsigned") => ("u64", StoreType::Int64),
        (_, "bigint") => ("i64", StoreType::Int64),
        (Database::MySql, "float") | (Database::Postgres | Database::SqlServer, "real") => ("f32", StoreType::Float32),
        (Database::SqlServer, "float") if size.first().is_some_and(|size| *size <= 24) => ("f32", StoreType::Float32),
        (_, "double precision" | "float") => ("f64", StoreType::Float64),
        (_, "numeric") => ("Decimal", StoreType::Decimal),
        (_, "text" | "varchar" | "char" | "longtext" | "nvarchar" | "nchar" | "ntext" | "xml") => ("String", StoreType::Text),
        (_, "bytea" | "longblob" | "blob" | "varbinary" | "binary") => ("Vec<u8>", StoreType::Blob),
        (_, "date") => ("Date", StoreType::Date),
        (_, "time without time zone") => ("Time", StoreType::Time),
        (_, "timestamp without time zone" | "datetime") => ("PlainDateTime", StoreType::DateTime),
        (_, "interval") => ("Duration", StoreType::Duration),
        (_, "uuid" | "guid") => ("Uuid", StoreType::Uuid),
        (_, "jsonb" | "json") => ("Json<serde_json::Value>", StoreType::Json),
        // SQLite takes any name for a type, and decides by its parts.
        (Database::Sqlite, _) if has("int") => ("i64", StoreType::Int64),
        (Database::Sqlite, _) if has("real") || has("floa") || has("doub") => ("f64", StoreType::Float64),
        (_, _) if has("blob") => ("Vec<u8>", StoreType::Blob),
        _ => ("String", StoreType::Text),
    };
    let on_sqlite = match store {
        StoreType::Int16 | StoreType::Int32 | StoreType::Int64 | StoreType::Bool => "INTEGER",
        StoreType::Float32 | StoreType::Float64 => "REAL",
        StoreType::Blob => "BLOB",
        _ => "TEXT",
    };
    let natural = match database.column_type(store, on_sqlite) {
        "longtext" if is_indexed => "varchar(255)",
        "longblob" if is_indexed => "varbinary(255)",
        "nvarchar(max)" if is_indexed && store == StoreType::Text => "nvarchar(450)",
        "varbinary(max)" if is_indexed => "varbinary(900)",
        natural => natural,
    };
    let has_default = !matches!(rust, "Date" | "Time" | "PlainDateTime" | "UtcDateTime" | "OffsetDateTime");
    Kind { name: rust, is_natural: natural.eq_ignore_ascii_case(&column.sql_type), has_default }
}

/// `BlogPosts` and `blog-posts` as `blog_posts`.
fn snake_case(name: &str) -> String {
    let mut snake = String::new();
    let chars: Vec<char> = name.chars().collect();
    for (index, &ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            if !snake.ends_with('_') {
                snake.push('_');
            }
            continue;
        }
        let after_small = index > 0 && (chars[index - 1].is_lowercase() || chars[index - 1].is_numeric());
        let before_small = index > 0 && chars[index - 1].is_uppercase() && chars.get(index + 1).is_some_and(|next| next.is_lowercase());
        if ch.is_uppercase() && (after_small || before_small) && !snake.ends_with('_') {
            snake.push('_');
        }
        snake.extend(ch.to_lowercase());
    }
    let snake = snake.trim_end_matches('_');
    if snake.is_empty() || snake.starts_with(|ch: char| ch.is_numeric()) { format!("_{snake}") } else { snake.to_owned() }
}

fn pascal_case(snake: &str) -> String {
    let word = |word: &str| {
        let mut chars = word.chars();
        chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
    };
    let name: String = snake.split('_').map(word).collect();
    if name.starts_with(|ch: char| ch.is_numeric()) || ["Self", "Option", "String", "Vec", "Json", "Table", "Entity", ""].contains(&name.as_str()) { format!("{name}Row") } else { name }
}

/// The name of one row of a table that is named for all of them.
fn singular(name: &str) -> String {
    for (plural, single) in [("ies", "y"), ("sses", "ss"), ("shes", "sh"), ("ches", "ch"), ("xes", "x"), ("zes", "z")] {
        if let Some(stem) = name.strip_suffix(plural).filter(|stem| stem.len() > 1) {
            return format!("{stem}{single}");
        }
    }
    match name.strip_suffix('s') {
        Some(stem) if !stem.is_empty() && !stem.ends_with(['s', 'u', 'i']) => stem.to_owned(),
        _ => name.to_owned(),
    }
}

/// `name` as it is written in a program.
fn ident(name: &str) -> String {
    const KEYWORDS: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "macro", "match", "mod",
        "move", "mut", "override", "priv", "pub", "ref", "return", "static", "struct", "trait", "true", "try", "type", "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
    ];
    if KEYWORDS.contains(&name) { format!("r#{name}") } else { name.to_owned() }
}

/// `text` as a literal of a program.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.escape_default().to_string().replace("\\'", "'"))
}

/// The SQL without the parentheses around all of it.
fn bare(sql: &str) -> &str {
    let sql = sql.trim();
    let Some(inside) = sql.strip_prefix('(').and_then(|sql| sql.strip_suffix(')')) else {
        return sql;
    };
    let mut depth = 0i32;
    let mut is_text = false;
    for ch in inside.chars() {
        match ch {
            '\'' => is_text = !is_text,
            '(' if !is_text => depth += 1,
            ')' if !is_text => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return sql;
        }
    }
    bare(inside)
}

/// The option of a field for the default `sql` of its column, or `None` where the program could not say "not set".
fn default_option(database: Database, sql: &str, kind: &Kind, is_optional: bool) -> Option<String> {
    let sql = bare(sql);
    // PostgreSQL tells the type of a literal.
    let literal = match (database, sql.rsplit_once("::")) {
        (Database::Postgres, Some((literal, name))) if !name.contains(['\'', '(']) => bare(literal),
        _ => sql,
    };
    let literal = match database {
        Database::MySql => literal.trim_start_matches("_utf8mb4"),
        Database::SqlServer => literal.strip_prefix('N').filter(|text| text.starts_with('\'')).unwrap_or(literal),
        _ => literal,
    };
    let number = literal.trim_matches('\'');
    let value = match kind.name {
        "bool" => match number.to_lowercase().as_str() {
            "true" | "1" => Some("true".to_owned()),
            "false" | "0" => Some("false".to_owned()),
            // `false` would be the value that is not set.
            _ if !is_optional => return None,
            _ => None,
        },
        "i16" | "i32" | "i64" | "u32" | "u64" => number.parse::<i128>().ok().map(|number| number.to_string()),
        "f32" | "f64" => number.parse::<f64>().ok().filter(|number| number.is_finite()).map(|number| format!("{number:?}")),
        "String" => {
            let inside = literal.strip_prefix('\'').and_then(|text| text.strip_suffix('\''));
            let has_escapes = database == Database::MySql;
            let plain = inside.map(|text| text.replace("''", if has_escapes { "\\'" } else { "\u{0}" }));
            let plain = plain.map(|text| if has_escapes { Some(unescaped(&text)) } else { (!text.contains('\'')).then(|| text.replace('\u{0}', "'")) });
            plain.flatten().map(|text| quoted(&text))
        }
        _ => None,
    };
    match value {
        Some(value) => Some(format!("default = {value}")),
        None if kind.has_default || is_optional => Some(format!("default_sql = {}", quoted(sql))),
        // Like `default(DateTime)` in Entity Framework, the first date stands for "not set".
        None if !["Time", "OffsetDateTime"].contains(&kind.name) => Some(format!("default_sql = {}, sentinel = {}::MIN", quoted(sql), kind.name)),
        None => None,
    }
}

/// What becomes one struct.
struct Written<'a> {
    found: &'a Found,
    name: String,
    /// The names of the fields that are columns.
    fields: Vec<String>,
}

/// Whether `wanted` names the table: alone, or after its schema and a dot.
fn is_named(table: &Found, wanted: &str) -> bool {
    let name = table_name::bare(&table.layout.name);
    wanted.eq_ignore_ascii_case(&name) || (!table.schema.is_empty() && wanted.eq_ignore_ascii_case(&format!("{}.{name}", table.schema)))
}

/// The program with an entity for each of `found` that `schemas` and `tables` name, or for all without any, and the
/// context `context`.
pub(crate) fn program(found: &[Found], database: Database, context: &str, schemas: &[&str], tables: &[&str]) -> Result<String, QueryError> {
    let refused = |reason: String| QueryError::database(reason);
    let is_name = |name: &str| name.starts_with(|ch: char| ch.is_alphabetic()) && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
    if !is_name(context) {
        return Err(refused(format!("`{context}` is no name for a context")));
    }
    if let Some(name) = tables.iter().find(|name| !found.iter().any(|table| is_named(table, name))) {
        return Err(refused(format!("the database has no table `{name}`")));
    }
    if let Some(name) = schemas.iter().find(|name| !found.iter().any(|table| table.schema.eq_ignore_ascii_case(name))) {
        return Err(refused(format!("the database has no tables in a schema `{name}`")));
    }
    let is_wanted = |table: &&Found| {
        let is_history = ["__linqrs_migrations", "__EFMigrationsHistory"].iter().any(|name| *name == table_name::bare(&table.layout.name));
        let is_all = schemas.is_empty() && tables.is_empty();
        !is_history && (is_all || schemas.iter().any(|schema| schema.eq_ignore_ascii_case(&table.schema)) || tables.iter().any(|name| is_named(table, name)))
    };
    let mut written: Vec<Written<'_>> = Vec::new();
    for found in found.iter().filter(is_wanted) {
        let base = pascal_case(&singular(&snake_case(&table_name::bare(&found.layout.name))));
        let is_taken = |name: &str| name == context || written.iter().any(|other| other.name == name);
        let name = (1..).map(|number| if number == 1 { base.clone() } else { format!("{base}{number}") }).find(|name| !is_taken(name)).unwrap_or(base);
        let mut fields: Vec<String> = Vec::new();
        for column in &found.layout.columns {
            let snake = snake_case(&column.name);
            // These cannot be the name of a field, not even with `r#`.
            let snake = if ["self", "super", "crate", "_"].contains(&snake.as_str()) { format!("{snake}_") } else { snake };
            let field = (1..).map(|number| if number == 1 { snake.clone() } else { format!("{snake}{number}") }).find(|name| !fields.contains(name)).unwrap_or_default();
            fields.push(field);
        }
        written.push(Written { found, name, fields });
    }

    // A struct cannot contain itself, but for a list.
    let mut contains: Vec<(usize, usize)> = Vec::new();
    let mut structs = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for (position, table) in written.iter().enumerate() {
        structs.push(entity(table, position, &written, database, &mut contains, &mut names));
    }
    let mut fields: Vec<String> = Vec::new();
    for table in &written {
        let base = snake_case(&table.name);
        let field = (1..).map(|number| if number == 1 { base.clone() } else { format!("{base}{number}") }).find(|name| !fields.contains(name)).unwrap_or_default();
        fields.push(field);
    }
    let tables: String = written.iter().zip(&fields).map(|(table, field)| format!("    pub {}: Table<{}, S>,\n", ident(field), table.name)).collect();
    let uses = |names_of: &[&'static str], path: &str| {
        let used: Vec<&str> = names_of.iter().copied().filter(|name| names.contains(name)).collect();
        match used.as_slice() {
            [] => String::new(),
            [one] => format!("use {path}::{one};\n"),
            used => format!("use {path}::{{{}}};\n", used.join(", ")),
        }
    };
    let json = if names.contains(&"Json<serde_json::Value>") { "Json, " } else { "" };
    let mut program = format!("use linqrs::query::{{DataSource, DbContext, Entity, {json}Table}};\n");
    program += &uses(&["Decimal"], "rust_decimal");
    program += &uses(&["Date", "Duration", "OffsetDateTime", "PlainDateTime", "Time", "UtcDateTime"], "time");
    program += &uses(&["Uuid"], "uuid");
    program += &format!("\n#[derive(DbContext)]\npub struct {context}<S: DataSource> {{\n{tables}}}\n");
    structs.iter().for_each(|entity| program += &format!("\n{entity}"));
    Ok(program)
}

/// Whether an entity can declare the foreign `key` to the table `principal`: it refers to the primary key, or to columns
/// without `NULL` that have a unique index.
fn is_declared(principal: &Layout, key: &Reference) -> bool {
    let is_whole = |index: &&Indexed| index.is_unique && index.filter.is_none() && index.columns.iter().map(|(name, _)| name).eq(&key.principal);
    let is_required = || key.principal.iter().all(|name| principal.columns.iter().any(|column| column.name == *name && column.is_required));
    key.on_delete != "SET DEFAULT" && (principal.key == key.principal || (is_required() && principal.indexes.iter().any(|index| is_whole(&index))))
}

/// The struct of one table.
fn entity(table: &Written<'_>, position: usize, all: &[Written<'_>], database: Database, contains: &mut Vec<(usize, usize)>, names: &mut Vec<&'static str>) -> String {
    let layout = &table.found.layout;
    let field_of = |column: &String| layout.columns.iter().position(|other| other.name == *column).map_or_else(|| column.clone(), |position| table.fields[position].clone());
    let fields_of = |columns: &[String]| columns.iter().map(&field_of).collect::<Vec<_>>();
    let mut notes: Vec<String> = table.found.left_out.iter().map(|part| format!("// Left out: {part}.\n")).collect();
    let (schema, own_name) = split(&layout.name);
    let mut options = vec![format!("{} = {}", if table.found.is_view { "view" } else { "table" }, quoted(&own_name))];
    options.extend(schema.map(|schema| format!("schema = {}", quoted(&schema))));
    let mut of_field: Vec<Vec<String>> = vec![Vec::new(); layout.columns.len()];
    let place = |column: &str| layout.columns.iter().position(|other| other.name == column);
    let is_indexed = |column: &str| {
        let in_index = layout.indexes.iter().any(|index| index.columns.iter().any(|(name, _)| name == column));
        in_index || layout.key.iter().any(|name| name == column) || layout.foreign_keys.iter().any(|key| key.columns.iter().any(|name| name == column))
    };
    let kinds: Vec<Kind> = layout.columns.iter().map(|column| kind_of(database, column, is_indexed(&column.name))).collect();

    // The key is the field `id` unless another one is marked.
    if !(matches!(layout.key.as_slice(), [key] if field_of(key) == "id")) {
        layout.key.iter().filter_map(|column| place(column)).for_each(|position| of_field[position].push("key".to_owned()));
    }
    if let ([key], []) = (layout.key.as_slice(), layout.foreign_keys.iter().filter(|key| key.columns == layout.key).collect::<Vec<_>>().as_slice())
        && let Some(column) = layout.columns.iter().zip(&kinds).find(|(column, kind)| column.name == *key && !column.is_generated && kind.name.starts_with(['i', 'u']))
    {
        notes.push(format!("// The database does not generate `{}`, but `add` leaves it out when it is 0.\n", column.0.name));
    }

    // Foreign keys, and what they lead to.
    let mut navigations = Vec::new();
    let mut declared: Vec<&Reference> = Vec::new();
    for key in &layout.foreign_keys {
        let Some((principal, target)) = all.iter().enumerate().find(|(_, other)| other.found.layout.name == key.table).filter(|(_, other)| is_declared(&other.found.layout, key)) else {
            notes.push(format!("// The foreign key `{}` to `{}` is left out: it needs an entity with its columns as the key, or as a unique index without an `Option`.\n", key.name, key.table));
            continue;
        };
        let principal_fields: Vec<String> = if target.found.layout.key == key.principal {
            Vec::new()
        } else {
            let field = |column: &String| target.found.layout.columns.iter().zip(&target.fields).find(|(other, _)| other.name == *column).map(|(_, field)| field.clone());
            key.principal.iter().filter_map(field).collect()
        };
        declared.push(key);
        let is_optional = key.columns.iter().any(|column| place(column).is_some_and(|position| !layout.columns[position].is_required));
        let on_delete = match key.on_delete.as_str() {
            "CASCADE" if is_optional => ", on_delete = Cascade",
            "SET NULL" => ", on_delete = SetNull",
            "RESTRICT" => ", on_delete = Restrict",
            "" if !is_optional => ", on_delete = NoAction",
            _ => "",
        };
        let is_named = key.name != format!("FK_{own_name}_{}_{}", table_name::bare(&key.table), key.columns.join("_"));
        match key.columns.as_slice() {
            [column] if !is_named => {
                let principal_key = principal_fields.first().map(|field| format!(", principal_key = {}", ident(field))).unwrap_or_default();
                of_field[place(column).unwrap_or(0)].push(format!("foreign_key = {}{principal_key}{on_delete}", target.name));
            }
            columns => {
                let name = if is_named { format!(", name = {}", quoted(&key.name)) } else { String::new() };
                let fields: Vec<String> = principal_fields.iter().map(|field| ident(field)).collect();
                let principal_key = if fields.is_empty() { String::new() } else { format!(", principal_key({})", fields.join(", ")) };
                options.push(format!("foreign_key({}, references = {}{principal_key}{on_delete}{name})", fields_of(columns).join(", "), target.name));
            }
        }
        // Between two entities with two foreign keys, a navigation would not tell which one it follows.
        let is_only = layout.foreign_keys.iter().filter(|other| other.table == key.table).count() == 1;
        if let ([column], true) = (key.columns.as_slice(), is_only && principal != position) {
            let end = format!("_{}", principal_fields.first().map_or("id", String::as_str));
            let name = field_of(column).strip_suffix(&end).unwrap_or_default().to_owned();
            if !name.is_empty() && !table.fields.contains(&name) && !reaches(contains, principal, position) {
                contains.push((position, principal));
                navigations.push(format!("    pub {}: Option<{}>,\n", ident(&name), target.name));
            }
        }
    }
    for (other_position, other) in all.iter().enumerate().filter(|(other, _)| *other != position) {
        let mut keys = other.found.layout.foreign_keys.iter().filter(|key| key.table == layout.name);
        let (Some(key), None) = (keys.next(), keys.next()) else {
            continue;
        };
        let other_layout = &other.found.layout;
        let is_one = other_layout.key == key.columns || other_layout.indexes.iter().any(|index| index.is_unique && index.columns.iter().map(|(name, _)| name).eq(&key.columns));
        let name = snake_case(&table_name::bare(&other_layout.name));
        if is_declared(layout, key) && !is_one && !table.found.is_view && !table.fields.contains(&name) && name != snake_case(&other.name) && other_position != position {
            navigations.push(format!("    pub {}: Vec<{}>,\n", ident(&name), other.name));
        }
    }

    for index in &layout.indexes {
        let columns: Vec<String> = index.columns.iter().map(|(name, _)| name.clone()).collect();
        let default_name = format!("IX_{own_name}_{}", columns.join("_"));
        let is_plain = index.name == default_name && index.filter.is_none() && index.columns.iter().all(|(_, descending)| !descending);
        let covers = |others: &[String]| others.starts_with(&columns);
        let is_alone = !covers(&layout.key) && !layout.indexes.iter().any(|other| other.name != index.name && covers(&other.columns.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>()));
        // Each foreign key has an index without a word.
        if is_plain && !index.is_unique && is_alone && declared.iter().any(|key| key.columns == columns) {
            continue;
        }
        let verb = if index.is_unique { "unique" } else { "index" };
        if let ([column], true) = (columns.as_slice(), is_plain) {
            of_field[place(column).unwrap_or(0)].push(verb.to_owned());
            continue;
        }
        let mut parts: Vec<String> = index.columns.iter().map(|(name, descending)| if *descending { format!("descending({})", field_of(name)) } else { field_of(name) }).collect();
        parts.extend((index.name != default_name).then(|| format!("name = {}", quoted(&index.name))));
        parts.extend(index.filter.as_ref().map(|filter| format!("filter = {}", quoted(bare(filter)))));
        options.push(format!("{verb}({})", parts.join(", ")));
    }
    options.extend(layout.checks.iter().map(|check| format!("check({}, {})", quoted(&check.name), quoted(bare(&check.condition)))));

    let mut body = String::new();
    for (position, column) in layout.columns.iter().enumerate() {
        let (field, kind) = (&table.fields[position], &kinds[position]);
        let is_optional = !column.is_required && !layout.key.contains(&column.name);
        let mut attributes = Vec::new();
        attributes.extend((*field != column.name).then(|| format!("column = {}", quoted(&column.name))));
        attributes.append(&mut of_field[position]);
        attributes.extend((!kind.is_natural && !table.found.is_view).then(|| format!("sql_type = {}", quoted(&column.sql_type))));
        if let Some((sql, is_stored)) = &column.computed {
            attributes.push(format!("computed = {}", quoted(bare(sql))));
            attributes.extend(is_stored.then(|| "stored".to_owned()));
        } else if let Some(sql) = column.default.as_ref().filter(|sql| !bare(sql).eq_ignore_ascii_case("null") && !table.found.is_view) {
            match default_option(database, sql, kind, is_optional).filter(|_| !layout.key.contains(&column.name)) {
                Some(option) => attributes.push(option),
                None => body += &format!("    // The default of the database is {}.\n", bare(sql).replace('\n', " ")),
            }
        }
        if !attributes.is_empty() {
            body += &format!("    #[entity({})]\n", attributes.join(", "));
        }
        let name = if is_optional { format!("Option<{}>", kind.name) } else { kind.name.to_owned() };
        body += &format!("    pub {}: {name},\n", ident(field));
        names.push(kind.name);
    }
    body.extend(navigations);
    format!("{}#[derive(Entity, Debug, Clone, PartialEq)]\n#[entity({})]\npub struct {} {{\n{body}}}\n", notes.concat(), options.join(", "), table.name)
}

/// Whether the struct at `from` contains the one at `to`, or is it.
fn reaches(contains: &[(usize, usize)], from: usize, to: usize) -> bool {
    from == to || contains.iter().any(|(outer, inner)| *outer == from && reaches(contains, *inner, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_a_program() {
        for (table, expected) in [("blogs", "Blog"), ("Categories", "Category"), ("BlogPosts", "BlogPost"), ("addresses", "Address"), ("status", "Status"), ("news-items", "NewsItem"), ("boxes", "Box"), ("2024", "_2024"), ("analysis", "Analysis"), ("options", "OptionRow")] {
            assert_eq!(pascal_case(&singular(&snake_case(table))), expected.replace("_2024", "2024Row"), "{table}");
        }
        for (column, expected) in [("BlogId", "blog_id"), ("URLOfPage", "url_of_page"), ("created at", "created_at"), ("Address2", "address2"), ("9lives", "_9lives"), ("Größe", "größe")] {
            assert_eq!(snake_case(column), expected);
        }
    }

    #[test]
    fn defaults_are_values_where_they_can_be() {
        let kind = |name: &'static str| Kind { name, is_natural: true, has_default: !name.contains("Date") && name != "Time" };
        for (database, sql, name, expected) in [
            (Database::Postgres, "'it''s'::text", "String", Some("default = \"it's\"")),
            (Database::Postgres, "'-3'::integer", "i32", Some("default = -3")),
            (Database::Postgres, "true", "bool", Some("default = true")),
            (Database::Postgres, "now()", "UtcDateTime", Some("default_sql = \"now()\", sentinel = UtcDateTime::MIN")),
            (Database::Postgres, "LOCALTIME", "Time", None),
            (Database::Postgres, "gen_random_uuid()", "Uuid", Some("default_sql = \"gen_random_uuid()\"")),
            (Database::MySql, "_utf8mb4'none'", "String", Some("default = \"none\"")),
            (Database::MySql, "1", "bool", Some("default = true")),
            (Database::MySql, r"'it\'s'", "String", Some("default = \"it's\"")),
            (Database::Sqlite, "((2.5))", "f64", Some("default = 2.5")),
            (Database::Sqlite, "(1) + (2)", "i64", Some("default_sql = \"(1) + (2)\"")),
            (Database::Sqlite, "abs(-1) > 0", "bool", None),
        ] {
            assert_eq!(default_option(database, sql, &kind(name), false).as_deref(), expected, "{sql}");
        }
    }
}
