use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use linqrs::query;
use linqrs::query::sqlx::{Executor as _, SqliteConnection};
use linqrs::query::{Entity, SharedConnection, SqlValue, Table, Value};
use uuid::Uuid;

const SCHEMA: &str = "
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        at TEXT NOT NULL,
        day TEXT NOT NULL,
        time TEXT NOT NULL,
        stamp TEXT NOT NULL,
        local TEXT NOT NULL,
        guid TEXT NOT NULL,
        ended TEXT
    );
";

/// One column of each type, as an Entity Framework entity with `DateTime`, `DateOnly`,
/// `TimeOnly`, `DateTimeOffset` and `Guid` properties would map them.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "events")]
struct Event {
    id: i64,
    name: String,
    at: NaiveDateTime,
    day: NaiveDate,
    time: NaiveTime,
    stamp: DateTime<Utc>,
    local: DateTime<FixedOffset>,
    guid: Uuid,
    ended: Option<NaiveDateTime>,
}

fn at(hour: u32, minute: u32, second: u32, nanosecond: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2024, 3, 1).unwrap().and_hms_nano_opt(hour, minute, second, nanosecond).unwrap()
}

fn event(name: &str, when: NaiveDateTime) -> Event {
    let offset = FixedOffset::east_opt(2 * 3600).unwrap();
    Event {
        id: 0,
        name: name.to_owned(),
        at: when,
        day: when.date(),
        time: when.time(),
        stamp: Utc.from_utc_datetime(&when),
        local: offset.from_local_datetime(&when).unwrap(),
        guid: Uuid::from_u128(0x7e3a_0f44_1b2c_4d5e_8f60_7182_93a4_b5c6),
        ended: None,
    }
}

fn text<T: SqlValue<T>>(value: T) -> String {
    match value.to_value() {
        Value::Text(text) => text,
        other => panic!("not text: {other:?}"),
    }
}

#[test]
fn values_use_the_formats_of_entity_framework() {
    assert_eq!(text(at(12, 34, 56, 0)), "2024-03-01 12:34:56");
    assert_eq!(text(at(12, 34, 56, 500_000_000)), "2024-03-01 12:34:56.5");
    // .NET keeps ticks of 100 nanoseconds: finer digits are dropped.
    assert_eq!(text(at(12, 34, 56, 123_456_789)), "2024-03-01 12:34:56.1234567");
    assert_eq!(text(Utc.from_utc_datetime(&at(8, 0, 0, 0))), "2024-03-01 08:00:00");
    let offset = FixedOffset::west_opt(5 * 3600 + 1800).unwrap();
    assert_eq!(text(offset.from_local_datetime(&at(8, 0, 0, 250_000_000)).unwrap()), "2024-03-01 08:00:00.25-05:30");
    assert_eq!(text(at(0, 0, 0, 0).date()), "2024-03-01");
    assert_eq!(text(NaiveTime::from_hms_opt(8, 30, 0).unwrap()), "08:30:00");
    assert_eq!(text(NaiveTime::from_hms_milli_opt(8, 30, 0, 250).unwrap()), "08:30:00.2500000");
    assert_eq!(text(Uuid::from_u128(0x7e3a_0f44_1b2c_4d5e_8f60_7182_93a4_b5c6)), "7E3A0F44-1B2C-4D5E-8F60-718293A4B5C6");
}

#[test]
fn entities_round_trip_and_filter_by_time() {
    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch(SCHEMA).unwrap();
    let events: Table<Event, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let mut noon = event("noon", at(12, 0, 0, 0));
    let mut later = event("later", at(12, 0, 0, 500_000_000));
    let mut evening = event("evening", at(19, 45, 30, 123_456_700));
    evening.ended = Some(at(21, 0, 0, 0));
    let added = events.add_range(&[noon.clone(), later.clone(), evening.clone()]);
    conn.save_changes().unwrap();
    for (added, event) in added.iter().zip([&mut noon, &mut later, &mut evening]) {
        added.assign_key(event);
    }

    let read = query!(events.order_by(|e| e.id)).to_list().unwrap();
    assert_eq!(read, [noon.clone(), later.clone(), evening.clone()]);

    // The text sorts in time order, also for fractions of a second.
    let cutoff = at(12, 0, 0, 0);
    let after = query!(events.where_(|e| e.at > cutoff).order_by(|e| e.at).select(|e| e.name)).to_list().unwrap();
    assert_eq!(after, ["later", "evening"]);
    let since = Utc.from_utc_datetime(&at(19, 0, 0, 0));
    assert_eq!(query!(events.where_(|e| e.stamp >= since)).count().execute().unwrap(), 1);
    let day = at(0, 0, 0, 0).date();
    assert_eq!(query!(events.where_(|e| e.day == day)).count().execute().unwrap(), 3);
    let guid = noon.guid;
    assert_eq!(query!(events.where_(|e| e.guid == guid)).count().execute().unwrap(), 3);
    assert_eq!(query!(events.where_(|e| e.ended.is_some()).select(|e| e.ended)).first().execute().unwrap(), Some(at(21, 0, 0, 0)));
    assert_eq!(query!(events.max(|e| e.at)).execute().unwrap(), Some(at(19, 45, 30, 123_456_700)));
}

