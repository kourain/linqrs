//! SQL written by hand: `from_sql`, `sql_query` and `execute_sql`, like `FromSql`, `SqlQuery<T>`
//! and `ExecuteSql` in Entity Framework.

mod db_common;
mod query_common;

use db_common::SCHEMA;
use futures_util::StreamExt;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{DbContext, DbEnum, Entity, MySql, Postgres, QueryError, Queryable, RawSql, SeaQuery, SharedConnection, SqlQuery, SqlRow, SqlRows, Sqlite, Table, Unordered, Value};
use linqrs::{query, sql};
use query_common::{Order, User};
use sea_query::{MysqlQueryBuilder, PostgresQueryBuilder, SqliteQueryBuilder};

type Conn = SharedConnection<rusqlite::Connection>;

#[derive(DbContext)]
struct Db {
    user: Table<User, Conn>,
    order: Table<Order, Conn>,
}

#[derive(DbContext)]
struct AsyncDb {
    user: Table<User, SharedConnection<SqliteConnection>>,
    order: Table<Order, SharedConnection<SqliteConnection>>,
}

/// Rows that no table has, read by the names of their columns.
#[derive(Entity, Debug, Clone, PartialEq)]
struct Spending {
    name: String,
    #[entity(column = "spent")]
    total: Option<f64>,
}

const SPENDING: &str = "SELECT u.name, sum(o.total) AS spent FROM users u LEFT JOIN orders o ON o.user_id = u.id GROUP BY u.id";

fn open() -> Db {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    Db::new(SharedConnection::new(connection))
}

async fn open_async() -> AsyncDb {
    let db = AsyncDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.execute_sql_async(RawSql::trusted(SCHEMA)).await.unwrap();
    db
}

fn names(users: Vec<User>) -> Vec<String> {
    users.into_iter().map(|user| user.name).collect()
}

fn number(db: &Db, sql: &str) -> i64 {
    db.source().lock().query_row(sql, [], |row| row.get(0)).unwrap()
}

/// What a panic says.
fn panic_of<T>(run: impl FnOnce() -> T) -> String {
    let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err().expect("a panic");
    payload.downcast_ref::<String>().cloned().or_else(|| payload.downcast_ref::<&str>().map(ToString::to_string)).unwrap()
}

// `sql!`

