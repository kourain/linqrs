mod query_common;

use linqrs::query;
use linqrs::query::{DbEnum, Entity, MySql, Postgres, SqlServer, Sqlite, Value};
use query_common::{OrderLine, User};

#[test]
fn entity_derive_maps_table_and_columns() {
    assert_eq!(User::TABLE, "users");
    assert_eq!(User::COLUMNS, ["id", "name", "age", "email"]);
    assert_eq!(OrderLine::TABLE, "order_line");
    assert_eq!(OrderLine::COLUMNS, ["order_id", "quantity"]);
    assert_eq!(OrderLine::columns().order.name(), "order_id");
}

#[test]
fn captured_values_become_parameters() {
    let min_age = 18;
    let prefix = String::from("A_");
    let sql = query!(User::query().where_(|u| u.age >= min_age && u.name.starts_with(&prefix))).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "age" >= $1 AND "name" LIKE $2 ESCAPE '\'"#);
    assert_eq!(sql.params, [Value::Int(18), Value::Text("A\\_%".into())]);
    assert_eq!(min_age, 18);
    assert_eq!(prefix, "A_");
}

#[test]
fn client_side_subexpressions_are_evaluated_once() {
    let base = 10;
    let sql = query!(User::query().where_(|u| u.age > base * 2 + 1)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "age" > $1"#), "{}", sql.sql);
    assert_eq!(sql.params, [Value::Int(21)]);
}

#[test]
fn logical_operators_keep_precedence() {
    let sql = query!(User::query().where_(|u| (u.age < 18 || u.age > 65) && !(u.name == "root"))).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE ("age" < $1 OR "age" > $2) AND NOT "name" = $3"#), "{}", sql.sql);

    let sql = query!(User::query().where_(|u| u.age < 18 || u.age > 65 && u.id == 1)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "age" < $1 OR "age" > $2 AND "id" = $3"#), "{}", sql.sql);
}

#[test]
fn arithmetic_parenthesizes_right_operands() {
    let sql = query!(User::query().where_(|u| u.age - (u.age - 1) == 1)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "age" - ("age" - $1) = $2"#), "{}", sql.sql);
}

#[test]
fn option_columns_translate_to_null_checks() {
    let sql = query!(User::query().where_(|u| u.email.is_none() || u.email == None)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "email" IS NULL OR "email" IS NULL"#), "{}", sql.sql);
    assert!(sql.params.is_empty());

    let sql = query!(User::query().where_(|u| u.email.is_some() && u.email != Some("a@b.c"))).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "email" IS NOT NULL AND "email" <> $1"#), "{}", sql.sql);
}

#[test]
fn contains_on_a_captured_collection_becomes_in() {
    let ids = [1i64, 2, 3];
    let sql = query!(User::query().where_(|u| ids.contains(&u.id))).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "id" IN ($1, $2, $3)"#), "{}", sql.sql);
    assert_eq!(sql.params, [Value::Int(1), Value::Int(2), Value::Int(3)]);

    let none: [i64; 0] = [];
    let sql = query!(User::query().where_(|u| none.contains(&u.id))).to_sql(&Postgres);
    assert!(sql.sql.ends_with("WHERE 1 = 0"), "{}", sql.sql);
}

#[test]
fn enums_are_numbers_or_names() {
    #[derive(DbEnum)]
    enum Status {
        Open = 1,
        Closed,
    }

    #[derive(DbEnum)]
    #[db_enum(text)]
    enum Color {
        Red,
        #[db_enum(name = "dark blue")]
        Blue,
    }

    #[derive(Entity)]
    #[entity(table = "tickets")]
    struct Ticket {
        id: i64,
        status: Status,
        color: Option<Color>,
    }

    let colors = [Color::Red, Color::Blue];
    let tickets = query!(Ticket::query().where_(|t| t.status == Status::Closed && t.color != None && !(t.status > Status::Open)).select(|t| (t.id, t.color)));
    let sql = tickets.to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id", "color" FROM "tickets" WHERE "status" = $1 AND "color" IS NOT NULL AND NOT "status" > $2"#);
    assert_eq!(sql.params, [Value::Int(2), Value::Int(1)]);
    let sql = query!(Ticket::query().where_(|t| colors.contains(&t.color.unwrap_or(Color::Red))).select(|t| t.id)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id" FROM "tickets" WHERE COALESCE("color", $1) IN ($2, $3)"#);
    assert_eq!(sql.params, ["Red", "Red", "dark blue"].map(|name| Value::Text(name.into())));

    // `as` converts one that is stored as a number, which is a 64-bit integer.
    let codes = query!(Ticket::query().select(|t| (t.status as i64, t.status as i32, t.status as f64)));
    assert_eq!(codes.to_sql(&Postgres).sql, r#"SELECT "status", CAST("status" AS INTEGER), CAST("status" AS DOUBLE PRECISION) FROM "tickets""#);
    assert_eq!(codes.to_sql(&Sqlite).sql, r#"SELECT "status", "status", CAST("status" AS REAL) FROM "tickets""#);
    assert_eq!(codes.to_sql(&MySql).sql, "SELECT `status`, `status`, CAST(`status` AS DOUBLE) FROM `tickets`");
}

#[test]
fn string_functions() {
    let sql = query!(User::query().where_(|u| u.name.to_lowercase().contains("ann") && u.name.len() > 3)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE LOWER("name") LIKE $1 ESCAPE '\' AND LENGTH("name") > $2"#), "{}", sql.sql);
    assert_eq!(sql.params, [Value::Text("%ann%".into()), Value::Int(3)]);
}

#[test]
fn a_column_to_start_or_end_with_is_no_pattern() {
    let starts = query!(User::query().where_(|u| !u.name.starts_with(u.email.unwrap_or("x"))).select(|u| u.id));
    let sql = starts.to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id" FROM "users" WHERE NOT SUBSTR("name", 1, LENGTH(COALESCE("email", $1))) = COALESCE("email", $2)"#);
    assert_eq!(sql.params, ["x", "x"].map(|text| Value::Text(text.into())));
    assert_eq!(starts.to_sql(&MySql).sql, "SELECT `id` FROM `users` WHERE NOT SUBSTR(`name`, 1, CHAR_LENGTH(COALESCE(`email`, ?))) = COALESCE(`email`, ?)");

    let ends = query!(User::query().where_(|u| u.name.ends_with(u.name.to_uppercase()) == (u.age > 1)).select(|u| u.id));
    assert_eq!(
        ends.to_sql(&Sqlite).sql,
        r#"SELECT "id" FROM "users" WHERE (SUBSTR("name", LENGTH("name") - LENGTH(UPPER("name")) + 1) = UPPER("name")) = ("age" > ?)"#
    );
}

#[test]
fn plus_joins_texts() {
    let title = String::from("Dr. ");
    let query = query!(User::query().select(|u| (&title + u.name + "!", u.age + 1)));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT ? || "name" || ?, "age" + ? FROM "users""#);
    assert_eq!(query.to_sql(&Postgres).sql, r#"SELECT $1 || "name" || $2, "age" + $3 FROM "users""#);
    assert_eq!(query.to_sql(&Postgres).params, [Value::Text("Dr. ".into()), Value::Text("!".into()), Value::Int(1)]);
    assert_eq!(query.to_sql(&MySql).sql, "SELECT CONCAT(CONCAT(?, `name`), ?), `age` + ? FROM `users`");

    // One operator, whatever the parentheses say, and beside others.
    let query = query!(User::query().where_(|u| u.name + (" " + u.name) == "a a" && !(u.name + "b").starts_with("b") && (u.name + "c").len() > 1).select(|u| u.id));
    let condition = r#"SELECT "id" FROM "users" WHERE "name" || ? || "name" = ? AND NOT "name" || ? LIKE ? ESCAPE '\' AND LENGTH("name" || ?) > ?"#;
    assert_eq!(query.to_sql(&Sqlite).sql, condition);
    // An operand of its own kind is in parentheses.
    let query = query!(User::query().select(|u| if u.age > 1 { u.name } else { "a" } + "b"));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT CASE WHEN "age" > ? THEN "name" ELSE ? END || ? FROM "users""#);
}

#[test]
fn a_missing_text_is_empty_for_plus() {
    let query = query!(User::query().select(|u| (u.email + Some("!"), Some(u.name) + u.email, Some(u.name) + None, u.name + u.email.unwrap_or("-"))));
    assert_eq!(
        query.to_sql(&Sqlite).sql,
        r#"SELECT COALESCE("email", ?) || ?, "name" || COALESCE("email", ?), "name" || ?, "name" || COALESCE("email", ?) FROM "users""#
    );
    let text = |text: &str| Value::Text(text.into());
    assert_eq!(query.to_sql(&Sqlite).params, [text(""), text("!"), text(""), text(""), text("-")]);
    // So the result is there, and a comparison with it needs no check.
    let query = query!(User::query().where_(|u| u.email + Some("!") != Some("a!")).select(|u| u.id));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT "id" FROM "users" WHERE COALESCE("email", ?) || ? <> ?"#);
}

#[test]
fn contains_looks_for_the_text_as_it_is() {
    // `LIKE` ignores the case of letters on SQLite, and Entity Framework does not use it for `Contains`.
    let query = query!(User::query().where_(|u| u.name.contains("50%") && !u.name.contains("a")).select(|u| u.id));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT "id" FROM "users" WHERE INSTR("name", ?) > 0 AND NOT INSTR("name", ?) > 0"#);
    assert_eq!(query.to_sql(&Sqlite).params, [Value::Text("50%".into()), Value::Text("a".into())]);
    assert_eq!(query.to_sql(&Postgres).sql, r#"SELECT "id" FROM "users" WHERE "name" LIKE $1 ESCAPE '\' AND NOT "name" LIKE $2 ESCAPE '\'"#);
    assert_eq!(query.to_sql(&Postgres).params[0], Value::Text(r"%50\%%".into()));

    // The `%` of a column would be a wildcard in a pattern.
    let query = query!(User::query().where_(|u| u.name.contains(u.email.unwrap_or("x"))).select(|u| u.id));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT "id" FROM "users" WHERE INSTR("name", COALESCE("email", ?)) > 0"#);
    assert_eq!(query.to_sql(&Postgres).sql, r#"SELECT "id" FROM "users" WHERE STRPOS("name", COALESCE("email", $1)) > 0"#);
    assert_eq!(query.to_sql(&MySql).sql, "SELECT `id` FROM `users` WHERE INSTR(`name`, COALESCE(`email`, ?)) > 0");
}

#[test]
fn expr_macro_translates_a_single_closure() {
    let sql = User::query().where_(linqrs::expr!(|u| u.age == 30)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "age" = $1"#), "{}", sql.sql);

    let typed = linqrs::expr!(|u: User| u.id > 5);
    let sql = User::query().where_(typed).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "id" > $1"#), "{}", sql.sql);

    let enabled = false;
    let sql = User::query().where_(linqrs::expr!(|_| enabled)).to_sql(&Postgres);
    assert!(sql.sql.ends_with("WHERE $1"), "{}", sql.sql);
    assert_eq!(sql.params, [Value::Bool(false)]);
}

#[test]
fn closures_outside_query_methods_are_left_alone() {
    let names = ["a", "b"];
    let sql = query!(User::query().where_(|u| u.age > names.iter().map(|name| name.len() as i32).sum::<i32>())).to_sql(&Postgres);
    assert_eq!(sql.params, [Value::Int(2)]);
}

/// SQL Server has no truth values: a condition is a `CASE` where a value is needed, and a value is compared with 1 where a
/// condition is.
#[test]
fn conditions_and_pages_of_sql_server() {
    let sql = |query: linqrs::query::SqlQuery| query.sql;
    let flag = true;
    for (query, expected) in [
        (query!(User::query().where_(|u| u.age > 30 && u.email.is_some()).order_by(|u| u.id).select(|u| u.name)).to_sql(&SqlServer), "SELECT [name] FROM [users] WHERE [age] > @P1 AND [email] IS NOT NULL ORDER BY [id]"),
        (query!(User::query().select(|u| (u.id, u.age > 30))).to_sql(&SqlServer), "SELECT [id], CAST(CASE WHEN [age] > @P1 THEN 1 ELSE 0 END AS BIT) FROM [users]"),
        (query!(User::query().where_(|u| flag && !(u.age > 30)).select(|u| u.id)).to_sql(&SqlServer), "SELECT [id] FROM [users] WHERE 1 = 1 AND NOT [age] > @P1"),
        (query!(User::query().where_(|u| (u.age > 30) == (u.id > 5)).select(|u| u.id)).to_sql(&SqlServer), "SELECT [id] FROM [users] WHERE CAST(CASE WHEN [age] > @P1 THEN 1 ELSE 0 END AS BIT) = CAST(CASE WHEN [id] > @P2 THEN 1 ELSE 0 END AS BIT)"),
        (query!(User::query().select(|u| u.id).take(3)).to_sql(&SqlServer), "SELECT TOP(3) [id] FROM [users]"),
        (query!(User::query().order_by(|u| u.age).skip(2).take(3).select(|u| u.id)).to_sql(&SqlServer), "SELECT [id] FROM [users] ORDER BY [age] OFFSET 2 ROWS FETCH NEXT 3 ROWS ONLY"),
        (query!(User::query().skip(2).select(|u| u.id)).to_sql(&SqlServer), "SELECT [id] FROM [users] ORDER BY (SELECT 1) OFFSET 2 ROWS"),
        (query!(User::query().where_(|u| u.name.contains("50%[a]")).select(|u| u.id)).to_sql(&SqlServer), r"SELECT [id] FROM [users] WHERE [name] LIKE @P1 ESCAPE '\'"),
        (query!(User::query().order_by(|u| u.age).take(5).where_(|u| u.id > 1).select(|u| u.id)).to_sql(&SqlServer), "SELECT [id] FROM (SELECT TOP(5) [id], [name], [age], [email] FROM [users] ORDER BY [age]) AS [t0] WHERE [id] > @P1 ORDER BY [age]"),
    ] {
        assert_eq!(sql(query), expected);
    }
    let query = query!(User::query().where_(|u| u.name.contains("50%[a]"))).to_sql(&SqlServer);
    assert_eq!(query.params, [Value::Text(r"%50\%\[a]%".into())]);
    assert_eq!(sql(User::query().any().to_sql(&SqlServer)), "SELECT CAST(CASE WHEN EXISTS (SELECT [id], [name], [age], [email] FROM [users]) THEN 1 ELSE 0 END AS BIT)");
}
