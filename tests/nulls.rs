//! What `NULL` does in conditions: a comparison with it is true or false as in Rust and C#, not
//! unknown as in SQL, like the null semantics of Entity Framework.

mod db_common;
mod query_common;

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::Executor as _;
use linqrs::query::sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use linqrs::query::{Entity, MySql, Postgres, Sqlite, Table};
use query_common::{Order, User};

/// In the table of `SCHEMA`, Bob (2) is the user without an email, and Bob (2) and Eve (5) have
/// no orders.
fn open() -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
}

type Users<'a> = Table<User, &'a rusqlite::Connection>;
type Orders<'a> = Table<Order, &'a rusqlite::Connection>;

fn condition(sql: &str) -> &str {
    sql.split_once(" WHERE ").map_or(sql, |(_, condition)| condition)
}

#[test]
fn a_missing_value_differs_from_any_value() {
    let connection = open();
    let users: Users = Table::from_source(&connection);
    let anna = Some("anna@example.com");
    let others = query!(users.where_(|u| u.email != anna).select(|u| u.id));
    assert_eq!(condition(&others.to_sql(&Sqlite).sql), r#""email" <> ? OR "email" IS NULL"#);
    assert_eq!(others.to_list().unwrap(), [2, 3, 4, 5]);
    let others = query!(users.where_(|u| !(u.email == anna)).select(|u| u.id));
    assert_eq!(condition(&others.to_sql(&Postgres).sql), r#""email" <> $1 OR "email" IS NULL"#);
    assert_eq!(others.to_list().unwrap(), [2, 3, 4, 5]);
    assert_eq!(query!(users.where_(|u| !(u.email != anna)).select(|u| u.id)).to_list().unwrap(), [1]);

    // `=` finds no `NULL` anyway, and a column that cannot be `NULL` needs no check.
    assert_eq!(condition(&query!(users.where_(|u| u.email == anna)).to_sql(&Sqlite).sql), r#""email" = ?"#);
    assert_eq!(condition(&query!(users.where_(|u| u.name != "Anna" && !(u.age == 3))).to_sql(&Sqlite).sql), r#""name" <> ? AND NOT "age" = ?"#);
    let nobody: Option<String> = None;
    assert_eq!(condition(&query!(users.where_(|u| u.email != nobody)).to_sql(&Sqlite).sql), r#""email" IS NOT NULL"#);
}

#[test]
fn a_column_that_is_tested_needs_no_other_check() {
    let sql = query!(User::query().where_(|u| u.email.is_some() && u.email != Some("a") && u.age > 1)).to_sql(&MySql).sql;
    assert_eq!(condition(&sql), "`email` IS NOT NULL AND `email` <> ? AND `age` > ?");
    let sql = query!(User::query().where_(|u| u.email == None || u.email != Some("a"))).to_sql(&MySql).sql;
    assert_eq!(condition(&sql), "`email` IS NULL OR `email` <> ?");
    // The other way around the test says nothing about the rest.
    let sql = query!(User::query().where_(|u| u.email.is_some() || u.email != Some("a"))).to_sql(&MySql).sql;
    assert_eq!(condition(&sql), "`email` IS NOT NULL OR `email` <> ? OR `email` IS NULL");
}

#[test]
fn two_missing_values_are_equal() {
    let connection = open();
    connection.execute_batch("INSERT INTO files VALUES (3, x'', 1, 3.5)").unwrap();
    let files: Table<db_common::File, &rusqlite::Connection> = Table::from_source(&connection);
    let same = query!(files.where_(|f| f.size == f.size).select(|f| f.id));
    assert_eq!(condition(&same.to_sql(&Sqlite).sql), r#""size" = "size" OR "size" IS NULL AND "size" IS NULL"#);
    assert_eq!(same.to_list().unwrap(), [1, 2, 3]);
    assert_eq!(query!(files.where_(|f| f.size != f.size)).count().execute().unwrap(), 0);
    assert_eq!(query!(files.where_(|f| f.size != Some(3.0)).select(|f| f.id)).to_list().unwrap(), [2, 3]);
}

#[test]
fn lists_can_have_none() {
    let connection = open();
    let users: Users = Table::from_source(&connection);
    let ids = |found: Users| query!(found.select(|u| u.id)).to_list().unwrap();
    let (anna, eve) = (Some("anna@example.com"), Some("eve@example.com"));
    let some = [anna, eve];
    assert_eq!(ids(query!(users.where_(|u| some.contains(&u.email)))), [1, 5]);
    assert_eq!(ids(query!(users.where_(|u| !some.contains(&u.email)))), [2, 3, 4]);
    let some = [anna, None];
    let found = query!(users.where_(|u| some.contains(&u.email)));
    assert_eq!(condition(&found.to_sql(&Sqlite).sql), r#""email" IN (?) OR "email" IS NULL"#);
    assert_eq!(ids(found), [1, 2]);
    assert_eq!(ids(query!(users.where_(|u| !some.contains(&u.email)))), [3, 4, 5]);
    let none: [Option<&str>; 1] = [None];
    assert_eq!(ids(query!(users.where_(|u| none.contains(&u.email)))), [2]);
    assert_eq!(ids(query!(users.where_(|u| !none.contains(&u.email)))), [1, 3, 4, 5]);
    let empty: [Option<&str>; 0] = [];
    assert_eq!(ids(query!(users.where_(|u| empty.contains(&u.email)))), [0; 0]);
    assert_eq!(ids(query!(users.where_(|u| !empty.contains(&u.email)))), [1, 2, 3, 4, 5]);
}

#[test]
fn an_order_comparison_with_a_missing_value_is_false() {
    let connection = open();
    let files: Table<db_common::File, &rusqlite::Connection> = Table::from_source(&connection);
    assert_eq!(query!(files.where_(|f| f.size < Some(5.0)).select(|f| f.id)).to_list().unwrap(), [1]);
    let not_small = query!(files.where_(|f| !(f.size < Some(5.0))).select(|f| f.id));
    assert_eq!(condition(&not_small.to_sql(&Sqlite).sql), r#"NOT COALESCE("size" < ?, ?)"#);
    assert_eq!(not_small.to_list().unwrap(), [2]);
}

#[test]
fn a_comparison_reads_as_true_or_false() {
    let connection = open();
    let users: Users = Table::from_source(&connection);
    let anna = Some("anna@example.com");
    let selected = query!(users.order_by(|u| u.id).select(|u| (u.id, u.email == anna, u.email != anna, if u.email == anna { "yes" } else { "no" })));
    let rows = selected.to_list().unwrap();
    assert_eq!(rows[0], (1, true, false, "yes".to_owned()));
    assert_eq!(rows[1], (2, false, true, "no".to_owned()));
    // Bob sorts and groups with the other users that are not Anna.
    assert_eq!(query!(users.order_by(|u| u.email == anna).then_by(|u| u.id).select(|u| u.id)).to_list().unwrap(), [2, 3, 4, 5, 1]);
    let groups = query!(users.group_by(|u| u.email == anna).order_by(|g| g.key()).select(|g| (g.key(), g.count())));
    assert_eq!(groups.to_list().unwrap(), [(false, 4), (true, 1)]);
    query!(users.execute_update(|u| u.age.set(if u.email != anna { 1 } else { 0 }))).unwrap();
    assert_eq!(query!(users.sum(|u| u.age)).execute().unwrap(), 4);
}

#[test]
fn quantifiers_count_missing_values() {
    let connection = open();
    let users: Users = Table::from_source(&connection);
    assert!(!query!(users.all(|u| u.email == Some("x"))).execute().unwrap());
    let (anna, bob) = (query!(users.where_(|u| u.id == 1)), query!(users.where_(|u| u.id <= 2)));
    assert!(query!(anna.all(|u| u.email == Some("anna@example.com"))).execute().unwrap());
    assert!(!query!(bob.all(|u| u.email == Some("anna@example.com"))).execute().unwrap());

    let emails = query!(users.select(|u| u.email));
    assert!(emails.contains(&Some("eve@example.com")).execute().unwrap());
    // `IN` would be `NULL` here, since one of the emails is.
    assert!(!emails.contains(&Some("nobody@example.com")).execute().unwrap());
    assert!(emails.contains(&None::<String>).execute().unwrap());
    let of_others = query!(users.where_(|u| u.id != 2).select(|u| u.email));
    assert!(!of_others.contains(&None::<String>).execute().unwrap());
    assert!(of_others.union(&emails).contains(&None::<String>).execute().unwrap());
    assert!(!query!(emails.distinct().take(1)).contains(&Some("nobody@example.com")).execute().unwrap());
}

#[test]
fn a_row_without_a_match_differs_from_any_value() {
    let connection = open();
    let users: Users = Table::from_source(&connection);
    let orders: Orders = Table::from_source(&connection);
    let joined = query!(users.left_join(&orders, |u| u.id, |o| o.user_id));
    let without = query!(joined.where_(|(_u, o)| o.total != 10.5).order_by(|(u, _o)| u.id).select(|(u, _o)| u.id));
    assert_eq!(condition(&without.to_sql(&Sqlite).sql).split(" ORDER").next(), Some(r#""j1"."total" <> ? OR "j1"."total" IS NULL"#));
    // Anna's other order, Bob and Eve without one, and the orders of Alice and Chris.
    assert_eq!(without.to_list().unwrap(), [1, 2, 3, 4, 5]);
    let not_dear = query!(joined.where_(|(_u, o)| !(o.total > 5.0)).order_by(|(u, _o)| u.id).select(|(u, _o)| u.id));
    assert_eq!(not_dear.to_list().unwrap(), [1, 2, 5]);
    // The outer rows of a right join can be missing, and those of an inner join cannot.
    let right = query!(users.where_(|u| u.id == 1).right_join(&orders, |u| u.id, |o| o.user_id).where_(|(u, _o)| u.name != "Anna").select(|(_u, o)| o.id));
    assert_eq!(right.to_list().unwrap(), [3, 4]);
    let inner = query!(users.join(&orders, |u| u.id, |o| o.user_id).where_(|(_u, o)| o.total != 10.5));
    assert_eq!(condition(&inner.to_sql(&Sqlite).sql), r#""j1"."total" <> ?"#);
}

#[tokio::test]
async fn missing_values_compare_the_same_asynchronously() {
    let pool: SqlitePool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let users: Table<User, SqlitePool> = Table::from_source(pool);
    let anna = Some("anna@example.com");
    assert_eq!(query!(users.where_(|u| u.email != anna).select(|u| u.id)).to_list_async().await.unwrap(), [2, 3, 4, 5]);
    assert_eq!(query!(users.where_(|u| u.id < 3).order_by(|u| u.id).select(|u| u.email == anna)).to_list_async().await.unwrap(), [true, false]);
    assert!(!query!(users.all_async(|u| u.email == anna)).await.unwrap());
    let emails = query!(users.select(|u| u.email));
    assert!(emails.contains_async(&None::<String>).await.unwrap());
    assert!(!emails.contains_async(&Some("nobody@example.com")).await.unwrap());
}