#[test]
fn values_become_parameters() {
    let (name, ages) = ("Eve", (18, 65));
    let sql = sql!("SELECT * FROM users WHERE name = {name} AND age BETWEEN {ages.0} AND {} OR email = {}", ages.1 + 1, None::<String>);
    let expected = SqlQuery {
        sql: "SELECT * FROM users WHERE name = $1 AND age BETWEEN $2 AND $3 OR email = $4".to_owned(),
        params: vec![Value::Text("Eve".into()), Value::Int(18), Value::Int(66), Value::Null],
    };
    assert_eq!(sql.to_sql(&Postgres), expected);
    assert_eq!(sql.to_sql(&MySql).sql, "SELECT * FROM users WHERE name = ? AND age BETWEEN ? AND ? OR email = ?");

    // A pair of braces is one, as in `format!`.
    assert_eq!(sql!("SELECT json_set('{{}}', '$.a', {})", 1.5).to_sql(&Sqlite), SqlQuery { sql: "SELECT json_set('{}', '$.a', ?)".to_owned(), params: vec![Value::Float(1.5)] });
    assert_eq!(sql!(r#"SELECT "id" FROM users"#).to_sql(&Sqlite), SqlQuery { sql: r#"SELECT "id" FROM users"#.to_owned(), params: vec![] });
}

#[test]
fn every_value_that_a_closure_takes_is_a_parameter() {
    let (id, name, bytes, email, missing) = (7i64, String::from("Eve"), vec![1u8, 2], Some("e"), Option::<i32>::None);
    let sql = sql!("{id} {&id} {name} {&name} {name.as_str()} {name.len()} {bytes} {&bytes[..]} {email} {missing} {true} {-id} {{}}");
    let text = |text: &str| Value::Text(text.to_owned());
    assert_eq!(
        sql.to_sql(&Sqlite).params,
        [
            Value::Int(7),
            Value::Int(7),
            text("Eve"),
            text("Eve"),
            text("Eve"),
            Value::Int(3),
            Value::Blob(vec![1, 2]),
            Value::Blob(vec![1, 2]),
            text("e"),
            Value::Null,
            Value::Bool(true),
            Value::Int(-7),
        ]
    );
    assert_eq!((name, bytes), ("Eve".to_owned(), vec![1, 2]));
}

#[test]
fn sql_is_put_into_sql() {
    let adults = sql!("age >= {}", 18);
    let order = RawSql::trusted(["name", "age"].join(", "));
    let sql = sql!("SELECT * FROM users WHERE {adults} AND id < {} AND {adults} ORDER BY {&order}", 5);
    assert_eq!(sql.to_sql(&Postgres).sql, "SELECT * FROM users WHERE age >= $1 AND id < $2 AND age >= $3 ORDER BY name, age");
    assert_eq!(sql.to_sql(&Postgres).params, [Value::Int(18), Value::Int(5), Value::Int(18)]);
    assert_eq!(names(open().user.from_sql(sql).to_list().unwrap()), ["Alice", "Bob", "Chris"]);
}

#[test]
fn text_never_becomes_sql() {
    let db = open();
    let name = "x'; DROP TABLE users; --";
    assert_eq!(db.user.from_sql(sql!("SELECT * FROM users WHERE name = {name}")).to_list().unwrap(), []);
    assert_eq!(db.execute_sql(sql!("UPDATE users SET name = {name} WHERE id = 1")).unwrap(), 1);
    assert_eq!(db.sql_query::<String>(sql!("SELECT name FROM users WHERE id = 1")).to_list().unwrap(), [name]);
}

// `from_sql`

#[test]
fn an_entity_is_read_by_the_names_of_its_columns() {
    let db = open();
    let users = db.user.from_sql(sql!("SELECT 1 AS more, email, age, name, id FROM users WHERE age >= {}", 30));
    assert_eq!(
        users.to_sql(&Postgres).sql,
        r#"SELECT "j0"."id", "j0"."name", "j0"."age", "j0"."email" FROM (SELECT 1 AS more, email, age, name, id FROM users WHERE age >= $1) AS "j0""#
    );
    assert_eq!(names(users.to_list().unwrap()), ["Alice", "Chris"]);
}

/// SQLite takes a quoted name that is no column for a string: `"age" > 18` would hold for every row.
#[test]
fn a_column_that_the_sql_does_not_return_is_an_error() {
    let db = open();
    let users = db.user.from_sql(sql!("SELECT id FROM users"));
    let errors = [
        users.to_list().unwrap_err(),
        query!(users.where_(|u| u.age > 18).select(|u| u.id)).to_list().unwrap_err(),
        query!(users.order_by(|u| u.name).select(|u| u.id)).to_list().unwrap_err(),
        query!(users.where_(|u| u.age > 18)).count().execute().unwrap_err(),
        query!(users.max(|u| u.age)).execute().unwrap_err(),
        query!(users.group_by(|u| u.age).select(|g| g.count())).to_list().unwrap_err(),
        query!(users.join(&db.order, |u| u.age as i64, |o| o.id).select(|(_, o)| o.id)).to_list().unwrap_err(),
        query!(db.order.join(&users, |o| o.id, |u| u.age as i64).select(|(o, _)| o.id)).to_list().unwrap_err(),
        query!(users.where_(|u| u.age > 18)).execute_delete().unwrap_err(),
        query!(db.order.include_one(&users, |o| o.user_id, |u| u.id)).to_list().unwrap_err(),
        query!(db.order.include_many(users.take(1), |o| o.user_id, |u| u.id)).to_list().unwrap_err(),
    ];
    for error in errors {
        assert!(error.to_string().contains("no such column: j"), "{error}");
    }
}

/// So that every use of a missing column is an error, each one is qualified.
#[test]
fn every_column_of_the_sql_is_qualified() {
    let users = User::query().from_sql(sql!("SELECT * FROM users"));
    let filtered = query!(users.where_(|u| {
        !u.name.trim().starts_with(u.email.unwrap_or("x"))
            || [1, 2].contains(&u.age)
            || u.email.is_none()
            || -u.age < 0 && u.age as f64 > 1.5
            || if u.id == 1 { u.age > 2 } else { u.name.replace(u.name, "y") == "y" }
    }));
    let queries = [
        query!(filtered.order_by(|u| u.name.len()).select(|u| (u.id + 1, u.name.to_uppercase()))).to_sql(&Sqlite).sql,
        query!(filtered.group_by(|u| u.age % 2).where_(|g| g.max(|u| u.id) > 3).order_by(|g| g.min(|u| u.name)).select(|g| (g.key(), g.sum(|u| u.id)))).to_sql(&Sqlite).sql,
        filtered.distinct().to_sql(&Sqlite).sql,
        filtered.to_delete_sql(&Sqlite).sql.replace("WHERE \"id\" IN", ""),
        query!(filtered.order_by(|u| u.age)).translate(&SeaQuery).to_string(SqliteQueryBuilder),
    ];
    for sql in queries {
        for column in User::COLUMNS {
            let (all, qualified) = (format!("\"{column}\""), format!("\"j0\".\"{column}\""));
            assert_eq!(sql.matches(&all).count(), sql.matches(&qualified).count(), "{column} in {sql}");
        }
    }
}

#[test]
fn operators_apply_to_the_rows_of_the_sql() {
    let db = open();
    let all = db.user.from_sql(sql!("SELECT * FROM users"));
    let sql = query!(all.where_(|u| u.age >= 18).order_by_descending(|u| u.name).skip(1).take(2)).to_sql(&Sqlite).sql;
    assert_eq!(
        sql,
        r#"SELECT "j0"."id", "j0"."name", "j0"."age", "j0"."email" FROM (SELECT * FROM users) AS "j0" WHERE "j0"."age" >= ? ORDER BY "j0"."name" DESC LIMIT 2 OFFSET 1"#
    );

    // The same as on the table.
    macro_rules! same {
        ($(|$users:ident| $run:expr;)+) => {
            $(
                let run = |$users: &Table<User, Conn>| $run.unwrap();
                assert_eq!(run(&all), run(&db.user), stringify!($run));
            )+
        };
    }
    same! {
        |users| users.to_list();
        |users| query!(users.where_(|u| u.age >= 18 && u.email != None).order_by_descending(|u| u.name)).to_list();
        |users| query!(users.order_by(|u| u.age).then_by_descending(|u| u.id).select(|u| (u.id, u.name.to_uppercase()))).to_list();
        |users| query!(users.order_by(|u| u.id).skip(1).take(3).where_(|u| u.age != 34).order_by(|u| u.name)).to_list();
        |users| query!(users.select(|u| u.age).distinct().order_by(|u| u.age)).to_list();
        |users| query!(users.group_by(|u| u.age).where_(|g| g.count() > 1).select(|g| (g.key(), g.count(), g.max(|u| u.name)))).to_list();
        |users| query!(users.where_(|u| u.age < 30).select(|u| u.id).union(users.where_(|u| u.id > 4).select(|u| u.id)).order_by(|u| u.id)).to_list();
        |users| query!(users.join(&db.order, |u| u.id, |o| o.user_id).where_(|(u, o)| u.age > 17 || o.total > 5.0).order_by(|(_, o)| o.id)).to_list();
        |users| query!(db.order.left_join(users.where_(|u| u.age < 30), |o| o.user_id, |u| u.id).order_by(|(o, _)| o.id)).to_list();
        |users| query!(db.order.right_join(users, |o| o.user_id, |u| u.id).where_(|(o, _)| o.id != 1).order_by(|(_, u)| u.id).select(|(_, u)| u.id)).to_list();
        |users| query!(users.include_many(&db.order, |u| u.id, |o| o.user_id)).to_list();
        |users| query!(db.order.include_one(users, |o| o.user_id, |u| u.id)).to_list();
        |users| query!(db.order.include_many(users.order_by_descending(|u| u.id).take(1), |o| o.user_id, |u| u.id)).to_list();
        |users| query!(users.where_(|u| u.name == "Bob")).single().execute();
        |users| query!(users.order_by(|u| u.age)).last().execute();
        |users| users.find(4).execute();
        |users| users.element_at_or_default(9).execute();
        |users| query!(users.min_by(|u| u.age)).execute();
        |users| query!(users.where_(|u| u.age > 17)).count().execute();
        |users| users.take(3).count().execute();
        |users| query!(users.where_(|u| u.age > 65)).any().execute();
        |users| query!(users.all(|u| u.age > 17)).execute();
        |users| query!(users.select(|u| u.name)).contains("Eve").execute();
        |users| query!(users.sum(|u| u.age)).execute();
        |users| query!(users.where_(|u| u.age > 17).average(|u| u.age)).execute();
        |users| query!(users.select(|u| u.age).distinct().max(|u| u.age)).execute();
    }
}

#[test]
fn rows_of_the_sql_may_be_missing_in_an_outer_join() {
    let db = open();
    let young = db.user.from_sql(sql!("SELECT * FROM users WHERE age < {}", 30));
    let orders = query!(db.order.left_join(&young, |o| o.user_id, |u| u.id).order_by(|(o, _)| o.id));
    assert_eq!(
        query!(orders.select(|(o, u)| (o.id, u.name))).to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j1"."name" FROM "orders" AS "j0" LEFT JOIN (SELECT * FROM users WHERE age < ?) AS "j1" ON "j0"."user_id" = "j1"."id" ORDER BY "j0"."id""#
    );
    let found: Vec<_> = orders.to_list().unwrap().into_iter().map(|(order, user)| (order.id, user.map(|user| user.name))).collect();
    assert_eq!(found, [(1, Some("Anna".to_owned())), (2, Some("Anna".to_owned())), (3, None), (4, None)]);
    // A row that is missing is not named Anna.
    assert_eq!(query!(orders.where_(|(_, u)| u.name != "Anna").select(|(o, _)| o.id)).to_list().unwrap(), [3, 4]);
}

#[test]
fn the_end_of_the_sql_does_not_end_the_query() {
    let db = open();
    let sql = [sql!("SELECT * FROM users WHERE id > {} ;\n", 3), sql!("SELECT * FROM users WHERE id > {} -- the last ones", 3), sql!("-- the last ones;\nSELECT * FROM users WHERE id > {}; ; -- done", 3)];
    for sql in sql {
        assert_eq!(names(db.user.from_sql(sql.clone()).to_list().unwrap()), ["Chris", "Eve"], "{sql:?}");
        assert_eq!(query!(db.user.from_sql(sql).where_(|u| u.age < 30)).count().execute().unwrap(), 1);
    }
}

#[test]
fn the_order_of_the_sql_is_kept() {
    let db = open();
    let users = db.user.from_sql(sql!("SELECT * FROM users ORDER BY name DESC"));
    assert_eq!(names(users.to_list().unwrap()), ["Eve", "Chris", "Bob", "Anna", "Alice"]);
    assert_eq!(names(query!(users.where_(|u| u.id < 5)).to_list().unwrap()), ["Chris", "Bob", "Anna", "Alice"]);
    assert_eq!(users.first().execute().unwrap().name, "Eve");
    let names = db.sql_query::<String>(sql!("SELECT name FROM users ORDER BY name DESC"));
    assert_eq!(names.first().execute().unwrap(), "Eve");
    assert_eq!(query!(names.where_(|name| name.len() == 5).skip(1)).to_list().unwrap(), ["Alice"]);
}

#[test]
fn from_sql_starts_a_query() {
    let db = open();
    let message = panic_of(|| query!(db.user.where_(|u| u.id == 1)).from_sql(sql!("SELECT * FROM users")));
    assert_eq!(message, "`from_sql` starts a query: call it on the table, before `where_`, `take` and the other operators");
    assert!(db.user.as_no_tracking().from_sql(sql!("SELECT * FROM users")).model().no_tracking);
}

#[test]
fn entities_of_the_sql_are_tracked() {
    let db = open();
    let mut eve = db.user.from_sql(sql!("SELECT * FROM users WHERE name = {}", "Eve")).single().execute().unwrap();
    assert_eq!(db.source().tracked_count(), 1);
    eve.age = 26;
    db.user.update(&eve);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).sql, r#"UPDATE "users" SET "age" = ? WHERE "id" = ?"#);
    db.save_changes().unwrap();
    assert_eq!(number(&db, "SELECT age FROM users WHERE id = 5"), 26);
}

#[test]
fn rows_of_the_sql_are_updated_and_deleted() {
    let db = open();
    let spenders = db.user.from_sql(sql!("SELECT u.* FROM users u JOIN orders o ON o.user_id = u.id WHERE o.total > {}", 5));
    assert_eq!(
        query!(spenders.where_(|u| u.age < 60)).to_delete_sql(&Sqlite).sql,
        r#"DELETE FROM "users" WHERE "id" IN (SELECT "j0"."id" FROM (SELECT u.* FROM users u JOIN orders o ON o.user_id = u.id WHERE o.total > ?) AS "j0" WHERE "j0"."age" < ?)"#
    );
    assert_eq!(query!(spenders.execute_update(|u| u.age.set(u.age + 1))).unwrap(), 3);
    assert_eq!(query!(db.user.order_by(|u| u.id).select(|u| u.age)).to_list().unwrap(), [18, 25, 35, 66, 25]);
    assert_eq!(query!(spenders.where_(|u| u.age < 60)).execute_delete().unwrap(), 2);
    assert_eq!(names(db.user.to_list().unwrap()), ["Bob", "Chris", "Eve"]);
}

// `sql_query`

#[test]
fn values_are_read_by_their_position() {
    let db = open();
    let ages: Queryable<SqlRows<i32>, i32, Unordered, Conn> = db.sql_query(sql!("SELECT age FROM users WHERE id < {} ORDER BY id;", 4));
    // The SQL as it is, when nothing is added.
    assert_eq!(ages.to_sql(&Sqlite).sql, "SELECT age FROM users WHERE id < ? ORDER BY id;");
    assert_eq!(ages.to_list().unwrap(), [17, 25, 34]);

    let rows = db.sql_query::<(String, Option<String>, usize)>(sql!("SELECT name, email, length(name) FROM users WHERE id IN (2, 5)"));
    assert_eq!(rows.to_list().unwrap(), [("Bob".to_owned(), None, 3), ("Eve".to_owned(), Some("eve@example.com".to_owned()), 3)]);
    let error = db.sql_query::<String>(sql!("SELECT email FROM users WHERE id = 2")).to_list().unwrap_err();
    assert!(matches!(error, QueryError::Conversion { column: 0, found: Value::Null, .. }), "{error}");
}

#[test]
fn operators_apply_to_values() {
    let db = open();
    let ages = db.sql_query::<i32>(sql!("SELECT age FROM users"));
    let sql = query!(ages.where_(|age| age > 17).order_by_descending(|age| age)).to_sql(&Sqlite).sql;
    assert_eq!(
        sql,
        r#"SELECT "j0"."value" FROM (WITH j0(value) AS (SELECT age FROM users) SELECT * FROM j0) AS "j0" WHERE "j0"."value" > ? ORDER BY "j0"."value" DESC"#
    );
    assert_eq!(query!(ages.where_(|age| age > 17).order_by_descending(|age| age)).to_list().unwrap(), [65, 34, 25, 25]);
    assert_eq!(query!(ages.distinct().order_by(|age| age).select(|age| age * 2)).to_list().unwrap(), [34, 50, 68, 130]);
    let mut doubled = query!(ages.select(|age| age * 2)).to_list().unwrap();
    doubled.sort();
    assert_eq!(doubled, [34, 50, 50, 68, 130]);
    assert_eq!(query!(ages.order_by(|age| age).skip(1).take(2).where_(|age| [25, 65].contains(&age))).to_list().unwrap(), [25, 25]);
    assert_eq!(query!(ages.where_(|age| [17, 65].contains(age)).sum(|age| age)).execute().unwrap(), 82);
    assert_eq!(query!(ages.group_by(|age| age).where_(|g| g.count() > 1).select(|g| g.key())).to_list().unwrap(), [25]);
    assert_eq!((ages.count().execute().unwrap(), ages.any().execute().unwrap(), ages.contains(&34).execute().unwrap()), (5, true, true));
    assert_eq!(ages.union(db.sql_query::<i32>(sql!("SELECT 25 UNION ALL SELECT 99"))).count().execute().unwrap(), 5);

    // The columns of a tuple, by position or by the names of a pattern.
    let counts = db.sql_query::<(i64, usize)>(sql!("SELECT user_id, count(*) FROM orders GROUP BY user_id"));
    assert_eq!(query!(counts.where_(|row| row.1 > 1)).to_list().unwrap(), [(1, 2)]);
    assert_eq!(query!(counts.where_(|(_, count)| count == 1).order_by_descending(|(user, _)| user).select(|(user, count)| (user, count + 1))).to_list().unwrap(), [(4, 2), (3, 2)]);
    let joined = query!(counts.join(&db.user, |(user, _)| user, |u| u.id).order_by(|(_, u)| u.name).select(|((_, count), u)| (u.name, count)));
    assert_eq!(joined.to_list().unwrap(), [("Alice".to_owned(), 1), ("Anna".to_owned(), 2), ("Chris".to_owned(), 1)]);

    // On the inner side of a join.
    let names = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let joined = query!(db.user.join(&counts, |u| u.id, |(user, _)| user).where_(|(u, (_, count))| u.age > 17 || count > 1).order_by(|(u, _)| u.id));
    assert_eq!(
        joined.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id", "j0"."name", "j0"."age", "j0"."email", "j1"."c0", "j1"."c1" FROM "users" AS "j0" INNER JOIN (WITH j1(c0, c1) AS (SELECT user_id, count(*) FROM orders GROUP BY user_id) SELECT * FROM j1) AS "j1" ON "j0"."id" = "j1"."c0" WHERE "j0"."age" > ? OR "j1"."c1" > ? ORDER BY "j0"."id""#
    );
    assert_eq!(joined.to_list().unwrap().into_iter().map(|(user, count)| (user.name, count)).collect::<Vec<_>>(), [("Anna".to_owned(), (1, 2)), ("Alice".to_owned(), (3, 1)), ("Chris".to_owned(), (4, 1))]);
    let ids = db.sql_query::<i64>(sql!("SELECT id FROM users WHERE age < {}", 30));
    let without = query!(db.order.left_join(&ids, |o| o.user_id, |id| id).order_by(|(o, _)| o.id));
    assert_eq!(without.to_list().unwrap().into_iter().map(|(order, id)| (order.id, id)).collect::<Vec<_>>(), [(1, Some(1)), (2, Some(1)), (3, None), (4, None)]);
    assert_eq!(query!(without.where_(|(_, id)| id != 1).select(|(o, _)| o.id)).to_list().unwrap(), [3, 4]);
    let young = query!(ids.where_(|id| id > 1));
    let unsold = query!(db.order.right_join(&young, |o| o.user_id, |id| id).order_by(|(_, id)| id)).to_list().unwrap();
    assert_eq!(unsold.into_iter().map(|(order, id)| (order.is_none(), id)).collect::<Vec<_>>(), [(true, 2), (true, 5)]);
    let pairs = query!(db.user.where_(|u| u.id == 1).select_many(ages.where_(|age| age > 30)).order_by(|(_, age)| age).select(|(u, age)| (u.name, age)));
    assert_eq!(pairs.to_list().unwrap(), [("Anna".to_owned(), 34), ("Anna".to_owned(), 65)]);
    let three = query!(db.user.join(&db.order, |u| u.id, |o| o.user_id).join(&counts, |(u, _)| u.id, |(user, _)| user).where_(|(_, (_, count))| count > 1).select(|((u, o), (_, count))| (u.name, o.id, count)).order_by(|((_, o), _)| o.id));
    assert_eq!(three.to_list().unwrap(), [("Anna".to_owned(), 1, 2), ("Anna".to_owned(), 2, 2)]);
    // A `select` before the join chooses what is read, and the closures still take the columns of the SQL.
    let swapped = query!(db.sql_query::<(i64, i64)>(sql!("SELECT user_id, count(*) FROM orders GROUP BY user_id")).select(|(user, count)| (count, user)));
    let swapped = query!(db.user.join(swapped, |u| u.id, |(user, _)| user).order_by(|(u, _)| u.id)).to_list().unwrap();
    assert_eq!(swapped.into_iter().map(|(user, row)| (user.id, row)).collect::<Vec<_>>(), [(1, (2, 1)), (3, (1, 3)), (4, (1, 4))]);
    let missing = panic_of(|| query!(db.user.join(ages.select(|age| age + 1), |u| u.age, |age| age)));
    assert!(missing.contains("no column `value`") && missing.contains("or a join, only the columns that `select` chose"), "{missing}");
    let spending = db.sql_query::<Spending>(RawSql::trusted(SPENDING));
    let spenders = query!(db.user.join(&spending, |u| u.name, |s| s.name).where_(|(_, s)| s.total > Some(9.0)).order_by(|(u, _)| u.name).select(|(u, _)| u.name));
    assert_eq!(spenders.to_list().unwrap(), names("Alice Anna"));

    // The methods of a value.
    let emails = db.sql_query::<Option<String>>(sql!("SELECT email FROM users"));
    assert_eq!(query!(emails.where_(|email| email.is_none())).count().execute().unwrap(), 1);
    assert_eq!(query!(emails.where_(|email| email != None).select(|email| email.unwrap_or("")).where_(|email| email.unwrap_or("").starts_with("a"))).count().execute().unwrap(), 2);
    let names = db.sql_query::<String>(sql!("SELECT name FROM users"));
    assert_eq!(query!(names.where_(|name| name.contains("li") || name.len() == 4).select(|name| name.to_uppercase())).to_list().unwrap(), ["ANNA", "ALICE"]);
    // `NULL` among the values does not hide that one is missing.
    assert!(!emails.contains(&Some("none@example.com")).execute().unwrap());
}

/// Entity Framework needs the name `Value` for the column here.
#[test]
fn one_value_needs_no_name() {
    let db = open();
    assert_eq!(db.sql_query::<i64>(sql!("SELECT count(*) FROM users WHERE age > {}", 20)).first().execute().unwrap(), 4);
    assert_eq!(db.sql_query::<i64>(sql!("SELECT count(*) FROM users")).single().execute().unwrap(), 5);
    assert_eq!(db.sql_query::<Option<f64>>(sql!("SELECT max(total) FROM orders WHERE id > {}", 9)).single().execute().unwrap(), None);
    let ids = db.sql_query::<i64>(sql!("SELECT id FROM users ORDER BY id"));
    assert!(matches!(ids.single().execute(), Err(QueryError::MoreThanOneElement)));
    assert_eq!((ids.element_at(2).execute().unwrap(), ids.element_at_or_default(7).execute().unwrap()), (3, None));
}

/// SQLite's own math functions are missing in the drivers.
#[test]
fn the_functions_of_closures_are_there_in_any_letter_case() {
    for name in ["floor", "Floor", "FLOOR"] {
        let floor = open().sql_query::<f64>(sql!("SELECT {}({})", RawSql::trusted(name), 2.5));
        assert_eq!(floor.single().execute().unwrap(), 2.0);
    }
}

#[test]
fn a_struct_is_read_by_the_names_of_its_columns() {
    let db = open();
    let spending = db.sql_query::<Spending>(sql!("{}", RawSql::trusted(SPENDING)));
    let anna = Spending { name: "Anna".into(), total: Some(15.0) };
    assert_eq!(spending.first().execute().unwrap(), anna);
    assert_eq!(query!(spending.where_(|s| s.total > Some(10.0)).order_by_descending(|s| s.total)).to_list().unwrap(), [Spending { name: "Alice".into(), total: Some(20.0) }, anna]);
    assert_eq!(query!(spending.where_(|s| s.total == None).select(|s| s.name)).to_list().unwrap(), ["Bob", "Eve"]);

    // The rows are no rows of a table, so nothing is tracked.
    assert_eq!(names(db.sql_query::<User>(sql!("SELECT * FROM users WHERE id = 1")).to_list().unwrap()), ["Anna"]);
    assert_eq!(query!(db.user.join(&spending, |u| u.name, |s| s.name)).to_list().unwrap().len(), 5);
    assert_eq!(db.source().tracked_count(), 0);
    let ids = db.sql_query::<i64>(sql!("SELECT id FROM users WHERE id < {}", 3));
    assert_eq!(query!(db.user.join(&ids, |u| u.id, |id| id)).to_list().unwrap().len(), 2);
    assert_eq!(db.source().tracked_count(), 2);
}

#[test]
fn an_enum_is_a_value() {
    #[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
    #[db_enum(text)]
    enum Group {
        Adult,
        Minor,
    }
    let db = open();
    let groups = db.sql_query::<(Group, usize)>(sql!("SELECT iif(age < 18, {}, {}), count(*) FROM users GROUP BY 1", Group::Minor, Group::Adult));
    assert_eq!(query!(groups.order_by(|(group, _)| group)).to_list().unwrap(), [(Group::Adult, 4), (Group::Minor, 1)]);
    assert_eq!(query!(groups.where_(|(group, _)| group == Group::Minor)).to_list().unwrap(), [(Group::Minor, 1)]);
}

#[test]
fn a_statement_that_returns_rows_runs_as_it_is() {
    let db = open();
    let older = |id: i64| db.sql_query::<(String, i32)>(sql!("UPDATE users SET age = age + 1 WHERE id >= {id} RETURNING name, age"));
    assert_eq!(older(4).to_list().unwrap(), [("Chris".to_owned(), 66), ("Eve".to_owned(), 26)]);
    assert_eq!(older(5).first().execute().unwrap(), ("Eve".to_owned(), 27));
    assert_eq!(older(9).first_or_default().execute().unwrap(), None);
    assert!(matches!(older(4).single().execute(), Err(QueryError::MoreThanOneElement)));
    assert_eq!(number(&db, "SELECT sum(age) FROM users"), 166 + 2 + 1 + 2);
    assert_eq!(db.sql_query::<i64>(sql!("  /* a setting */ PRAGMA user_version")).single().execute().unwrap(), 0);

    // It is no part of a larger query.
    let expected = "SQL that starts with `UPDATE` cannot be part of a larger query, as only a `SELECT` can: read its rows as values or tuples, with `to_list`, `first` or `single` of `sql_query`";
    assert_eq!(panic_of(|| query!(older(4).where_(|(_, age)| age > 30)).to_list()), expected);
    assert_eq!(panic_of(|| older(4).take(1).to_list()), expected);
    assert_eq!(panic_of(|| older(4).count().execute()), expected);
    assert_eq!(panic_of(|| db.user.from_sql(sql!("UPDATE users SET age = 1 RETURNING *")).to_list()), expected);
    assert_eq!(panic_of(|| db.sql_query::<User>(sql!("UPDATE users SET age = 1 RETURNING *")).first().execute()), expected);
    assert_eq!(number(&db, "SELECT sum(age) FROM users"), 171);
}

// `execute_sql`

const PARENTS: &str = "PRAGMA foreign_keys = ON;
    CREATE TABLE parents (id INTEGER PRIMARY KEY);
    CREATE TABLE children (parent INTEGER REFERENCES parents ON DELETE CASCADE);
    INSERT INTO parents VALUES (1), (2);
    INSERT INTO children VALUES (1), (1), (2), (2), (2);";

#[test]
fn execute_sql_returns_the_number_of_rows() {
    let db = open();
    assert_eq!(db.execute_sql(sql!("DELETE FROM orders WHERE total < {}", 9)).unwrap(), 2);
    assert_eq!(db.execute_sql(sql!("INSERT INTO users (id, name, age) VALUES ({}, {}, {}) ON CONFLICT (id) DO UPDATE SET age = excluded.age", 5, "Eve", 30)).unwrap(), 1);
    assert_eq!(number(&db, "SELECT age FROM users WHERE id = 5"), 30);
    // The rows it returns are not read, but it runs to the end.
    assert_eq!(db.execute_sql(sql!("UPDATE users SET age = 0 RETURNING id")).unwrap(), 5);
    assert_eq!(number(&db, "SELECT sum(age) FROM users"), 0);

    // SQLite keeps the number of the last statement that changed rows.
    for sql in [sql!("CREATE TABLE logs (text TEXT)"), sql!("PRAGMA user_version = 3"), sql!("PRAGMA user_version"), sql!("SELECT * FROM users"), sql!("DELETE FROM users WHERE id > {}", 9), sql!("")] {
        assert_eq!(db.execute_sql(sql.clone()).unwrap(), 0, "{sql:?}");
    }
    // The rows that the foreign key deletes are not among them.
    assert_eq!(db.execute_sql(RawSql::trusted(PARENTS)).unwrap(), 7);
    assert_eq!(db.execute_sql(sql!("DELETE FROM parents WHERE id = {}", 1)).unwrap(), 1);
    assert_eq!(db.execute_sql(sql!("DELETE FROM parents WHERE id = {};", 2)).unwrap(), 1);
    assert_eq!(number(&db, "SELECT count(*) FROM children"), 0);
    let error = db.execute_sql(sql!("DELETE FROM missing")).unwrap_err();
    assert!(error.to_string().contains("no such table: missing"), "{error}");
}

#[test]
fn execute_sql_runs_several_statements() {
    let db = open();
    let sql = sql!("CREATE TABLE logs (text TEXT); INSERT INTO logs VALUES ({}), ({}); UPDATE users SET name = {} WHERE id = {}; -- done", "a", "b;", "Zoe", 2);
    assert_eq!(db.execute_sql(sql).unwrap(), 3);
    assert_eq!(db.sql_query::<String>(sql!("SELECT text FROM logs UNION ALL SELECT name FROM users WHERE id = 2")).to_list().unwrap(), ["a", "b;", "Zoe"]);
    // Each is done on its own, as in Entity Framework: a transaction makes them one.
    let error = db.execute_sql(sql!("DELETE FROM logs; DELETE FROM missing")).unwrap_err();
    assert!(error.to_string().contains("no such table: missing"), "{error}");
    assert_eq!(number(&db, "SELECT count(*) FROM logs"), 0);
}

#[test]
fn raw_sql_is_part_of_the_transaction() {
    let db = open();
    let transaction = db.begin_transaction().unwrap();
    assert_eq!(db.execute_sql(sql!("DELETE FROM orders")).unwrap(), 4);
    assert_eq!(db.sql_query::<i64>(sql!("SELECT count(*) FROM orders")).single().execute().unwrap(), 0);
    transaction.rollback().unwrap();
    assert_eq!(db.order.count().execute().unwrap(), 4);
}

#[test]
fn raw_sql_runs_without_a_context() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    assert_eq!(sql!("DELETE FROM users WHERE id = {}", 1).execute_on(&connection).unwrap(), 1);
    assert_eq!(names(User::query().from_sql(sql!("SELECT * FROM users WHERE id < {}", 4)).to_list_on(&connection).unwrap()), ["Bob", "Alice"]);
    assert_eq!(sql!("SELECT count(*) FROM users").query::<usize>().single().execute_on(&connection).unwrap(), 4);
    assert_eq!(sql!("SELECT id FROM users").query::<i64>().with_source(&connection).to_list().unwrap(), [2, 3, 4, 5]);

    let conn = SharedConnection::new(connection);
    assert_eq!(conn.execute_sql(sql!("DELETE FROM users WHERE id = {}", 2)).unwrap(), 1);
    assert_eq!(conn.sql_query::<i64>(sql!("SELECT id FROM users")).to_list().unwrap(), [3, 4, 5]);
    let results = conn.batch((conn.sql_query::<i64>(sql!("SELECT max(id) FROM users")).single(), User::query().from_sql(sql!("SELECT * FROM users WHERE id = {}", 4))));
    let (last, users) = results.unwrap();
    assert_eq!((last, names(users)), (5, vec!["Chris".to_owned()]));
}

