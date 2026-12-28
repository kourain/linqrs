//! Comments before the statements of a query, like `TagWith` of Entity Framework.
#![cfg(feature = "sql")]

mod query_common;

use linqrs::query;
use linqrs::query::{Entity, MySql, Postgres, Sqlite, SqlServer};
use query_common::{OrderLine, User};

/// The comments before the statement.
fn tags(sql: &str) -> Vec<&str> {
    let (tags, sql) = sql.split_once("\n\n").unwrap_or(("", sql));
    assert!(["SELECT ", "UPDATE ", "DELETE "].iter().any(|start| sql.starts_with(start)), "{sql}");
    tags.lines().map(|line| line.strip_prefix("-- ").unwrap()).collect()
}

#[test]
fn a_query_has_its_tags_and_those_in_it() {
    let users = User::query().tag_with("one").tag_with("two").tag_with("one");
    assert_eq!(users.to_sql(&Postgres).sql, "-- one\n-- two\n\nSELECT \"id\", \"name\", \"age\", \"email\" FROM \"users\"");
    assert_eq!(tags(&User::query().to_sql(&Postgres).sql), [""; 0]);
    for sql in [
        query!(users.order_by(|u| u.id).skip(1).take(2).where_(|u| u.age > 1)).to_sql(&Sqlite).sql,
        query!(users.where_(|u| u.age > 1).group_by(|u| u.age).select(|g| g.count())).to_sql(&MySql).sql,
        users.count().to_sql(&SqlServer).sql,
        users.distinct().count().to_sql(&Postgres).sql,
        users.any().to_sql(&Postgres).sql,
        query!(users.all(|u| u.age > 1)).to_sql(&Postgres).sql,
        query!(users.max(|u| u.age)).to_sql(&Postgres).sql,
        query!(users.select(|u| u.id).contains(&3)).to_sql(&Postgres).sql,
        users.to_delete_sql(&Postgres).sql,
        query!(users.where_(|u| u.id == 1).to_update_sql(&Postgres, |u| u.age.set(1))).sql,
    ] {
        assert_eq!(tags(&sql), ["one", "two"], "{sql}");
    }

    let lines = OrderLine::query().tag_with("lines");
    for sql in [
        query!(users.join(&lines, |u| u.id, |l| l.order)).to_sql(&Postgres).sql,
        query!(users.select(|u| u.id).union(lines.select(|l| l.order))).to_sql(&Postgres).sql,
        query!(users.where_(|u| lines.where_(|l| l.order == u.id).any())).to_sql(&Postgres).sql,
        query!(users.where_(|u| OrderLine::query().tag_with("lines").where_(|l| l.order == u.id).any())).to_sql(&Postgres).sql,
    ] {
        assert_eq!(tags(&sql), ["one", "two", "lines"], "{sql}");
    }
}

/// No text ends the comment.
#[test]
fn a_tag_is_no_sql() {
    for end in ["\n", "\r", "\r\n", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}", "\0\n"] {
        let sql = User::query().tag_with(format!("a{end}DROP TABLE users; --")).to_sql(&SqlServer).sql;
        let (before, _) = sql.split_once("DROP").unwrap();
        assert!(before.ends_with("\n-- "), "{end:?}: {sql}");
        assert!(!sql.contains('\0') && sql.matches("SELECT").count() == 1);
    }
}

#[test]
fn a_call_site_is_a_file_and_a_line() {
    let (sql, line) = (User::query().tag_with_call_site().to_sql(&Postgres).sql, line!());
    assert_eq!(tags(&sql), [format!("File: {}:{line}", file!())]);
}

/// SQLite counts the changed rows of an update by the first word of the statement.
#[cfg(all(feature = "dbctx", feature = "db-sqlite", feature = "db-sqlite-async"))]
#[tokio::test]
async fn a_tagged_update_counts_its_rows_on_sqlite() {
    use linqrs::query::{SharedConnection, Table};

    const ROWS: &str = "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, age INTEGER NOT NULL, email TEXT); INSERT INTO users VALUES (1, 'a', 1, NULL), (2, 'b', 2, NULL)";
    let blocking = SharedConnection::new(linqrs::query::rusqlite::Connection::open_in_memory().unwrap());
    blocking.lock().execute_batch(ROWS).unwrap();
    let connected = SharedConnection::connect("sqlite::memory:").await.unwrap();
    connected.execute_sql_async(linqrs::query::RawSql::trusted(ROWS)).await.unwrap();
    let (users, others): (Table<User, _>, Table<User, _>) = (Table::from_source(blocking), Table::from_source(connected));
    for (age, count) in [(0, 2), (9, 0), (1, 1)] {
        let tag = "SELECT; a\n\nb";
        assert_eq!(query!(users.tag_with(tag).where_(|u| u.age > age).execute_update(|u| u.name.set("x"))).unwrap(), count);
        assert_eq!(query!(others.tag_with(tag).where_(|u| u.age > age).execute_update_async(|u| u.name.set("x"))).await.unwrap(), count);
    }
}
