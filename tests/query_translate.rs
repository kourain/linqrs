mod query_common;

use linqrs::query;
use linqrs::query::{DbEnum, Entity, MySql, Postgres, Sqlite, Value};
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
fn column_patterns_use_concatenation() {
    let sql = query!(User::query().where_(|u| u.name.starts_with(u.name.to_uppercase()))).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "name" LIKE ((UPPER("name")) || '%')"#), "{}", sql.sql);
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
