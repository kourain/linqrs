mod db_common;
mod query_common;

use db_common::{File, SCHEMA, StrictUser};
use linqrs::query;
use linqrs::query::{Entity, QueryError, Value};
use query_common::{Order, User};
use rusqlite::Connection;

fn database() -> Connection {
    let connection = Connection::open_in_memory().expect("open sqlite database");
    connection.execute_batch(SCHEMA).expect("seed sqlite database");
    connection
}

fn ids(users: &[User]) -> Vec<i64> {
    users.iter().map(|user| user.id).collect()
}

#[test]
fn to_list_reads_entities() {
    let db = database();
    let min_age = 25;
    let users = query!(User::query().where_(|u| u.age >= min_age).order_by(|u| u.name)).to_list_on(&db).unwrap();
    assert_eq!(ids(&users), [3, 2, 4, 5]);
    let bob = &users[1];
    assert_eq!((bob.name.as_str(), bob.age, bob.email.as_deref()), ("Bob", 25, None));
    assert_eq!(users[0].email.as_deref(), Some("alice@example.com"));
}

#[test]
fn to_list_reads_projections() {
    let db = database();
    let pairs = query!(User::query().where_(|u| u.name.starts_with("A")).order_by(|u| u.id).select(|u| (u.id, u.name))).to_list_on(&db).unwrap();
    assert_eq!(pairs, [(1, "Anna".to_owned()), (3, "Alice".to_owned())]);

    let emails = query!(User::query().order_by(|u| u.id).select(|u| u.email)).take(2).to_list_on(&db).unwrap();
    assert_eq!(emails, [Some("anna@example.com".to_owned()), None]);

    let adults = query!(User::query().order_by(|u| u.id).select(|u| (u.name, u.age >= 18, u.age * 2))).take(2).to_list_on(&db).unwrap();
    assert_eq!(adults, [("Anna".to_owned(), false, 34), ("Bob".to_owned(), true, 50)]);
}

#[test]
fn to_list_reads_blobs_booleans_and_nullable_reals() {
    let db = database();
    let files = query!(File::query().order_by(|f| f.id)).to_list_on(&db).unwrap();
    assert_eq!(
        files,
        [
            File { id: 1, data: vec![0, 255, 16], public: true, size: Some(3.0) },
            File { id: 2, data: vec![], public: false, size: None },
        ]
    );
    let data = vec![0u8, 255, 16];
    let found = query!(File::query().where_(|f| f.data == data).select(|f| f.id)).to_list_on(&db).unwrap();
    assert_eq!(found, [1]);
}

#[test]
fn first_and_first_or_default() {
    let db = database();
    let youngest = query!(User::query().order_by(|u| u.age)).first().execute_on(&db).unwrap();
    assert_eq!(youngest.name, "Anna");

    let none = query!(User::query().where_(|u| u.age > 100)).first();
    assert!(matches!(none.execute_on(&db), Err(QueryError::NoElements)));
    let none = query!(User::query().where_(|u| u.age > 100)).first_or_default().execute_on(&db).unwrap();
    assert!(none.is_none());

    // A found row whose only column is NULL is `Some(None)`, not "no row".
    let email = query!(User::query().where_(|u| u.id == 2).select(|u| u.email)).first_or_default().execute_on(&db).unwrap();
    assert_eq!(email, Some(None));
    let email = query!(User::query().where_(|u| u.id == 2).select(|u| u.email)).first().execute_on(&db).unwrap();
    assert_eq!(email, None);
}

#[test]
fn single_detects_zero_and_many_rows() {
    let db = database();
    let eve = query!(User::query().where_(|u| u.name == "Eve")).single().execute_on(&db).unwrap();
    assert_eq!(eve.id, 5);

    let many = query!(User::query().where_(|u| u.age == 25)).single();
    assert!(matches!(many.execute_on(&db), Err(QueryError::MoreThanOneElement)));
    let many = query!(User::query().where_(|u| u.age == 25)).single_or_default();
    assert!(matches!(many.execute_on(&db), Err(QueryError::MoreThanOneElement)));

    let none = query!(User::query().where_(|u| u.age == 99)).single();
    assert!(matches!(none.execute_on(&db), Err(QueryError::NoElements)));
    let none = query!(User::query().where_(|u| u.age == 99)).single_or_default().execute_on(&db).unwrap();
    assert!(none.is_none());
}

#[test]
fn element_at_last_min_by_and_max_by() {
    let db = database();
    let third = query!(User::query().order_by(|u| u.id).select(|u| u.name)).element_at(2).execute_on(&db).unwrap();
    assert_eq!(third, "Alice");
    let missing = query!(User::query().order_by(|u| u.id).select(|u| u.name)).element_at(10);
    assert!(matches!(missing.execute_on(&db), Err(QueryError::NoElements)));
    let missing = query!(User::query().order_by(|u| u.id).select(|u| u.name)).element_at_or_default(10).execute_on(&db).unwrap();
    assert_eq!(missing, None);

    let oldest = query!(User::query().order_by(|u| u.age).select(|u| u.name)).last().execute_on(&db).unwrap();
    assert_eq!(oldest, "Chris");
    let youngest = query!(User::query().select(|u| u.name).min_by(|u| u.age)).execute_on(&db).unwrap();
    assert_eq!(youngest.as_deref(), Some("Anna"));
    let oldest = query!(User::query().select(|u| u.name).max_by(|u| u.age)).execute_on(&db).unwrap();
    assert_eq!(oldest.as_deref(), Some("Chris"));
}