#[test]
fn rows_written_by_entity_framework_and_sqlite_read_back() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    // Entity Framework's formats, SQLite's own `datetime('now')` format, ISO 8601 with `T` and
    // `Z`, and a lowercase GUID.
    connection
        .execute_batch(
            "INSERT INTO events VALUES (1, 'ef', '2024-03-01 12:34:56.1234567', '2024-03-01', '08:30:00.2500000',
                '2024-03-01 12:34:56', '2024-03-01 12:34:56.5+02:00', '7E3A0F44-1B2C-4D5E-8F60-718293A4B5C6', NULL);
             INSERT INTO events VALUES (2, 'iso', '2024-03-01T12:34:56', '2024-03-01', '08:30',
                '2024-03-01T10:34:56Z', '2024-03-01T12:34:56.5+02:00', '7e3a0f44-1b2c-4d5e-8f60-718293a4b5c6', datetime('2024-03-01 13:00:00'));",
        )
        .unwrap();
    let events = query!(Event::query().order_by(|e| e.id)).to_list_on(&connection).unwrap();
    assert_eq!(events[0].at, at(12, 34, 56, 123_456_700));
    assert_eq!(events[0].time, NaiveTime::from_hms_milli_opt(8, 30, 0, 250).unwrap());
    assert_eq!(events[0].local.offset().local_minus_utc(), 2 * 3600);
    assert_eq!(events[1].at, at(12, 34, 56, 0));
    assert_eq!(events[1].time, NaiveTime::from_hms_opt(8, 30, 0).unwrap());
    assert_eq!(events[1].stamp, Utc.from_utc_datetime(&at(10, 34, 56, 0)));
    assert_eq!(events[0].local, events[1].local);
    assert_eq!(events[0].guid, events[1].guid);
    assert_eq!(events[1].ended, Some(at(13, 0, 0, 0)));
}

#[test]
fn guids_read_from_dotnet_blobs() {
    use linqrs::query::FromValue;

    // `Guid.ToByteArray` stores the first three groups little-endian.
    let bytes = vec![0x44, 0x0f, 0x3a, 0x7e, 0x2c, 0x1b, 0x5e, 0x4d, 0x8f, 0x60, 0x71, 0x82, 0x93, 0xa4, 0xb5, 0xc6];
    assert_eq!(Uuid::from_value(Value::Blob(bytes)), Ok(Uuid::from_u128(0x7e3a_0f44_1b2c_4d5e_8f60_7182_93a4_b5c6)));
    assert!(Uuid::from_value(Value::Text("not a guid".into())).is_err());
    assert!(NaiveDateTime::from_value(Value::Text("yesterday".into())).is_err());
}

#[tokio::test]
async fn entities_round_trip_asynchronously() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let events: Table<Event, SharedConnection<SqliteConnection>> = Table::from_source(conn.clone());
    let mut launch = event("launch", at(9, 15, 0, 750_000_000));
    let added = events.add(&launch);
    conn.save_changes_async().await.unwrap();
    added.assign_key(&mut launch);
    assert_eq!(query!(events.where_(|e| e.name == "launch")).single_async().await.unwrap(), launch);
}

// Decimals

use rust_decimal::Decimal;

/// A price as an Entity Framework `decimal` property maps it on SQLite.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "products")]
struct Product {
    product_id: i64,
    price: Decimal,
    discount: Option<Decimal>,
}

#[test]
fn decimals_use_the_format_of_entity_framework() {
    assert_eq!(text(Decimal::new(15, 1)), "1.5");
    assert_eq!(text(Decimal::from(12)), "12.0");
    assert_eq!(text(Decimal::new(-25, 2)), "-0.25");
    // Trailing zeros are dropped, so equal values have equal text.
    assert_eq!(text(Decimal::new(1500, 3)), "1.5");
}

#[test]
fn decimals_round_trip_and_compare_equal() {
    use linqrs::query::FromValue;

    let conn = SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap());
    conn.lock().execute_batch("CREATE TABLE products (product_id INTEGER PRIMARY KEY, price TEXT NOT NULL, discount TEXT)").unwrap();
    let products: Table<Product, SharedConnection<rusqlite::Connection>> = Table::from_source(conn.clone());
    let mut tea = Product { product_id: 0, price: Decimal::new(1250, 2), discount: Some(Decimal::new(5, 1)) };
    let added = products.add(&tea);
    products.add(&Product { product_id: 0, price: Decimal::from(3), discount: None });
    conn.save_changes().unwrap();
    added.assign_key(&mut tea);
    let price = Decimal::new(125, 1);
    assert_eq!(query!(products.where_(|p| p.price == price)).first().execute().unwrap(), tea);
    assert_eq!(products.find(2).execute().unwrap().map(|product| product.price), Some(Decimal::from(3)));

    // A column that stores numbers reads too.
    assert_eq!(Decimal::from_value(Value::Int(7)), Ok(Decimal::from(7)));
    assert_eq!(Decimal::from_value(Value::Float(0.5)), Ok(Decimal::new(5, 1)));
    assert!(Decimal::from_value(Value::Text("cheap".into())).is_err());
}

// Key conventions

#[test]
fn the_key_is_named_after_the_type_without_an_id_field() {
    use linqrs::query::EntityValues;

    #[derive(Entity)]
    #[entity(table = "tags")]
    struct Tag {
        tag_id: String,
        label: String,
    }

    #[derive(Entity)]
    #[entity(table = "both")]
    struct Both {
        both_id: i64,
        id: i64,
    }

    // `product_id` is the key of a `Product`, generated because it is an integer.
    assert_eq!((Product::KEY, Product::GENERATED), (&[0usize][..], &[0usize][..]));
    assert_eq!((Tag::KEY, Tag::GENERATED), (&[0usize][..], &[][..]));
    // A field named `id` comes first, as in Entity Framework.
    assert_eq!(Both::KEY, [1]);
    let _ = (Tag { tag_id: String::new(), label: String::new() }.label, Both { both_id: 0, id: 0 }.both_id);
}
