//! Enums as columns, stored as their number, as Entity Framework stores them by default, or as
//! their name, like `HasConversion<string>()`.

use linqrs::query;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{DbContext, DbEnum, Entity, FromValue, QueryError, SharedConnection, SqlValue, Table, TableSchema, Value};

/// Stored as its number.
#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
enum Status {
    Open,
    Assigned,
    Closed = 10,
    Rejected = -1,
}

/// Stored as its name. A column needs no `Copy`.
#[derive(DbEnum, Debug, Clone, PartialEq)]
#[db_enum(text)]
enum Priority {
    Low,
    #[db_enum(name = "normal")]
    Normal,
    High = 5,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tickets")]
struct Ticket {
    id: i64,
    status: Status,
    priority: Priority,
    previous: Option<Status>,
    requested: Option<Priority>,
}

/// Found by one enum, and guarded by another.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "rules")]
struct Rule {
    #[entity(key)]
    priority: Priority,
    hours: i64,
    #[entity(concurrency_token)]
    state: Status,
}

/// The rules with the tickets that they are for, by an enum as the key.
#[derive(Entity)]
#[entity(table = "rules")]
struct RuleOfTickets {
    #[entity(key)]
    priority: Priority,
    hours: i64,
    tickets: Vec<RuledTicket>,
}

#[derive(Entity)]
#[entity(table = "tickets")]
struct RuledTicket {
    id: i64,
    #[entity(foreign_key = RuleOfTickets)]
    priority: Priority,
}

#[derive(DbContext)]
struct Db {
    ticket: Table<Ticket, SharedConnection<rusqlite::Connection>>,
    rule: Table<Rule, SharedConnection<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct AsyncDb {
    ticket: Table<Ticket, SharedConnection<SqliteConnection>>,
    rule: Table<Rule, SharedConnection<SqliteConnection>>,
}

/// The tickets 1 to 4 and a rule for each priority.
fn rows() -> (Vec<Ticket>, Vec<Rule>) {
    let ticket = |status, priority, previous, requested| Ticket { id: 0, status, priority, previous, requested };
    let rule = |priority, hours| Rule { priority, hours, state: Status::Open };
    let tickets = vec![
        ticket(Status::Open, Priority::Low, None, None),
        ticket(Status::Assigned, Priority::High, Some(Status::Open), Some(Priority::Normal)),
        ticket(Status::Closed, Priority::Normal, Some(Status::Assigned), None),
        ticket(Status::Rejected, Priority::High, Some(Status::Open), Some(Priority::High)),
    ];
    (tickets, vec![rule(Priority::Low, 72), rule(Priority::Normal, 24), rule(Priority::High, 4)])
}

fn open() -> Db {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    let (tickets, rules) = rows();
    db.ticket.add_range(&tickets);
    db.rule.add_range(&rules);
    db.save_changes().unwrap();
    db
}

async fn open_async() -> AsyncDb {
    let db = AsyncDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    let (tickets, rules) = rows();
    db.ticket.add_range(&tickets);
    db.rule.add_range(&rules);
    db.save_changes_async().await.unwrap();
    db
}

fn raw(db: &Db, sql: &str) {
    db.source().lock().execute_batch(sql).unwrap();
}

/// The one text that `sql` selects.
fn text(db: &Db, sql: &str) -> String {
    db.source().lock().query_row(sql, [], |row| row.get(0)).unwrap()
}

// Values

#[test]
fn an_enum_is_its_number_or_its_name() {
    assert_eq!([Status::Open, Status::Assigned, Status::Closed, Status::Rejected].map(|status| status.to_value()), [0, 1, 10, -1].map(Value::Int));
    assert_eq!([Priority::Low, Priority::Normal, Priority::High].map(|priority| priority.to_value()), ["Low", "normal", "High"].map(|name| Value::Text(name.into())));
    assert_eq!((Some(Status::Closed).to_value(), None::<Status>.to_value()), (Value::Int(10), Value::Null));

    for status in [Status::Open, Status::Assigned, Status::Closed, Status::Rejected] {
        assert_eq!(Status::from_value(status.to_value()), Ok(status));
    }
    for priority in [Priority::Low, Priority::Normal, Priority::High] {
        assert_eq!(Priority::from_value(priority.to_value()), Ok(priority));
    }
}

/// .NET reads any number as an enum, also one without a name. Rust has no such value.
#[test]
fn a_number_or_name_without_a_variant_is_given_back() {
    for value in [Value::Int(2), Value::Null, Value::Text("Open".into()), Value::Text("1".into()), Value::Float(1.0)] {
        assert_eq!(Status::from_value(value.clone()), Err(value));
    }
    for value in [Value::Text("urgent".into()), Value::Text("Normal!".into()), Value::Text("1.0".into()), Value::Text("7".into()), Value::Int(7), Value::Null] {
        assert_eq!(Priority::from_value(value.clone()), Err(value));
    }
}

/// The names in other letter case and the numbers that a column held before it held names, which
/// `StringEnumConverter` of Entity Framework reads, and the empty text that its migration gives
/// the rows of a table when it adds a required column.
#[test]
fn names_read_as_entity_framework_reads_them() {
    #[derive(DbEnum, Debug, PartialEq)]
    #[db_enum(text)]
    enum Size {
        Small = 1,
        #[db_enum(name = "SMALL")]
        Tiny = 2,
        #[db_enum(name = "Größe")]
        Other = 3,
        #[db_enum(name = " ? ")]
        Unknown = 4,
    }

    let priority = |text: &str| Priority::from_value(Value::Text(text.into()));
    assert_eq!([priority("HIGH"), priority("high"), priority(" High ")], [Ok(Priority::High), Ok(Priority::High), Ok(Priority::High)]);
    assert_eq!([priority("NORMAL"), priority("Normal")], [Ok(Priority::Normal), Ok(Priority::Normal)]);
    assert_eq!([priority("5"), priority("0"), Priority::from_value(Value::Int(5))], [Ok(Priority::High), Ok(Priority::Low), Ok(Priority::High)]);
    assert_eq!(priority(""), Ok(Priority::Low));

    // The exact name comes before one that differs in case or in the spaces around it, and no
    // variant is the number 0.
    let size = |text: &str| Size::from_value(Value::Text(text.into()));
    assert_eq!([size("SMALL"), size("Small"), size("small")], [Ok(Size::Tiny), Ok(Size::Small), Ok(Size::Small)]);
    assert_eq!([size(" SMALL "), size(" ? "), size("?")], [Ok(Size::Tiny), Ok(Size::Unknown), Err(Value::Text("?".into()))]);
    assert_eq!(size("GRÖSSE"), Err(Value::Text("GRÖSSE".into())));
    assert_eq!(size("GRÖßE"), Ok(Size::Other));
    assert_eq!(size(""), Err(Value::Text(String::new())));
}

#[test]
fn an_unknown_value_in_a_row_is_an_error_that_names_the_enum() {
    let db = open();
    raw(&db, "UPDATE tickets SET status = 3 WHERE id = 1; UPDATE tickets SET requested = 'urgent' WHERE id = 2");
    let unknown = |id: i64| match db.ticket.find(id).execute().unwrap_err() {
        QueryError::Conversion { column, expected, found } => (column, expected.rsplit("::").next().unwrap(), found),
        error => panic!("{error}"),
    };
    assert_eq!(unknown(1), (1, "Status", Value::Int(3)));
    assert_eq!(unknown(2), (4, "Priority", Value::Text("urgent".into())));
}

// Tables

#[test]
fn a_column_is_an_integer_or_a_text() {
    assert_eq!(
        TableSchema::of::<Ticket>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "tickets" ("id" INTEGER NOT NULL CONSTRAINT "PK_tickets" PRIMARY KEY AUTOINCREMENT, "status" INTEGER NOT NULL, "priority" TEXT NOT NULL, "previous" INTEGER, "requested" TEXT)"#
    );
    // The database generates integer keys, but no enum.
    assert_eq!(
        TableSchema::of::<Rule>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "rules" ("priority" TEXT NOT NULL CONSTRAINT "PK_rules" PRIMARY KEY, "hours" INTEGER NOT NULL, "state" INTEGER NOT NULL)"#
    );
    let db = open();
    let stored = "SELECT typeof(status) || ' ' || status || ', ' || typeof(priority) || ' ' || priority || ', ' || typeof(requested) FROM tickets WHERE id = ";
    assert_eq!(text(&db, &format!("{stored} 3")), "integer 10, text normal, null");
    assert_eq!(text(&db, &format!("{stored} 4")), "integer -1, text High, text");
}

// Queries

#[test]
fn queries_filter_by_an_enum() {
    let db = open();
    let ids = |tickets: Vec<Ticket>| tickets.iter().map(|ticket| ticket.id).collect::<Vec<_>>();
    assert_eq!(ids(query!(db.ticket.where_(|t| t.status == Status::Assigned)).to_list().unwrap()), [2]);
    assert_eq!(ids(query!(db.ticket.where_(|t| t.priority != Priority::High)).to_list().unwrap()), [1, 3]);
    assert_eq!(ids(query!(db.ticket.where_(|t| Status::Open < t.status)).to_list().unwrap()), [2, 3]);

    let (wanted, urgent) = ([Status::Open, Status::Closed], vec![Priority::High]);
    assert_eq!(ids(query!(db.ticket.where_(|t| wanted.contains(&t.status))).to_list().unwrap()), [1, 3]);
    assert_eq!(ids(query!(db.ticket.where_(|t| !urgent.contains(&t.priority))).to_list().unwrap()), [1, 3]);

    // A missing value differs from every variant, as `null != OrderStatus.Open` in C#.
    assert_eq!(ids(query!(db.ticket.where_(|t| t.previous == Some(Status::Open))).to_list().unwrap()), [2, 4]);
    assert_eq!(ids(query!(db.ticket.where_(|t| t.previous != Some(Status::Open))).to_list().unwrap()), [1, 3]);
    assert_eq!(ids(query!(db.ticket.where_(|t| t.requested.is_none())).to_list().unwrap()), [1, 3]);
    assert_eq!(ids(query!(db.ticket.where_(|t| t.requested == Some(t.priority))).to_list().unwrap()), [4]);
    assert_eq!(ids(query!(db.ticket.where_(|t| t.previous.unwrap_or(Status::Closed) == Status::Closed)).to_list().unwrap()), [1]);
    assert!(query!(db.ticket.select(|t| t.status)).contains(&Status::Rejected).execute().unwrap());

    let first = query!(db.ticket.where_(|t| t.status == Status::Closed)).first().execute().unwrap();
    assert_eq!(first, Ticket { id: 3, status: Status::Closed, priority: Priority::Normal, previous: Some(Status::Assigned), requested: None });
}

#[test]
fn queries_sort_group_join_include_and_select_an_enum() {
    let db = open();
    // By number, and by name: `High`, `Low`, `normal`.
    assert_eq!(query!(db.ticket.order_by(|t| t.status).select(|t| t.id)).to_list().unwrap(), [4, 1, 2, 3]);
    assert_eq!(query!(db.ticket.order_by_descending(|t| t.priority).then_by(|t| t.id).select(|t| t.id)).to_list().unwrap(), [3, 1, 2, 4]);
    assert_eq!(query!(db.ticket.max(|t| t.status)).execute().unwrap(), Some(Status::Closed));
    assert_eq!(query!(db.ticket.min(|t| t.requested)).execute().unwrap(), Some(Some(Priority::High)));

    let counts = query!(db.ticket.group_by(|t| t.priority).order_by(|g| g.key()).select(|g| (g.key(), g.count()))).to_list().unwrap();
    assert_eq!(counts, [(Priority::High, 2), (Priority::Low, 1), (Priority::Normal, 1)]);
    let mut previous = query!(db.ticket.select(|t| t.previous)).distinct().to_list().unwrap();
    previous.sort_by_key(|status| status.map(|status| status as i32));
    assert_eq!(previous, [None, Some(Status::Open), Some(Status::Assigned)]);

    let hours = query!(db.ticket.join(&db.rule, |t| t.priority, |r| r.priority).order_by(|(t, _)| t.id).select(|(t, r)| (t.status, r.hours))).to_list().unwrap();
    assert_eq!(hours, [(Status::Open, 72), (Status::Assigned, 4), (Status::Closed, 24), (Status::Rejected, 4)]);
    let rules: Table<RuleOfTickets, _> = Table::from_source(db.source().clone());
    let rules = query!(rules.order_by(|r| r.hours).include(|r| r.tickets)).to_list().unwrap();
    let rules: Vec<_> = rules.iter().map(|rule| (rule.hours, rule.tickets.iter().map(|ticket| ticket.id).collect::<Vec<_>>())).collect();
    assert_eq!(rules, [(4, vec![2, 4]), (24, vec![3]), (72, vec![1])]);
    let shown = query!(db.ticket.order_by(|t| t.id).select(|t| if t.status == Status::Rejected { Priority::Low } else { t.priority })).to_list().unwrap();
    assert_eq!(shown, [Priority::Low, Priority::High, Priority::Normal, Priority::Low]);
}

#[test]
fn subqueries_compare_and_return_an_enum() {
    let db = open();
    let slow = query!(db.ticket.where_(|t| db.rule.where_(|r| r.priority == t.priority).select(|r| r.hours).first() > 10).order_by(|t| t.id).select(|t| t.id));
    assert_eq!(slow.to_list().unwrap(), [1, 3]);
    let states = query!(db.ticket.order_by(|t| t.id).select(|t| db.rule.where_(|r| Some(r.priority) == t.requested).select(|r| r.state).first_or_default()));
    assert_eq!(states.to_list().unwrap(), [None, Some(Status::Open), None, Some(Status::Open)]);
    let used = query!(db.rule.where_(|r| db.ticket.where_(|t| t.id > 1).select(|t| t.priority).contains(&r.priority)).order_by(|r| r.hours).select(|r| r.priority));
    assert_eq!(used.to_list().unwrap(), [Priority::High, Priority::Normal]);
    let previous = query!(db.ticket.where_(|t| db.ticket.select(|o| Some(o.status)).contains(&t.previous)).order_by(|t| t.id).select(|t| t.id));
    assert_eq!(previous.to_list().unwrap(), [2, 3, 4]);
}

/// `o.status as i32` is valid Rust, and `(int)o.Status` valid in Entity Framework.
#[test]
fn an_enum_converts_to_its_number() {
    let db = open();
    let code = 10;
    assert_eq!(query!(db.ticket.where_(|t| t.status as i32 == code).select(|t| t.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(db.ticket.order_by(|t| t.id).select(|t| t.status as i64 * 2)).to_list().unwrap(), [0, 2, 20, -2]);
    assert_eq!(query!(db.ticket.sum(|t| t.status as f64 / 4.0)).execute().unwrap(), 2.5);
    assert_eq!(query!(db.ticket.where_(|t| t.previous.unwrap_or(Status::Rejected) as i32 == -1).select(|t| t.id)).to_list().unwrap(), [1]);
}

#[tokio::test]
async fn enums_on_an_async_connection() {
    let db = open_async().await;
    let list = query!(db.ticket.where_(|t| t.status == Status::Open || t.priority == Priority::High).order_by(|t| t.id)).to_list_async().await.unwrap();
    let mut expected = rows().0;
    expected.remove(2);
    assert_eq!(list.iter().map(|ticket| ticket.id).collect::<Vec<_>>(), [1, 2, 4]);
    assert_eq!(list.into_iter().map(|ticket| Ticket { id: 0, ..ticket }).collect::<Vec<_>>(), expected);

    let counts = query!(db.ticket.count_by(|t| t.previous).order_by_descending(|t| t.previous)).to_list_async().await.unwrap();
    assert_eq!(counts, [(Some(Status::Assigned), 1), (Some(Status::Open), 2), (None, 1)]);
    let changed = query!(db.ticket.where_(|t| t.priority == Priority::High).execute_update_async(|t| t.priority.set(Priority::Normal))).await.unwrap();
    assert_eq!(changed, 2);
    assert_eq!(query!(db.ticket.where_(|t| t.priority == Priority::Normal)).count_async().await.unwrap(), 3);

    let mut rule = db.rule.find_async(Priority::Normal).await.unwrap().unwrap();
    assert_eq!(rule, Rule { priority: Priority::Normal, hours: 24, state: Status::Open });
    rule.state = Status::Closed;
    db.rule.update(&rule);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    assert_eq!(db.rule.as_no_tracking().find_async(&rule.priority).await.unwrap(), Some(rule));

    db.source().lock().await.unwrap().execute("UPDATE rules SET state = 5, priority = 'low' WHERE priority = 'Low'").await.unwrap();
    let error = query!(db.rule.where_(|r| r.hours == 72)).first_async().await.unwrap_err();
    assert!(matches!(error, QueryError::Conversion { column: 2, found: Value::Int(5), .. }), "{error}");
}

// Changes

#[test]
fn saves_write_an_enum_that_changed() {
    let db = open();
    let mut ticket = db.ticket.find(2).execute().unwrap().unwrap();
    db.ticket.update(&ticket);
    assert_eq!(db.save_changes().unwrap(), 0, "nothing changed");
    (ticket.status, ticket.requested) = (Status::Closed, None);
    db.ticket.update(&ticket);
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(text(&db, "SELECT status || ' ' || priority || ' ' || previous || ' ' || ifnull(requested, '-') FROM tickets WHERE id = 2"), "10 High 0 -");

    query!(db.ticket.where_(|t| t.id == 2).execute_update(|t| (t.previous.set(Some(t.status)), t.priority.set(Priority::Low)))).unwrap();
    let reset = true;
    let changed = query!(db.ticket.where_(|t| t.status == Status::Closed).execute_update(|t, s| {
        s.set(t.status, if t.previous == Some(Status::Closed) { Status::Open } else { Status::Rejected });
        if reset {
            s.set(t.requested, Some(t.priority));
        }
    }));
    assert_eq!(changed.unwrap(), 2);
    let stored = query!(db.ticket.as_no_tracking().where_(|t| t.id == 2 || t.id == 3).order_by(|t| t.id)).to_list().unwrap();
    assert_eq!(stored[0], Ticket { id: 2, status: Status::Open, priority: Priority::Low, previous: Some(Status::Closed), requested: Some(Priority::Low) });
    assert_eq!(stored[1], Ticket { id: 3, status: Status::Rejected, priority: Priority::Normal, previous: Some(Status::Assigned), requested: Some(Priority::Normal) });
}

#[test]
fn an_enum_is_a_key_and_a_concurrency_token() {
    let db = open();
    let mut rule = db.rule.find(Priority::High).execute().unwrap().unwrap();
    assert_eq!(rule, Rule { priority: Priority::High, hours: 4, state: Status::Open });
    rule.hours = 2;
    rule.state = Status::Assigned;
    db.rule.update(&rule);
    assert_eq!(db.save_changes().unwrap(), 1);

    // Another user changes the token meanwhile.
    raw(&db, "UPDATE rules SET state = 10 WHERE priority = 'High'");
    rule.hours = 1;
    db.rule.update(&rule);
    assert!(matches!(db.save_changes(), Err(QueryError::RowNotFound { .. })));
    db.source().discard_changes();
    assert_eq!(text(&db, "SELECT hours || ' ' || state FROM rules WHERE priority = 'High'"), "2 10");

    db.rule.remove(&db.rule.find(Priority::High).execute().unwrap().unwrap());
    assert_eq!(db.save_changes().unwrap(), 1);
    assert_eq!(db.rule.find(Priority::High).execute().unwrap(), None);
}

// Declarations

/// What an enum may look like: a size, a name that is a keyword, a variant that is on its way out.
#[test]
fn enums_of_other_shapes_are_columns() {
    mod shapes {
        use super::DbEnum;

        #[derive(DbEnum, Debug, PartialEq)]
        #[repr(u64)]
        #[non_exhaustive]
        pub(super) enum Wide {
            Zero,
            #[deprecated]
            Few = 3,
            Max = i64::MAX as u64,
        }

        #[derive(DbEnum, Debug, PartialEq)]
        #[repr(i64)]
        pub(super) enum Signed {
            Min = i64::MIN,
        }

        #[derive(DbEnum, Debug, PartialEq)]
        #[db_enum(text)]
        pub(super) enum r#Kind {
            r#Type,
            #[allow(non_camel_case_types)]
            r#struct,
            #[deprecated]
            #[db_enum(name = "old \"name\"")]
            Old,
            Größe,
        }
    }
    use shapes::{Kind, Signed, Wide};

    assert_eq!((Wide::Max.to_value(), Signed::Min.to_value()), (Value::Int(i64::MAX), Value::Int(i64::MIN)));
    assert_eq!(Signed::from_value(Value::Int(i64::MIN)), Ok(Signed::Min));
    assert_eq!(Wide::from_value(Value::Int(0)), Ok(Wide::Zero));
    assert_eq!(Wide::from_value(Value::Int(3)).unwrap().to_value(), Value::Int(3));
    assert_eq!([Kind::Type, Kind::r#struct, Kind::Größe].map(|kind| kind.to_value()), ["Type", "struct", "Größe"].map(|name| Value::Text(name.into())));
    assert_eq!(Kind::from_value(Value::Text("old \"name\"".into())).unwrap().to_value(), Value::Text("old \"name\"".into()));
}

#[test]
#[should_panic(expected = "the number of this variant does not fit a column")]
fn a_number_of_more_than_64_bits_does_not_compile() {
    // `#[derive(DbEnum)]` calls it in a constant, where the panic is a compile error.
    linqrs::query::macro_support::check_variant_number(i128::from(i64::MAX) + 1);
}
