mod query_common;

use linqrs::query;
use linqrs::query::{DbEnum, Entity, SeaQuery};
use query_common::User;
use sea_query::{MysqlQueryBuilder, PostgresQueryBuilder, SqliteQueryBuilder, Value};

#[test]
fn where_order_select_and_paging() {
    let min_age = 18;
    let statement = query!(
        User::query()
            .where_(|u| (u.age < min_age || u.age > 65) && !(u.name == "root"))
            .order_by_descending(|u| u.age)
            .then_by(|u| u.name)
            .select(|u| (u.id, u.name))
            .skip(20)
            .take(10)
    )
    .translate(&SeaQuery);

    let (sql, values) = statement.build(PostgresQueryBuilder);
    assert_eq!(
        sql,
        r#"SELECT "id", "name" FROM "users" WHERE ("age" < $1 OR "age" > $2) AND (NOT "name" = $3) ORDER BY "age" DESC, "name" ASC LIMIT $4 OFFSET $5"#
    );
    assert_eq!(
        values.0,
        [
            Value::BigInt(Some(18)),
            Value::BigInt(Some(65)),
            Value::String(Some("root".into())),
            Value::BigUnsigned(Some(10)),
            Value::BigUnsigned(Some(20)),
        ]
    );
}

#[cfg(feature = "time")]
#[test]
fn parts_of_dates() {
    #[derive(Entity)]
    #[entity(table = "events")]
    #[allow(dead_code)]
    struct Event {
        id: i64,
        at: time::PlainDateTime,
    }

    let query = query!(Event::query().where_(|e| e.at.year() == 2024 && e.at.date() < time::macros::date!(2024-03-01)).select(|e| (e.at.month(), e.at.second())));
    let (sql, values) = query.translate(&SeaQuery).build(PostgresQueryBuilder);
    assert_eq!(
        sql,
        r#"SELECT CAST(EXTRACT(MONTH FROM "at") AS INTEGER), CAST(TRUNC(EXTRACT(SECOND FROM "at")) AS INTEGER) FROM "events" WHERE CAST(EXTRACT(YEAR FROM "at") AS INTEGER) = $1 AND CAST("at" AS DATE) < $2"#
    );
    assert_eq!(values.0, [Value::BigInt(Some(2024)), Value::String(Some("2024-03-01".into()))]);
    let parts = query!(Event::query().select(|e| (e.at.weekday(), e.at.millisecond(), e.at.nanosecond(), e.at.time())));
    assert_eq!(
        parts.translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT CAST(EXTRACT(DOW FROM "at") AS INTEGER), (CAST(EXTRACT(MICROSECONDS FROM "at") AS INTEGER) % 1000000) / 1000, (CAST(EXTRACT(MICROSECONDS FROM "at") AS INTEGER) % 1000000) * 1000, CAST("at" AS TIME) FROM "events""#
    );
}