// `sea-query`

#[test]
fn sea_query_writes_raw_sql_for_every_backend() {
    let all = query!(User::query().from_sql(sql!("SELECT * FROM users;")).select(|u| u.id)).translate(&SeaQuery);
    assert_eq!(all.to_string(PostgresQueryBuilder), r#"SELECT "j0"."id" FROM (SELECT * FROM users) AS "j0""#);
    assert_eq!(all.to_string(MysqlQueryBuilder), "SELECT `j0`.`id` FROM (SELECT * FROM users) AS `j0`");

    // The SQL is outside the comments of the backend: PostgreSQL nests comments, the others do not.
    let adults = query!(User::query().from_sql(sql!("SELECT * FROM users WHERE age > {} AND name <> {}", 18, "?")).where_(|u| u.id < 9).select(|u| u.id)).translate(&SeaQuery);
    let (sql, values) = adults.build(PostgresQueryBuilder);
    assert_eq!(sql, "SELECT \"j0\".\"id\" FROM (/* /* */ ? ? ? ? ? */ SELECT * FROM users WHERE age >  $1  AND name <>  $2\n) AS \"j0\" WHERE \"j0\".\"id\" < $3");
    assert_eq!(values.0, [sea_query::Value::BigInt(Some(18)), sea_query::Value::String(Some("?".into())), sea_query::Value::BigInt(Some(9))]);
    let (sql, values) = adults.build(MysqlQueryBuilder);
    assert_eq!(sql, "SELECT `j0`.`id` FROM (/* /* */ SELECT * FROM users WHERE age >  ?  AND name <>  ? -- $6 $1 $2 $3 $4\n) AS `j0` WHERE `j0`.`id` < ?");
    assert_eq!(values.0.len(), 3);
}

/// The text runs, with the same rows as the SQL of the crate.
#[test]
fn raw_sql_from_sea_query_runs() {
    fn rows_like<T: SqlRow>(_: &[T], db: &Db, sql: String) -> Vec<T> {
        db.sql_query(RawSql::trusted(sql)).to_list().unwrap()
    }
    let db = open();
    let users = db.user.from_sql(sql!("SELECT * FROM users WHERE name <> {} -- it's '?' $1\n AND age > {}", "a'?$1", 17));
    let ages = db.sql_query::<i32>(sql!("SELECT age FROM users WHERE id > {}; -- all", 1));
    let pairs = db.sql_query::<(i64, usize)>(sql!("SELECT user_id, count(*) FROM orders GROUP BY 1"));
    macro_rules! same {
        ($($query:expr;)+) => {
            $(
                let query = $query;
                let expected = query.to_list().unwrap();
                assert!(!expected.is_empty());
                let statement = query.translate(&SeaQuery);
                let text = statement.to_string(SqliteQueryBuilder);
                assert_eq!(rows_like(&expected, &db, text.clone()), expected, "{text}");
                // With its placeholders, as it is prepared.
                let (sql, values) = statement.build(SqliteQueryBuilder);
                assert_eq!(db.source().lock().prepare(&sql).unwrap().parameter_count(), values.0.len());
            )+
        };
    }
    same! {
        query!(users.where_(|u| u.id < 5).order_by_descending(|u| u.name).select(|u| (u.id, u.name)));
        query!(ages.where_(|age| age < 60).order_by(|age| age));
        ages.clone();
        query!(pairs.join(&users, |(user, _)| user, |u| u.id).order_by(|(_, u)| u.id).select(|((_, count), u)| (u.name, count)));
        query!(db.order.left_join(&users, |o| o.user_id, |u| u.id).where_(|(_, u)| u.name != "Alice").order_by(|(o, _)| o.id).select(|(o, _)| o.id));
        query!(db.user.join(&pairs, |u| u.id, |(user, _)| user).order_by(|(u, _)| u.id).select(|(u, (_, count))| (u.name, count)));
        query!(db.user.select_many(query!(ages.where_(|age| age < 30))).order_by(|(u, _)| u.id).select(|(u, age)| (u.id, age)));
        query!(users.select(|u| u.age).union(&ages).order_by(|u| u.age));
        query!(users.group_by(|u| u.age).order_by(|g| g.key()).select(|g| (g.key(), g.count())));
    }
}

// Async

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    pool
}

