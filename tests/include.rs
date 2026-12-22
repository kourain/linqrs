//! Related entities loaded with the entities of a query, like `Include` and `ThenInclude` with
//! `AsSplitQuery()`.

// The types spell out what an include returns.
#![allow(clippy::type_complexity)]

mod db_common;
mod query_common;

use std::cell::RefCell;

use db_common::SCHEMA;
use linqrs::query;
use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{DbContext, Dialect, Entity, Executor, Include, MySql, Postgres, QueryError, SharedConnection, SqlQuery, Sqlite, Table, Value};
use query_common::{Order, OrderLine, User};

#[derive(DbContext)]
struct Db {
    user: Table<User, SharedConnection<rusqlite::Connection>>,
    order: Table<Order, SharedConnection<rusqlite::Connection>>,
    line: Table<OrderLine, SharedConnection<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct PoolDb {
    user: Table<User, SqlitePool>,
    order: Table<Order, SqlitePool>,
}

fn open() -> Db {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    // An order whose user does not exist.
    conn.lock().execute_batch("INSERT INTO orders (id, user_id, total) VALUES (5, 99, 3.0)").unwrap();
    Db::new(conn)
}

/// The names of the parents with the ids of their related rows.
fn summary(loaded: Vec<(User, Vec<Order>)>) -> Vec<(String, Vec<i64>)> {
    loaded.into_iter().map(|(user, orders)| (user.name, orders.into_iter().map(|order| order.id).collect())).collect()
}

#[test]
fn parents_are_read_with_their_key() {
    let include = query!(User::query().where_(|u| u.age >= 18).include_many(Order::query(), |u| u.id, |o| o.user_id));
    assert_eq!(include.to_sql(&Sqlite).sql, r#"SELECT "id", "name", "age", "email", "id" FROM "users" WHERE "age" >= ?"#);
}

#[test]
fn include_many_loads_every_parent_with_its_rows() {
    let db = open();
    let users = query!(db.user.order_by(|u| u.id).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(
        summary(users),
        [
            ("Anna".to_owned(), vec![1, 2]),
            ("Bob".to_owned(), vec![]),
            ("Alice".to_owned(), vec![3]),
            ("Chris".to_owned(), vec![4]),
            ("Eve".to_owned(), vec![]),
        ]
    );

    // The parents keep their filter, order and paging; the related rows their own, like a
    // filtered include.
    let users = query!(db
        .user
        .where_(|u| u.age < 60)
        .order_by_descending(|u| u.age)
        .take(3)
        .include_many(db.order.where_(|o| o.total > 5.0).order_by_descending(|o| o.total), |u| u.id, |o| o.user_id))
    .to_list()
    .unwrap();
    assert_eq!(summary(users), [("Alice".to_owned(), vec![3]), ("Bob".to_owned(), vec![]), ("Eve".to_owned(), vec![])]);
    let anna = query!(db.user.where_(|u| u.id == 1).include_many(db.order.order_by_descending(|o| o.total), |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(summary(anna), [("Anna".to_owned(), vec![1, 2])], "10.5 before 4.5");
}

/// The ids of the orders of Anna and Alice, who have three and one.
fn orders_of(loaded: Vec<(User, Vec<Order>)>) -> [Vec<i64>; 2] {
    let ids = |name: &str| loaded.iter().find(|(user, _)| user.name == name).unwrap().1.iter().map(|order| order.id).collect();
    [ids("Anna"), ids("Alice")]
}

#[test]
fn skip_and_take_count_the_rows_of_each_entity() {
    let db = open();
    // Anna has the orders 6 (1.0), 2 (4.5) and 1 (10.5), Alice only 3 (20.0).
    db.source().lock().execute_batch("INSERT INTO orders (id, user_id, total) VALUES (6, 1, 1.0)").unwrap();
    let cheap = query!(db.order.order_by(|o| o.total));
    let load = |orders: &Table<Order, SharedConnection<rusqlite::Connection>>| orders_of(query!(db.user.include_many(orders, |u| u.id, |o| o.user_id)).to_list().unwrap());
    assert_eq!(load(&cheap.take(2)), [vec![6, 2], vec![3]]);
    assert_eq!(load(&cheap.skip(1)), [vec![2, 1], vec![]]);
    assert_eq!(load(&cheap.skip(1).take(1)), [vec![2], vec![]]);
    assert_eq!(load(&cheap.take(0)), [Vec::<i64>::new(), vec![]]);
    assert_eq!(load(&query!(db.order.where_(|o| o.total > 1.0 && o.id < 9).order_by_descending(|o| o.total).then_by(|o| o.id)).take(1)), [vec![1], vec![3]]);
    assert_eq!(load(&db.order.shuffle().take(2)).map(|ids| ids.len()), [2, 1]);
    // `DISTINCT` and set operations count before the paging.
    assert_eq!(load(&query!(db.order.distinct().order_by(|o| o.total)).take(2)), [vec![6, 2], vec![3]]);
    let either = query!(db.order.where_(|o| o.id < 3).union(db.order.where_(|o| o.id > 1)).order_by(|o| o.total));
    assert_eq!(load(&either.skip(1)), [vec![2, 1], vec![]]);
    // The latest order of every user, or `None`.
    let latest = query!(db.user.order_by(|u| u.id).include_one(db.order.order_by_descending(|o| o.id).take(1), |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(latest.iter().map(|(_, order)| order.as_ref().map(|order| order.id)).collect::<Vec<_>>(), [Some(6), None, Some(3), Some(4), None]);
}

#[test]
fn include_one_loads_the_referenced_row_or_none() {
    let db = open();
    let orders = query!(db.order.order_by(|o| o.id).include_one(&db.user, |o| o.user_id, |u| u.id)).to_list().unwrap();
    let names: Vec<(i64, Option<String>)> = orders.into_iter().map(|(order, user)| (order.id, user.map(|user| user.name))).collect();
    // Orders 1 and 2 share their user, and both get it.
    assert_eq!(
        names,
        [(1, Some("Anna".to_owned())), (2, Some("Anna".to_owned())), (3, Some("Alice".to_owned())), (4, Some("Chris".to_owned())), (5, None)]
    );
}

#[test]
fn many_parents_are_looked_up_in_several_queries() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 100 UNION ALL SELECT i + 1 FROM n WHERE i < 1299)
             INSERT INTO users (id, name, age) SELECT i, 'user ' || i, 30 FROM n;
             INSERT INTO orders (user_id, total) SELECT id, 1.0 FROM users WHERE id >= 100;
             INSERT INTO orders (user_id, total) SELECT id, 2.0 FROM users WHERE id >= 100;",
        )
        .unwrap();
    let users = query!(User::query().where_(|u| u.id >= 100).include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_on(&connection).unwrap();
    assert_eq!(users.len(), 1200);
    assert!(users.iter().all(|(user, orders)| orders.len() == 2 && orders.iter().all(|order| order.user_id == user.id)));
}

#[tokio::test]
async fn includes_run_asynchronously() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let db = PoolDb::new(pool.clone());
    let users = query!(db.user.where_(|u| u.id <= 3).order_by(|u| u.id).include_many(&db.order, |u| u.id, |o| o.user_id)).to_list_async().await.unwrap();
    assert_eq!(summary(users), [("Anna".to_owned(), vec![1, 2]), ("Bob".to_owned(), vec![]), ("Alice".to_owned(), vec![3])]);
    let orders = query!(Order::query().order_by(|o| o.id).include_one(User::query(), |o| o.user_id, |u| u.id)).to_list_on_async(&pool).await.unwrap();
    assert_eq!(orders.len(), 4);
    assert!(orders.iter().all(|(order, user)| user.as_ref().map(|user| user.id) == Some(order.user_id)));

    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let users: Table<User, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let loaded = query!(users.where_(|u| u.id == 1).include_many(Order::query(), |u| u.id, |o| o.user_id)).to_list_async().await.unwrap();
    assert_eq!(loaded[0].1.len(), 2);
}

// Several includes, and includes of includes

/// Adds lines to the orders 1, 2 and 3.
fn with_lines() -> Db {
    let db = open();
    db.source().lock().execute_batch("INSERT INTO order_line (order_id, quantity) VALUES (1, 10), (1, 11), (2, 20), (3, 30)").unwrap();
    db
}

fn quantities(lines: &[OrderLine]) -> Vec<i32> {
    lines.iter().map(|line| line.quantity).collect()
}

#[test]
fn an_entity_can_have_several_includes() {
    let db = with_lines();
    let orders: Vec<(Order, Option<User>, Vec<OrderLine>)> =
        query!(db.order.order_by(|o| o.id).include_one(&db.user, |o| o.user_id, |u| u.id).include_many(&db.line, |o| o.id, |l| l.order)).to_list().unwrap();
    let found: Vec<(i64, Option<&str>, Vec<i32>)> =
        orders.iter().map(|(order, user, lines)| (order.id, user.as_ref().map(|user| user.name.as_str()), quantities(lines))).collect();
    assert_eq!(
        found,
        [
            (1, Some("Anna"), vec![10, 11]),
            (2, Some("Anna"), vec![20]),
            (3, Some("Alice"), vec![30]),
            (4, Some("Chris"), vec![]),
            (5, None, vec![]),
        ]
    );
}

#[test]
fn an_include_can_have_includes_of_its_own() {
    let db = with_lines();
    let users: Vec<(User, Vec<(Order, Vec<OrderLine>)>)> = query!(db
        .user
        .order_by(|u| u.id)
        .include_many(db.order.order_by(|o| o.id).include_many(&db.line, |o| o.id, |l| l.order), |u| u.id, |o| o.user_id))
    .to_list()
    .unwrap();
    let found: Vec<(&str, Vec<(i64, Vec<i32>)>)> = users
        .iter()
        .map(|(user, orders)| (user.name.as_str(), orders.iter().map(|(order, lines)| (order.id, quantities(lines))).collect()))
        .collect();
    assert_eq!(
        found,
        [
            ("Anna", vec![(1, vec![10, 11]), (2, vec![20])]),
            ("Bob", vec![]),
            ("Alice", vec![(3, vec![30])]),
            ("Chris", vec![(4, vec![])]),
            ("Eve", vec![]),
        ]
    );

    // Relations before and after a nested one read their own rows, and entities that share a
    // related entity each get it with its relations.
    let lines: Vec<(OrderLine, Option<(Order, Option<User>, Vec<OrderLine>)>, Vec<User>)> = query!(db
        .line
        .order_by(|l| l.quantity)
        .include_one(db.order.include_one(&db.user, |o| o.user_id, |u| u.id).include_many(&db.line, |o| o.id, |l| l.order), |l| l.order, |o| o.id)
        .include_many(db.user.where_(|u| u.age > 30), |l| l.order, |u| u.id))
    .to_list()
    .unwrap();
    let found: Vec<(i32, i64, &str, Vec<i32>, usize)> = lines
        .iter()
        .map(|(line, order, users)| {
            let (order, user, siblings) = order.as_ref().unwrap();
            (line.quantity, order.id, user.as_ref().unwrap().name.as_str(), quantities(siblings), users.len())
        })
        .collect();
    assert_eq!(found, [(10, 1, "Anna", vec![10, 11], 0), (11, 1, "Anna", vec![10, 11], 0), (20, 2, "Anna", vec![20], 0), (30, 3, "Alice", vec![30], 1)]);
}

/// A database that answers from a list, and keeps the queries it runs.
struct Recorder<D> {
    dialect: D,
    answers: RefCell<Vec<Vec<Vec<Value>>>>,
    queries: RefCell<Vec<SqlQuery>>,
}

impl<D: Dialect> Executor for Recorder<D> {
    type Dialect = D;

    fn dialect(&self) -> &D {
        &self.dialect
    }

    fn fetch(&self, query: &SqlQuery) -> Result<Vec<Vec<Value>>, QueryError> {
        self.queries.borrow_mut().push(query.clone());
        Ok(self.answers.borrow_mut().remove(0))
    }

    fn execute_non_query(&self, _query: &SqlQuery) -> Result<u64, QueryError> {
        unreachable!("an include only reads")
    }
}

/// The queries `include` runs on a database that returns `answers`.
fn queries<R: linqrs::query::Included, D: Dialect>(include: &Include<R>, dialect: D, answers: Vec<Vec<Vec<Value>>>) -> Vec<SqlQuery> {
    let database = Recorder {
        dialect,
        answers: RefCell::new(answers),
        queries: RefCell::default(),
    };
    include.to_list_on(&database).unwrap();
    database.queries.into_inner()
}

/// The row of a user and of an order, followed by keys.
fn user_row(id: i64, keys: &[i64]) -> Vec<Value> {
    let columns = [Value::Int(id), Value::Text(format!("user {id}")), Value::Int(30), Value::Null];
    columns.into_iter().chain(keys.iter().map(|key| Value::Int(*key))).collect()
}

fn order_row(id: i64, user_id: i64, keys: &[i64]) -> Vec<Value> {
    let columns = [Value::Int(id), Value::Int(user_id), Value::Float(1.5)];
    columns.into_iter().chain(keys.iter().map(|key| Value::Int(*key))).collect()
}

#[test]
fn every_include_runs_one_query_with_the_keys_once() {
    let include = query!(User::query().include_many(Order::query().where_(|o| o.total > 1.0).order_by(|o| o.total), |u| u.id, |o| o.user_id));
    let found = queries(&include, Sqlite, vec![vec![user_row(1, &[1]), user_row(2, &[2]), user_row(1, &[1])], vec![]]);
    assert_eq!(found.len(), 2);
    assert_eq!(found[1].sql, r#"SELECT "id", "user_id", "total", "user_id" FROM "orders" WHERE "total" > ? AND "user_id" IN (?, ?) ORDER BY "total""#);
    assert_eq!(found[1].params, [Value::Float(1.0), Value::Int(1), Value::Int(2)]);

    // Without rows there is nothing to look up, on any level.
    let nested = query!(User::query().include_many(Order::query().include_many(OrderLine::query(), |o| o.id, |l| l.order), |u| u.id, |o| o.user_id));
    assert_eq!(queries(&nested, Sqlite, vec![vec![]]).len(), 1);
    assert_eq!(queries(&nested, Sqlite, vec![vec![user_row(1, &[1])], vec![]]).len(), 2);
    let all = queries(&nested, Sqlite, vec![vec![user_row(1, &[1])], vec![order_row(7, 1, &[7, 1]), order_row(8, 1, &[8, 1])], vec![]]);
    assert_eq!(all[1].sql, r#"SELECT "id", "user_id", "total", "id", "user_id" FROM "orders" WHERE "user_id" IN (?)"#);
    assert_eq!(all[2].sql, r#"SELECT "order_id", "quantity", "order_id" FROM "order_line" WHERE "order_id" IN (?, ?)"#);
    assert_eq!(all[2].params, [Value::Int(7), Value::Int(8)]);
}

#[test]
fn paged_includes_number_the_rows_of_each_key() {
    let include = query!(User::query().include_many(Order::query().order_by_descending(|o| o.total).skip(1).take(2), |u| u.id, |o| o.user_id));
    let answers = || vec![vec![user_row(1, &[1])], vec![]];
    assert_eq!(
        queries(&include, Sqlite, answers())[1].sql,
        r#"SELECT "c0", "c1", "c2", "c3" FROM (SELECT "id" AS "c0", "user_id" AS "c1", "total" AS "c2", "user_id" AS "c3", ROW_NUMBER() OVER (PARTITION BY "user_id" ORDER BY "total" DESC) AS "row" FROM "orders" WHERE "user_id" IN (?)) AS "t0" WHERE "row" > 1 AND "row" <= 3 ORDER BY "row""#
    );
    assert!(queries(&include, Postgres, answers())[1].sql.contains(r#"WHERE "user_id" IN ($1)) AS "t0" WHERE "row" > 1"#));
    assert!(queries(&include, MySql, answers())[1].sql.contains("ROW_NUMBER() OVER (PARTITION BY `user_id` ORDER BY `total` DESC) AS `row`"));
}

// One entity

#[test]
fn first_and_single_return_one_entity_with_its_rows() {
    let db = open();
    let by_name = |name: &'static str| query!(db.user.where_(|u| u.name == name).include_many(&db.order, |u| u.id, |o| o.user_id));
    let (anna, orders) = by_name("Anna").first().execute().unwrap();
    assert_eq!((anna.name.as_str(), orders.len()), ("Anna", 2));
    assert_eq!(by_name("Alice").single().execute().unwrap().1.len(), 1);
    assert!(by_name("Zoe").first_or_default().execute().unwrap().is_none());
    assert!(by_name("Zoe").single_or_default().execute().unwrap().is_none());
    assert!(matches!(by_name("Zoe").first().execute(), Err(QueryError::NoElements)));
    assert!(matches!(by_name("Zoe").single().execute(), Err(QueryError::NoElements)));

    let everyone = query!(db.user.order_by_descending(|u| u.id).include_many(&db.order, |u| u.id, |o| o.user_id));
    assert_eq!(everyone.first().execute().unwrap().0.name, "Eve");
    assert!(matches!(everyone.single().execute(), Err(QueryError::MoreThanOneElement)));
    assert!(matches!(everyone.single_or_default().execute(), Err(QueryError::MoreThanOneElement)));
    // The paging of the entities stays.
    let second = query!(db.user.order_by(|u| u.id).skip(1).take(1).include_many(&db.order, |u| u.id, |o| o.user_id));
    assert_eq!(second.single().execute().unwrap().0.name, "Bob");
    assert!(query!(db.user.take(0).include_many(&db.order, |u| u.id, |o| o.user_id)).first_or_default().execute().unwrap().is_none());
    let unbound = query!(User::query().where_(|u| u.id == 1).include_many(Order::query(), |u| u.id, |o| o.user_id));
    assert_eq!(unbound.first().execute_on(&*db.source().lock()).unwrap().1.len(), 2);
}

#[tokio::test]
async fn one_entity_with_its_rows_asynchronously() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let db = PoolDb::new(pool.clone());
    let by_id = |id: i64| query!(db.user.where_(|u| u.id == id).include_many(&db.order, |u| u.id, |o| o.user_id));
    assert_eq!(by_id(1).first_async().await.unwrap().1.len(), 2);
    assert_eq!(by_id(3).single_async().await.unwrap().0.name, "Alice");
    assert!(by_id(9).first_or_default_async().await.unwrap().is_none());
    assert!(by_id(9).single_or_default_async().await.unwrap().is_none());
    assert!(matches!(by_id(9).first_async().await, Err(QueryError::NoElements)));
    let everyone = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id));
    assert!(matches!(everyone.single_async().await, Err(QueryError::MoreThanOneElement)));
    let unbound = query!(User::query().where_(|u| u.id == 1).include_many(Order::query(), |u| u.id, |o| o.user_id));
    assert_eq!(unbound.first().execute_on_async(&pool).await.unwrap().1.len(), 2);
    // Paging by entity and nested includes run the same way.
    let users: Vec<(User, Vec<(Order, Option<User>)>)> = query!(db
        .user
        .order_by(|u| u.id)
        .include_many(db.order.order_by_descending(|o| o.id).take(1).include_one(&db.user, |o| o.user_id, |u| u.id), |u| u.id, |o| o.user_id))
    .to_list_async()
    .await
    .unwrap();
    let found: Vec<Vec<(i64, &str)>> = users.iter().map(|(_, orders)| orders.iter().map(|(order, user)| (order.id, user.as_ref().unwrap().name.as_str())).collect()).collect();
    assert_eq!(found, [vec![(2, "Anna")], vec![], vec![(3, "Alice")], vec![(4, "Chris")], vec![]]);
}

#[tokio::test]
async fn the_futures_of_an_include_borrow_nothing() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute(SCHEMA).await.unwrap();
    let (list, first) = {
        let db = PoolDb::new(pool);
        let include = query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id));
        (tokio::spawn(include.to_list_async()), tokio::spawn(include.first_async()))
    };
    assert_eq!(list.await.unwrap().unwrap().len(), 5);
    assert_eq!(first.await.unwrap().unwrap().0.name, "Anna");
}

// Nullable keys

#[derive(Entity, Debug)]
#[entity(table = "employees")]
struct Employee {
    id: i64,
    name: String,
    manager_id: Option<i64>,
}

/// Mia manages Bob and Eve, and Eve manages Tom.
fn staff() -> Table<Employee, SharedConnection<rusqlite::Connection>> {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE employees (id INTEGER PRIMARY KEY, name TEXT NOT NULL, manager_id INTEGER);
             INSERT INTO employees VALUES (1, 'Mia', NULL), (2, 'Bob', 1), (3, 'Eve', 1), (4, 'Tom', 3);",
        )
        .unwrap();
    Table::from_source(SharedConnection::new(connection))
}

#[test]
fn nullable_foreign_keys_match_a_key_in_some() {
    let staff = staff();
    let with_manager = query!(staff.order_by(|e| e.id).include_one(&staff, |e| e.manager_id, |m| Some(m.id))).to_list().unwrap();
    let managers: Vec<(&str, Option<&str>)> = with_manager.iter().map(|(employee, manager)| (employee.name.as_str(), manager.as_ref().map(|manager| manager.name.as_str()))).collect();
    assert_eq!(managers, [("Mia", None), ("Bob", Some("Mia")), ("Eve", Some("Mia")), ("Tom", Some("Eve"))]);

    let with_reports = query!(staff.order_by(|m| m.id).include_many(staff.order_by(|e| e.id), |m| Option::Some(m.id), |e| e.manager_id)).to_list().unwrap();
    let reports: Vec<Vec<&str>> = with_reports.iter().map(|(_, reports)| reports.iter().map(|report| report.name.as_str()).collect()).collect();
    assert_eq!(reports, [vec!["Bob", "Eve"], vec![], vec!["Tom"], vec![]]);

    // The same in a join and in a condition.
    let pairs = query!(staff.join(&staff, |e| e.manager_id, |m| Some(m.id)).order_by(|(e, _m)| e.id).select(|(e, m)| (e.name, m.name))).to_list().unwrap();
    assert_eq!(pairs, [("Bob".to_owned(), "Mia".to_owned()), ("Eve".to_owned(), "Mia".to_owned()), ("Tom".to_owned(), "Eve".to_owned())]);
    let next = query!(staff.where_(|e| e.manager_id == Some(e.id - 1)).select(|e| e.name)).to_list().unwrap();
    assert_eq!(next, ["Bob", "Tom"]);
    // A value in `Some` is still a parameter.
    let boss = 1;
    let of_mia = query!(staff.where_(|e| e.manager_id == Some(boss)));
    assert_eq!(of_mia.to_sql(&Sqlite).params, [Value::Int(1)]);
    assert_eq!(of_mia.count().execute().unwrap(), 2);
}

// Tracking

#[test]
fn a_context_tracks_every_entity_of_an_include() {
    let db = open();
    let conn = db.source();
    // Orders of one user, their user and the orders of that user again.
    let orders = query!(db.order.where_(|o| o.user_id == 1).include_one(db.user.include_many(&db.order, |u| u.id, |o| o.user_id), |o| o.user_id, |u| u.id)).to_list().unwrap();
    assert_eq!(conn.tracked_count(), 3, "two orders and their user, once each");
    let (_, Some((mut anna, _))) = orders.into_iter().next().unwrap() else {
        panic!("the order has a user");
    };
    anna.age = 18;
    db.user.update(&anna);
    assert_eq!(conn.pending_changes()[0].to_sql(&Sqlite).sql, r#"UPDATE "users" SET "age" = ? WHERE "id" = ?"#);
    conn.discard_changes();

    query!(db.user.include_many(&db.order, |u| u.id, |o| o.user_id)).as_no_tracking().to_list().unwrap();
    query!(db.user.include_many(db.order.as_no_tracking(), |u| u.id, |o| o.user_id)).to_list().unwrap();
    query!(db.user.as_no_tracking().include_many(&db.order, |u| u.id, |o| o.user_id)).first().execute().unwrap();
    query!(db.user.include_many(db.order.include_one(db.user.as_no_tracking(), |o| o.user_id, |u| u.id), |u| u.id, |o| o.user_id)).to_list().unwrap();
    assert_eq!(conn.tracked_count(), 0);
    query!(db.user.where_(|u| u.id == 1).include_many(&db.order, |u| u.id, |o| o.user_id)).first().execute().unwrap();
    assert_eq!(conn.tracked_count(), 3);
}