#[test]
fn string_null_and_list_operators() {
    let ids = [1i64, 2];
    let statement = query!(User::query().where_(|u| u.name.starts_with("A_") && ids.contains(&u.id) && u.email.is_none() && u.name.to_lowercase().len() > 2)).translate(&SeaQuery);
    assert_eq!(
        statement.to_string(SqliteQueryBuilder),
        r#"SELECT "id", "name", "age", "email" FROM "users" WHERE "name" LIKE 'A\_%' ESCAPE '\' AND "id" IN (1, 2) AND "email" IS NULL AND LENGTH(LOWER("name")) > 2"#
    );
    assert_eq!(
        statement.to_string(MysqlQueryBuilder),
        r"SELECT `id`, `name`, `age`, `email` FROM `users` WHERE `name` LIKE 'A\\_%' ESCAPE '\\' AND `id` IN (1, 2) AND `email` IS NULL AND CHAR_LENGTH(LOWER(`name`)) > 2"
    );

    let none: [i64; 0] = [];
    let statement = query!(User::query().where_(|u| none.contains(&u.id) || u.email != None)).translate(&SeaQuery);
    let sql = statement.to_string(PostgresQueryBuilder);
    assert!(sql.ends_with(r#"WHERE (1 = 0) OR "email" IS NOT NULL"#), "{sql}");
}

#[test]
fn negation_and_column_patterns_are_portable() {
    let statement = query!(User::query().where_(|u| -u.age < 0 && u.name.ends_with(u.name))).translate(&SeaQuery);
    for sql in [statement.to_string(PostgresQueryBuilder), statement.to_string(SqliteQueryBuilder)] {
        // SQLite has no other name for it.
        let sql = sql.replace("CHAR_LENGTH", "LENGTH");
        assert!(sql.ends_with(r#"WHERE (0) - "age" < 0 AND SUBSTR("name", (LENGTH("name") - LENGTH("name")) + (1)) = "name""#), "{sql}");
    }
    let sql = statement.to_string(MysqlQueryBuilder);
    assert!(sql.ends_with("WHERE (0) - `age` < 0 AND SUBSTR(`name`, (CHAR_LENGTH(`name`) - CHAR_LENGTH(`name`)) + (1)) = `name`"), "{sql}");

    // The wildcards of a column are escaped, for the function that looks for a text has another name in each database.
    let statement = query!(User::query().where_(|u| u.name.contains(u.name) || u.name.starts_with(u.name)).select(|u| u.id)).translate(&SeaQuery);
    let escaped = r#"REPLACE(REPLACE(REPLACE("name", '\', '\\'), '%', '\%'), '_', '\_')"#;
    assert_eq!(
        statement.to_string(SqliteQueryBuilder),
        format!(r#"SELECT "id" FROM "users" WHERE "name" LIKE CONCAT('%', {escaped}, '%') ESCAPE '\' OR SUBSTR("name", 1, LENGTH("name")) = "name""#)
    );
}

#[test]
fn enums_are_numbers_or_names() {
    #[derive(DbEnum)]
    enum Role {
        Member,
        Admin,
    }

    #[derive(DbEnum)]
    #[db_enum(text)]
    enum Theme {
        Light,
        Dark,
    }

    #[derive(Entity)]
    #[entity(table = "members")]
    struct Member {
        id: i64,
        role: Role,
        theme: Theme,
    }

    let roles = [Role::Member, Role::Admin];
    let members = query!(Member::query().where_(|m| roles.contains(&m.role) && (m.theme == Theme::Dark || m.theme != Theme::Light)).select(|m| (m.id, m.role as i32)));
    let (sql, values) = members.translate(&SeaQuery).build(PostgresQueryBuilder);
    assert_eq!(sql, r#"SELECT "id", CAST("role" AS INTEGER) FROM "members" WHERE "role" IN ($1, $2) AND ("theme" = $3 OR "theme" <> $4)"#);
    assert_eq!(values.0, [Value::BigInt(Some(0)), Value::BigInt(Some(1)), Value::String(Some("Dark".into())), Value::String(Some("Light".into()))]);
}

#[test]
fn numbers_convert_to_the_types_of_the_standard() {
    let sql = query!(User::query().select(|u| (u.id as f64 / 2.0, u.age as i64))).translate(&SeaQuery).to_string(PostgresQueryBuilder);
    assert_eq!(sql, r#"SELECT CAST("id" AS DOUBLE PRECISION) / 2, CAST("age" AS BIGINT) FROM "users""#);
}

#[test]
fn missing_values_differ_from_any_value() {
    let sql = query!(User::query().where_(|u| u.email != Some("a")).select(|u| u.id)).translate(&SeaQuery).to_string(PostgresQueryBuilder);
    assert_eq!(sql, r#"SELECT "id" FROM "users" WHERE "email" <> 'a' OR "email" IS NULL"#);
    let emails = query!(User::query().select(|u| u.email));
    assert_eq!(
        emails.contains(&Some("a")).translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT COALESCE('a' IN (SELECT "email" FROM "users"), FALSE)"#
    );
    assert_eq!(
        emails.contains(&None::<String>).translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT EXISTS(SELECT "email" FROM "users" INTERSECT (SELECT NULL))"#
    );
}

#[test]
fn skip_without_take_sets_a_portable_limit() {
    let sql = User::query().skip(5).translate(&SeaQuery).to_string(SqliteQueryBuilder);
    assert!(sql.ends_with("LIMIT 9223372036854775807 OFFSET 5"), "{sql}");
}

#[test]
fn subqueries_count_and_exists() {
    let paged = query!(User::query().take(3).where_(|u| u.age > 1));
    assert_eq!(
        paged.translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT * FROM (SELECT "id", "name", "age", "email" FROM "users" LIMIT 3) AS "t0" WHERE "age" > 1"#
    );
    assert_eq!(
        paged.clone().count().translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT COUNT(*) FROM (SELECT * FROM (SELECT "id", "name", "age", "email" FROM "users" LIMIT 3) AS "t0" WHERE "age" > 1) AS "t1""#
    );
    assert_eq!(
        paged.any().translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT EXISTS(SELECT * FROM (SELECT "id", "name", "age", "email" FROM "users" LIMIT 3) AS "t0" WHERE "age" > 1)"#
    );
    assert_eq!(
        query!(User::query().where_(|u| u.age > 1)).count().translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT COUNT(*) FROM "users" WHERE "age" > 1"#
    );
    assert_eq!(
        query!(User::query().select(|u| u.name).distinct()).translate(&SeaQuery).to_string(PostgresQueryBuilder),
        r#"SELECT DISTINCT "name" FROM "users""#
    );
}