#[tokio::test]
async fn raw_sql_on_an_async_context() {
    let db = open_async().await;
    let min_age = 20;
    let users = query!(db.user.from_sql(sql!("SELECT * FROM users WHERE age > {min_age}")).where_(|u| u.email != None).order_by(|u| u.name));
    assert_eq!(names(users.to_list_async().await.unwrap()), ["Alice", "Chris", "Eve"]);
    assert_eq!(users.first_async().await.unwrap().name, "Alice");
    assert_eq!(db.source().tracked_count(), 3);
    let with_orders = query!(db.user.from_sql(sql!("SELECT * FROM users WHERE id = 1")).include_many(&db.order, |u| u.id, |o| o.user_id));
    assert_eq!(with_orders.to_list_async().await.unwrap()[0].1.len(), 2);

    let ages = db.sql_query::<i32>(sql!("SELECT age FROM users"));
    assert_eq!(query!(ages.where_(|age| age < 30).order_by(|age| age)).to_list_async().await.unwrap(), [17, 25, 25]);
    let streamed: Vec<i32> = ages.as_stream().map(|age| age.unwrap()).collect().await;
    assert_eq!(streamed, [17, 25, 34, 65, 25]);
    assert_eq!(db.sql_query::<i64>(sql!("SELECT count(*) FROM users")).single_async().await.unwrap(), 5);
    let older = db.sql_query::<i32>(sql!("UPDATE users SET age = age + 1 WHERE id = {} RETURNING age", 1));
    assert_eq!(older.first_async().await.unwrap(), 18);

    // A missing column is an error here too.
    let error = query!(db.user.from_sql(sql!("SELECT id FROM users")).where_(|u| u.age > 18)).count_async().await.unwrap_err();
    assert!(error.to_string().contains("no such column: j0."), "{error}");
}