#[test]
fn counts_and_quantifiers() {
    let db = database();
    assert_eq!(User::query().count().execute_on(&db).unwrap(), 5);
    assert_eq!(query!(User::query().where_(|u| u.age >= 25)).long_count().execute_on(&db).unwrap(), 4i64);
    assert!(query!(User::query().where_(|u| u.age > 60)).any().execute_on(&db).unwrap());
    assert!(!query!(User::query().where_(|u| u.age > 70)).any().execute_on(&db).unwrap());
    assert!(query!(User::query().all(|u| u.age > 10)).execute_on(&db).unwrap());
    assert!(!query!(User::query().all(|u| u.age > 20)).execute_on(&db).unwrap());
    assert!(query!(User::query().select(|u| u.name)).contains("Eve").execute_on(&db).unwrap());
    assert!(!query!(User::query().select(|u| u.name)).contains("Zed").execute_on(&db).unwrap());
}

#[test]
fn aggregates() {
    let db = database();
    assert_eq!(query!(User::query().sum(|u| u.age)).execute_on(&db).unwrap(), 166);
    assert_eq!(query!(Order::query().sum(|o| o.total)).execute_on(&db).unwrap(), 42.0);
    // No rows sum to zero, and have no minimum, maximum or mean, as in .NET.
    assert_eq!(query!(User::query().where_(|u| u.age > 100).sum(|u| u.age)).execute_on(&db).unwrap(), 0);
    assert_eq!(query!(User::query().where_(|u| u.age > 100).min(|u| u.age)).execute_on(&db).unwrap(), None);
    assert_eq!(query!(User::query().where_(|u| u.age > 100).average(|u| u.age)).execute_on(&db).unwrap(), None);
    assert_eq!(query!(User::query().min(|u| u.age)).execute_on(&db).unwrap(), Some(17));
    assert_eq!(query!(User::query().max(|u| u.name)).execute_on(&db).unwrap().as_deref(), Some("Eve"));
    assert_eq!(query!(Order::query().average(|o| o.total)).execute_on(&db).unwrap(), Some(10.5));
}

#[test]
fn joins_read_both_entities() {
    let db = database();
    let pairs = query!(User::query().join(Order::query(), |u| u.id, |o| o.user_id).order_by(|(_, o)| o.id)).to_list_on(&db).unwrap();
    let pairs: Vec<(i64, i64, f64)> = pairs.into_iter().map(|(user, order)| (user.id, order.id, order.total)).collect();
    assert_eq!(pairs, [(1, 1, 10.5), (1, 2, 4.5), (3, 3, 20.0), (4, 4, 7.0)]);

    // The inner side of a left join is `None` where no row matched.
    let left = query!(User::query().left_join(Order::query(), |u| u.id, |o| o.user_id).order_by(|(u, _)| u.id).then_by(|(_, o)| o.id)).to_list_on(&db).unwrap();
    let left: Vec<(i64, Option<i64>)> = left.into_iter().map(|(user, order)| (user.id, order.map(|order| order.id))).collect();
    assert_eq!(left, [(1, Some(1)), (1, Some(2)), (2, None), (3, Some(3)), (4, Some(4)), (5, None)]);
}

#[test]
fn grouping() {
    let db = database();
    let totals = query!(User::query()
        .join(Order::query(), |u| u.id, |o| o.user_id)
        .group_by(|(u, _)| u.name)
        .where_(|g| g.count() > 0)
        .order_by_descending(|g| g.sum(|(_, o)| o.total))
        .select(|g| (g.key(), g.count(), g.sum(|(_, o)| o.total))))
    .to_list_on(&db)
    .unwrap();
    assert_eq!(totals, [("Alice".to_owned(), 1, 20.0), ("Anna".to_owned(), 2, 15.0), ("Chris".to_owned(), 1, 7.0)]);

    let by_age = query!(User::query().count_by(|u| u.age)).to_list_on(&db).unwrap();
    let mut by_age = by_age;
    by_age.sort();
    assert_eq!(by_age, [(17, 1), (25, 2), (34, 1), (65, 1)]);
    assert_eq!(query!(User::query().group_by(|u| u.age)).count().execute_on(&db).unwrap(), 4);
}

#[test]
fn conversion_errors_name_the_column() {
    let db = database();
    let error = query!(StrictUser::query().where_(|u| u.id == 2)).to_list_on(&db).unwrap_err();
    match error {
        QueryError::Conversion { column, expected, found } => {
            assert_eq!((column, expected, found), (3, "alloc::string::String", Value::Null));
        }
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!(
        query!(StrictUser::query().where_(|u| u.id == 2)).to_list_on(&db).unwrap_err().to_string(),
        "column 3: cannot read Null as `alloc::string::String`"
    );
}

#[test]
fn database_errors_are_reported() {
    let db = Connection::open_in_memory().unwrap();
    let error = User::query().to_list_on(&db).unwrap_err();
    assert!(matches!(error, QueryError::Database(_)));
    assert!(error.to_string().contains("no such table: users"), "{error}");
}

#[test]
fn runs_inside_a_transaction() {
    let mut db = database();
    let transaction = db.transaction().unwrap();
    transaction.execute("INSERT INTO users (id, name, age) VALUES (6, 'Finn', 30)", []).unwrap();
    assert_eq!(User::query().count().execute_on(&transaction).unwrap(), 6);
    transaction.rollback().unwrap();
    assert_eq!(User::query().count().execute_on(&db).unwrap(), 5);
}
