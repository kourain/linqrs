mod query_common;

use linqrs::query;
use linqrs::query::{Entity, MySql, Postgres, Queryable, Sqlite, Value};
use query_common::User;

#[test]
fn select_projects_columns_and_tracks_row_type() {
    let names: Queryable<User, String> = query!(User::query().select(|u| u.name));
    assert_eq!(names.to_sql(&Postgres).sql, r#"SELECT "name" FROM "users""#);

    let pairs: Queryable<User, (i64, String)> = query!(User::query().select(|u| (u.id, u.name.to_uppercase())));
    assert_eq!(pairs.to_sql(&Postgres).sql, r#"SELECT "id", UPPER("name") FROM "users""#);
}

#[test]
fn ordering_and_paging() {
    let sql = query!(User::query().order_by_descending(|u| u.age).then_by(|u| u.name).skip(20).take(10)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" DESC, "name" LIMIT 10 OFFSET 20"#);
}

#[test]
fn take_then_skip_shrinks_the_window() {
    let sql = User::query().take(10).skip(3).to_sql(&Postgres);
    assert!(sql.sql.ends_with("LIMIT 7 OFFSET 3"), "{}", sql.sql);
    let sql = User::query().take(10).take(4).take(6).to_sql(&Postgres);
    assert!(sql.sql.ends_with("LIMIT 4"), "{}", sql.sql);
}

#[test]
fn filtering_after_paging_uses_a_subquery() {
    let sql = query!(User::query().order_by(|u| u.age).take(10).where_(|u| u.name == "a")).to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT * FROM (SELECT "id", "name", "age", "email" FROM "users" ORDER BY "age" LIMIT 10) AS "t0" WHERE "name" = $1"#
    );
}

#[test]
fn distinct_then_select_projects_distinct_rows() {
    let sql = query!(User::query().distinct().select(|u| u.name)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "name" FROM (SELECT DISTINCT "id", "name", "age", "email" FROM "users") AS "t0""#);

    let sql = query!(User::query().select(|u| u.name).distinct()).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT DISTINCT "name" FROM "users""#);
}

#[test]
fn count_and_any() {
    let sql = query!(User::query().where_(|u| u.age > 1).order_by(|u| u.name)).count().to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM "users" WHERE "age" > $1"#);

    let sql = User::query().take(5).count().to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM (SELECT "id", "name", "age", "email" FROM "users" LIMIT 5) AS "t0""#);

    let sql = query!(User::query().where_(|u| u.id == 7)).any().to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT EXISTS (SELECT "id", "name", "age", "email" FROM "users" WHERE "id" = $1)"#);
    assert_eq!(sql.params, [Value::Int(7)]);
}

#[test]
fn dialects_differ_in_quoting_placeholders_and_paging() {
    let query = query!(User::query().where_(|u| u.age > 1 && u.name.starts_with(u.name)).skip(5));

    let sql = query.to_sql(&Sqlite);
    assert_eq!(
        sql.sql,
        r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "age" > ? AND "name" LIKE (("name") || '%') LIMIT -1 OFFSET 5"#
    );

    let sql = query.to_sql(&MySql);
    assert_eq!(
        sql.sql,
        "SELECT `id`, `name`, `age`, `email` FROM `users` WHERE `age` > ? AND `name` LIKE (CONCAT((`name`), '%')) LIMIT 18446744073709551615 OFFSET 5"
    );

    let sql = query!(User::query().where_(|u| u.name.contains("x") && u.name.len() > 1)).to_sql(&MySql);
    assert!(sql.sql.ends_with(r"WHERE `name` LIKE ? ESCAPE '\\' AND CHAR_LENGTH(`name`) > ?"), "{}", sql.sql);
}

#[test]
fn queries_are_reusable() {
    let base = query!(User::query().where_(|u| u.age > 18));
    let adults = base.clone().count().to_sql(&Postgres);
    let first_page = base.take(1).to_sql(&Postgres);
    assert!(adults.sql.starts_with("SELECT COUNT(*)"));
    assert!(first_page.sql.ends_with("LIMIT 1"));
}

#[test]
fn readme_example() {
    let min_age = 18;
    let ids = [1i64, 2, 3];
    let users = query!(
        User::query()
            .where_(|u| u.age >= min_age && u.name.starts_with("A") && ids.contains(&u.id))
            .order_by_descending(|u| u.age)
            .then_by(|u| u.name)
            .select(|u| (u.id, u.name))
            .take(10)
    );
    let sql = users.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT "id", "name" FROM "users" WHERE "age" >= $1 AND "name" LIKE $2 ESCAPE '\' AND "id" IN ($3, $4, $5) ORDER BY "age" DESC, "name" LIMIT 10"#
    );
    assert_eq!(sql.params, [Value::Int(18), Value::Text("A%".into()), Value::Int(1), Value::Int(2), Value::Int(3)]);
}