#[tokio::test]
async fn execute_sql_on_an_async_context() {
    let db = open_async().await;
    assert_eq!(db.execute_sql_async(sql!("DELETE FROM orders WHERE total < {}", 9)).await.unwrap(), 2);
    assert_eq!(db.execute_sql_async(sql!("UPDATE users SET age = 0 RETURNING id")).await.unwrap(), 5);
    for sql in [sql!("CREATE TABLE logs (text TEXT)"), sql!("PRAGMA user_version = 3"), sql!("PRAGMA user_version"), sql!("SELECT * FROM users"), sql!("DELETE FROM users WHERE id > {}", 9), sql!("")] {
        assert_eq!(db.execute_sql_async(sql.clone()).await.unwrap(), 0, "{sql:?}");
    }
    assert_eq!(db.execute_sql_async(RawSql::trusted(PARENTS)).await.unwrap(), 7);
    assert_eq!(db.execute_sql_async(sql!("DELETE FROM parents WHERE id = {}", 1)).await.unwrap(), 1);
    assert_eq!(db.execute_sql_async(sql!("DELETE FROM parents WHERE id = {};", 2)).await.unwrap(), 1);
    let sql = sql!("INSERT INTO logs VALUES ({}), ({}); CREATE TABLE more (id INT); UPDATE users SET name = {} WHERE id = {}; -- done", "a", "b;", "Zoe", 2);
    assert_eq!(db.execute_sql_async(sql).await.unwrap(), 3);
    assert_eq!(db.sql_query::<String>(sql!("SELECT text FROM logs UNION ALL SELECT name FROM users WHERE id = 2")).to_list_async().await.unwrap(), ["a", "b;", "Zoe"]);

    let transaction = db.begin_transaction_async().await.unwrap();
    assert_eq!(db.execute_sql_async(sql!("DELETE FROM users")).await.unwrap(), 5);
    transaction.rollback_async().await.unwrap();
    assert_eq!(db.user.count_async().await.unwrap(), 5);
}

#[tokio::test]
async fn raw_sql_on_a_pool() {
    let pool = pool().await;
    // The futures borrow nothing, so that they can run on a task of their own.
    let deleted = {
        let id = 1;
        SharedConnection::acquire(&pool).await.unwrap().execute_sql_async(sql!("DELETE FROM users WHERE id = {id}"))
    };
    assert_eq!(tokio::spawn(deleted).await.unwrap().unwrap(), 1);
    assert_eq!(sql!("DELETE FROM users WHERE id = {}", 2).execute_on_async(&pool).await.unwrap(), 1);
    assert_eq!(names(User::query().from_sql(sql!("SELECT * FROM users")).to_list_on_async(&pool).await.unwrap()), ["Alice", "Chris", "Eve"]);
    let users: Table<User, SqlitePool> = Table::from_source(pool.clone());
    let listed = tokio::spawn(users.from_sql(sql!("SELECT * FROM users WHERE id = {}", 5)).to_list_async());
    assert_eq!(names(listed.await.unwrap().unwrap()), ["Eve"]);
    assert_eq!(sql!("SELECT count(*) FROM users").query::<usize>().with_source(pool).single_async().await.unwrap(), 3);
}
