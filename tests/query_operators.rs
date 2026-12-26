mod query_common;

use linqrs::query;
use linqrs::query::{Entity, MySql, Postgres, Queryable, Scalar, Sqlite, Value, functions};
use query_common::{Order, OrderLine, User};

const USER_COLUMNS: &str = r#""id", "name", "age", "email""#;

#[test]
fn element_operators_limit_the_rows() {
    let sql = query!(User::query().where_(|u| u.age > 18)).first().to_sql(&Postgres);
    assert_eq!(sql.sql, format!(r#"SELECT {USER_COLUMNS} FROM "users" WHERE "age" > $1 LIMIT 1"#));

    let first: Scalar<Option<User>> = User::query().first_or_default();
    assert!(first.to_sql(&Postgres).sql.ends_with("LIMIT 1"));
    assert!(User::query().single().to_sql(&Postgres).sql.ends_with("LIMIT 2"));
    assert!(User::query().single_or_default().to_sql(&Postgres).sql.ends_with("LIMIT 2"));

    let sql = query!(User::query().order_by(|u| u.id)).element_at(3).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"ORDER BY "id" LIMIT 1 OFFSET 3"#), "{}", sql.sql);
    assert!(User::query().element_at_or_default(2).to_sql(&Postgres).sql.ends_with("LIMIT 1 OFFSET 2"));
}

#[test]
fn last_reverses_the_ordering() {
    let sql = query!(User::query().order_by(|u| u.age).then_by_descending(|u| u.id)).last().to_sql(&Postgres);
    assert_eq!(sql.sql, format!(r#"SELECT {USER_COLUMNS} FROM "users" ORDER BY "age" DESC, "id" LIMIT 1"#));
    let sql = query!(User::query().order_by_descending(|u| u.name)).last_or_default().to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"ORDER BY "name" LIMIT 1"#), "{}", sql.sql);
}

#[test]
fn min_by_and_max_by_order_and_take_one() {
    let sql = query!(User::query().min_by(|u| u.age)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"ORDER BY "age" LIMIT 1"#), "{}", sql.sql);
    let sql = query!(User::query().max_by(|u| u.age)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"ORDER BY "age" DESC LIMIT 1"#), "{}", sql.sql);
}

#[test]
fn aggregates() {
    let sql = query!(User::query().where_(|u| u.age > 1).sum(|u| u.age)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT COALESCE(SUM("age"), $1) FROM "users" WHERE "age" > $2"#);
    assert_eq!(sql.params, [Value::Int(0), Value::Int(1)]);

    let sql = query!(Order::query().sum(|o| o.total)).to_sql(&Postgres);
    assert_eq!(sql.params, [Value::Float(0.0)]);

    let sql = query!(User::query().take(3).sum(|u| u.age)).to_sql(&Postgres);
    assert_eq!(sql.sql, format!(r#"SELECT COALESCE(SUM("age"), $1) FROM (SELECT {USER_COLUMNS} FROM "users" LIMIT 3) AS "t0""#));

    let min: Scalar<Option<String>> = query!(User::query().min(|u| u.name));
    assert_eq!(min.to_sql(&Postgres).sql, r#"SELECT MIN("name") FROM "users""#);
    assert_eq!(query!(User::query().max(|u| u.age)).to_sql(&Postgres).sql, r#"SELECT MAX("age") FROM "users""#);
    let average: Scalar<Option<f64>> = query!(User::query().average(|u| u.age));
    assert_eq!(average.to_sql(&Postgres).sql, r#"SELECT CAST(AVG("age") AS DOUBLE PRECISION) FROM "users""#);
    let count: Scalar<i64> = User::query().long_count();
    assert_eq!(count.to_sql(&Postgres).sql, r#"SELECT COUNT(*) FROM "users""#);
}

#[test]
fn all_and_contains() {
    let sql = query!(User::query().where_(|u| u.id > 0).all(|u| u.age >= 18)).to_sql(&Postgres);
    assert_eq!(sql.sql, format!(r#"SELECT NOT EXISTS (SELECT {USER_COLUMNS} FROM "users" WHERE "id" > $1 AND NOT "age" >= $2)"#));

    let sql = query!(User::query().select(|u| u.name)).contains("Eve").to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT $1 IN (SELECT "name" FROM "users")"#);
    assert_eq!(sql.params, [Value::Text("Eve".into())]);
}

#[test]
fn set_operations_read_through_a_subquery() {
    let sql = query!(User::query().where_(|u| u.age < 20).union(User::query().where_(|u| u.age > 60))).to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        format!(r#"SELECT * FROM (SELECT {USER_COLUMNS} FROM "users" WHERE "age" < $1 UNION SELECT {USER_COLUMNS} FROM "users" WHERE "age" > $2) AS "t0""#)
    );
    assert_eq!(sql.params, [Value::Int(20), Value::Int(60)]);

    let sql = query!(User::query().order_by(|u| u.id).take(2).select(|u| u.name).concat(User::query().select(|u| u.name))).to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT * FROM (SELECT * FROM (SELECT "name" FROM "users" ORDER BY "id" LIMIT 2) AS "t0" UNION ALL SELECT "name" FROM "users") AS "t1""#
    );

    let sql = query!(User::query().intersect(User::query()).where_(|u| u.age > 1)).to_sql(&Postgres);
    assert!(sql.sql.contains(" INTERSECT ") && sql.sql.ends_with(r#") AS "t0" WHERE "age" > $1"#), "{}", sql.sql);

    let sql = query!(User::query().select(|u| u.id).except(User::query().where_(|u| u.age > 30).select(|u| u.id))).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "id" FROM "users" EXCEPT SELECT "id" FROM "users" WHERE "age" > $1) AS "t0""#);
}

#[test]
fn group_by_with_having_ordering_and_aggregates() {
    let groups: Queryable<User, (i32, usize, String, i64), _> = query!(User::query()
        .where_(|u| u.age > 1)
        .group_by(|u| u.age)
        .where_(|g| g.count() > 1)
        .order_by_descending(|g| g.count())
        .then_by(|g| g.key())
        .select(|g| (g.key(), g.count(), g.max(|u| u.name), g.sum(|u| u.id))));
    let sql = groups.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT "age", COUNT(*), MAX("name"), CAST(SUM("id") AS BIGINT) FROM "users" WHERE "age" > $1 GROUP BY "age" HAVING COUNT(*) > $2 ORDER BY COUNT(*) DESC, "age""#
    );
    assert_eq!(sql.params, [Value::Int(1), Value::Int(1)]);
}

#[test]
fn group_by_several_columns_counting_and_nesting() {
    let sql = query!(User::query().group_by(|u| (u.age, u.email)).select(|g| (g.key().0, g.key().1, g.average(|u| u.id)))).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "age", "email", CAST(AVG("id") AS DOUBLE PRECISION) FROM "users" GROUP BY "age", "email""#);

    let sql = query!(User::query().group_by(|u| u.age)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "age" FROM "users" GROUP BY "age""#);

    let sql = query!(User::query().group_by(|u| u.age)).count().to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM (SELECT "age" FROM "users" GROUP BY "age") AS "t0""#);

    let sql = query!(User::query().group_by(|u| u.age).select(|g| (g.key(), g.count())).where_(|u| u.age > 20)).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT * FROM (SELECT "age", COUNT(*) FROM "users" GROUP BY "age") AS "t0" WHERE "age" > $1"#);

    let sql = query!(User::query().order_by(|u| u.name).take(3).group_by(|u| u.age).select(|g| g.long_count())).to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        format!(r#"SELECT COUNT(*) FROM (SELECT {USER_COLUMNS} FROM "users" ORDER BY "name" LIMIT 3) AS "t0" GROUP BY "age""#)
    );
}

#[test]
fn join_qualifies_columns_with_table_aliases() {
    let pairs: Queryable<(User, Order), (String, f64)> = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .where_(|(u, o)| u.age > 18 && o.total > 10.0)
        .select(|(u, o)| (u.name, o.total)));
    let sql = pairs.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT "j0"."name", "j1"."total" FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id" WHERE "j0"."age" > $1 AND "j1"."total" > $2"#
    );

    let rows: Queryable<(User, Order), (User, Order)> = query!(User::query().join(Order::query(), |u| u.id, |o| o.user_id));
    assert_eq!(
        rows.to_sql(&MySql).sql,
        "SELECT `j0`.`id`, `j0`.`name`, `j0`.`age`, `j0`.`email`, `j1`.`id`, `j1`.`user_id`, `j1`.`total` FROM `users` AS `j0` INNER JOIN `orders` AS `j1` ON `j0`.`id` = `j1`.`user_id`"
    );
}

#[test]
fn filtered_join_operands_become_subqueries() {
    let rows: Queryable<(User, Order), (User, Option<Order>)> =
        query!(User::query().where_(|u| u.age > 18).left_join(Order::query().where_(|o| o.total > 5.0), |u| u.id, |o| o.user_id));
    let sql = rows.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        format!(
            r#"SELECT "j0".*, "j1".* FROM (SELECT {USER_COLUMNS} FROM "users" WHERE "age" > $1) AS "j0" LEFT JOIN (SELECT "id", "user_id", "total" FROM "orders" WHERE "total" > $2) AS "j1" ON "j0"."id" = "j1"."user_id""#
        )
    );
}

#[test]
fn chained_joins_keep_positions_and_right_join_moves_the_filter() {
    let rows = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .where_(|(u, _)| u.age > 1)
        .right_join(Order::query(), |(_, o)| o.id, |o| o.id)
        .select(|((u, _), o)| (u.name, o.total)));
    let sql = rows.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT "j0"."name", "j2"."total" FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id" RIGHT JOIN "orders" AS "j2" ON "j1"."id" = "j2"."id" AND "j0"."age" > $1"#
    );
}

#[test]
fn select_many_is_a_cross_join() {
    let sql = query!(User::query().select_many(Order::query()).where_(|(u, o)| u.id == o.user_id)).count().to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT COUNT(*) FROM "users" AS "j0" CROSS JOIN "orders" AS "j1" WHERE "j0"."id" = "j1"."user_id""#);
}

#[test]
fn grouping_a_join() {
    let sql = query!(User::query().join(Order::query(), |u| u.id, |o| o.user_id).group_by(|(u, _)| u.name).select(|g| (g.key(), g.sum(|(_, o)| o.total))))
        .to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT "j0"."name", SUM("j1"."total") FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id" GROUP BY "j0"."name""#
    );
}

#[test]
#[should_panic(expected = "a joined query cannot be wrapped in a subquery")]
fn nesting_a_join_panics() {
    let _ = query!(User::query().join(Order::query(), |u| u.id, |o| o.user_id).take(5).where_(|(u, _)| u.age > 1));
}

#[test]
#[should_panic(expected = "a joined query can be joined again only before")]
fn joining_a_projected_join_panics() {
    let _ = query!(User::query().join(Order::query(), |u| u.id, |o| o.user_id).distinct().join(Order::query(), |(u, _)| u.id, |o| o.user_id));
}

#[test]
fn coalesce_case_and_string_functions() {
    let sql = query!(User::query().select(|u| (
        u.email.unwrap_or("none".to_owned()),
        if u.age < 18 {
            "minor"
        } else if u.age < 65 {
            "adult"
        } else {
            "senior"
        },
        u.name.trim().replace("a", "b"),
        functions::substring(u.name, 0, 3),
        u.age.abs(),
    )))
    .to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT COALESCE("email", $1), CASE WHEN "age" < $2 THEN $3 WHEN "age" < $4 THEN $5 ELSE $6 END, REPLACE(TRIM("name"), $7, $8), SUBSTR("name", CAST($9 AS INTEGER), CAST($10 AS INTEGER)), ABS("age") FROM "users""#
    );
    assert_eq!(
        sql.params,
        [
            Value::Text("none".into()),
            Value::Int(18),
            Value::Text("minor".into()),
            Value::Int(65),
            Value::Text("adult".into()),
            Value::Text("senior".into()),
            Value::Text("a".into()),
            Value::Text("b".into()),
            Value::Int(1),
            Value::Int(3),
        ]
    );

    let sql = query!(User::query().where_(|u| u.name.trim_start().is_empty() || u.name.trim_end() == u.name)).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE LTRIM("name") = $1 OR RTRIM("name") = "name""#), "{}", sql.sql);

    let start = 2usize;
    let sql = query!(User::query().select(|u| functions::substring(u.name, start + u.name.len() - u.name.len(), 1))).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT SUBSTR("name", CAST($1 + LENGTH("name") - LENGTH("name") + $2 AS INTEGER), CAST($3 AS INTEGER)) FROM "users""#);
}

#[test]
fn raw_like_patterns_are_not_escaped() {
    let sql = query!(User::query().where_(|u| functions::like(u.name, "A_%"))).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "name" LIKE $1"#), "{}", sql.sql);
    assert_eq!(sql.params, [Value::Text("A_%".into())]);

    let sql = query!(User::query().where_(|u| functions::like(u.name, u.name))).to_sql(&Sqlite);
    assert!(sql.sql.ends_with(r#"WHERE "name" LIKE "name""#), "{}", sql.sql);
}

#[test]
fn math_functions() {
    let sql = query!(Order::query().where_(|o| o.total.sqrt() > 1.0 && o.total.powi(2) < 9.0 && o.total.floor() == o.total.ceil() && o.total.round() > 0.0)).to_sql(&Postgres);
    assert!(
        sql.sql.ends_with(r#"WHERE SQRT("total") > $1 AND POWER("total", $2) < $3 AND FLOOR("total") = CEILING("total") AND ROUND("total") > $4"#),
        "{}",
        sql.sql
    );
    assert_eq!(sql.params, [Value::Float(1.0), Value::Int(2), Value::Float(9.0), Value::Float(0.0)]);
}

#[test]
fn numbers_convert_with_as_and_from() {
    let lines = query!(OrderLine::query().where_(|l| f64::from(l.quantity) * 1.5 > 4.0).select(|l| (l.order as f64 / 2.0, l.quantity as i64 + 1)));
    let sql = lines.to_sql(&Postgres);
    assert_eq!(
        sql.sql,
        r#"SELECT CAST("order_id" AS DOUBLE PRECISION) / $1, CAST("quantity" AS BIGINT) + $2 FROM "order_line" WHERE CAST("quantity" AS DOUBLE PRECISION) * $3 > $4"#
    );
    assert_eq!(sql.params, [Value::Float(2.0), Value::Int(1), Value::Float(1.5), Value::Float(4.0)]);
    // SQLite has one type for all integers.
    assert_eq!(
        lines.to_sql(&Sqlite).sql,
        r#"SELECT CAST("order_id" AS REAL) / ?, "quantity" + ? FROM "order_line" WHERE CAST("quantity" AS REAL) * ? > ?"#
    );
    assert_eq!(
        lines.to_sql(&MySql).sql,
        "SELECT CAST(`order_id` AS DOUBLE) / ?, `quantity` + ? FROM `order_line` WHERE CAST(`quantity` AS DOUBLE) * ? > ?"
    );

    // A fraction is cut off, which PostgreSQL and MySQL would round.
    let whole = query!(Order::query().select(|o| ((o.total + 0.5) as i64, (o.id + 1) as i32 * 2)));
    assert_eq!(whole.to_sql(&Postgres).sql, r#"SELECT CAST(TRUNC("total" + $1) AS BIGINT), CAST("id" + $2 AS INTEGER) * $3 FROM "orders""#);
    assert_eq!(whole.to_sql(&MySql).sql, "SELECT CAST(TRUNCATE(`total` + ?, 0) AS SIGNED), (`id` + ?) * ? FROM `orders`");
    assert_eq!(whole.to_sql(&Sqlite).sql, r#"SELECT CAST("total" + ? AS INTEGER), ("id" + ?) * ? FROM "orders""#);

    // The mean of a group, and a value that is converted before the query.
    let days = 7i32;
    let sql = query!(Order::query().group_by(|o| o.user_id).select(|g| g.sum(|o| o.total) / g.count() as f64 * f64::from(days))).to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT SUM("total") / CAST(COUNT(*) AS DOUBLE PRECISION) * $1 FROM "orders" GROUP BY "user_id""#);
    assert_eq!(sql.params, [Value::Float(7.0)]);
}

#[test]
fn shuffle_and_reverse() {
    let sql = query!(User::query().where_(|u| u.age > 1)).shuffle().take(3).to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"WHERE "age" > $1 ORDER BY RANDOM() LIMIT 3"#), "{}", sql.sql);
    assert!(User::query().shuffle().to_sql(&MySql).sql.ends_with("ORDER BY RAND()"));

    let sql = query!(User::query().order_by(|u| u.age).then_by_descending(|u| u.id)).reverse().to_sql(&Postgres);
    assert!(sql.sql.ends_with(r#"ORDER BY "age" DESC, "id""#), "{}", sql.sql);
}

#[test]
fn count_by_groups_and_counts() {
    let counts: Queryable<User, (i32, usize)> = query!(User::query().where_(|u| u.id > 0).count_by(|u| u.age));
    assert_eq!(counts.to_sql(&Postgres).sql, r#"SELECT "age", COUNT(*) FROM "users" WHERE "id" > $1 GROUP BY "age""#);
}

#[test]
fn readme_join_and_group_example() {
    let totals = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .where_(|(u, o)| u.age >= 18 && o.total > 0.0)
        .group_by(|(u, _)| u.name)
        .where_(|g| g.count() > 1)
        .order_by_descending(|g| g.sum(|(_, o)| o.total))
        .select(|g| (g.key(), g.count(), g.sum(|(_, o)| o.total))));
    assert_eq!(
        totals.to_sql(&Postgres).sql,
        r#"SELECT "j0"."name", COUNT(*), SUM("j1"."total") FROM "users" AS "j0" INNER JOIN "orders" AS "j1" ON "j0"."id" = "j1"."user_id" WHERE "j0"."age" >= $1 AND "j1"."total" > $2 GROUP BY "j0"."name" HAVING COUNT(*) > $3 ORDER BY SUM("j1"."total") DESC"#
    );
}
