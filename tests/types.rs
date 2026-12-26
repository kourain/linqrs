use linqrs::query::sqlx::sqlite::SqlitePoolOptions;
use linqrs::query::sqlx::{Executor as _, SqliteConnection, SqlitePool};
use linqrs::query::{functions, Entity, MySql, Postgres, SharedConnection, SqlValue, Sqlite, Table, TableSchema, Value};
use linqrs::{query, sql};
use time::macros::{date, datetime, offset, time};
use time::{Date, Duration, Month, OffsetDateTime, PlainDateTime, Time, UtcDateTime, Weekday};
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
    at: PlainDateTime,
    day: Date,
    time: Time,
    stamp: UtcDateTime,
    local: OffsetDateTime,
    guid: Uuid,
    ended: Option<PlainDateTime>,
}

fn at(hour: u8, minute: u8, second: u8, nanosecond: u32) -> PlainDateTime {
    date!(2024-03-01).with_hms_nano(hour, minute, second, nanosecond).unwrap()
}

fn event(name: &str, when: PlainDateTime) -> Event {
    Event {
        id: 0,
        name: name.to_owned(),
        at: when,
        day: when.date(),
        time: when.time(),
        stamp: when.as_utc(),
        local: when.assume_offset(offset!(+2)),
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
    assert_eq!(text(at(8, 0, 0, 0).as_utc()), "2024-03-01 08:00:00");
    assert_eq!(text(at(8, 0, 0, 250_000_000).assume_offset(offset!(-5:30))), "2024-03-01 08:00:00.25-05:30");
    assert_eq!(text(at(0, 0, 0, 0).date()), "2024-03-01");
    assert_eq!(text(time!(8:30)), "08:30:00");
    assert_eq!(text(time!(8:30:00.25)), "08:30:00.2500000");
    assert_eq!(text(Uuid::from_u128(0x7e3a_0f44_1b2c_4d5e_8f60_7182_93a4_b5c6)), "7E3A0F44-1B2C-4D5E-8F60-718293A4B5C6");
}

#[test]
fn columns_of_these_types_are_text() {
    assert_eq!(
        TableSchema::of::<Event>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "events" ("id" INTEGER NOT NULL CONSTRAINT "PK_events" PRIMARY KEY AUTOINCREMENT, "name" TEXT NOT NULL, "at" TEXT NOT NULL, "day" TEXT NOT NULL, "time" TEXT NOT NULL, "stamp" TEXT NOT NULL, "local" TEXT NOT NULL, "guid" TEXT NOT NULL, "ended" TEXT)"#
    );
    assert_eq!(
        TableSchema::of::<Product>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "products" ("product_id" INTEGER NOT NULL CONSTRAINT "PK_products" PRIMARY KEY AUTOINCREMENT, "price" TEXT NOT NULL, "discount" TEXT)"#
    );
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
    let since = at(19, 0, 0, 0).as_utc();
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
    assert_eq!(events[0].time, time!(8:30:00.25));
    assert_eq!(events[0].local.offset(), offset!(+2));
    assert_eq!(events[1].at, at(12, 34, 56, 0));
    assert_eq!(events[1].time, time!(8:30));
    assert_eq!(events[1].stamp, at(10, 34, 56, 0).as_utc());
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
    assert!(PlainDateTime::from_value(Value::Text("yesterday".into())).is_err());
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

#[derive(Entity)]
#[entity(table = "shelves")]
struct Shelf {
    id: i64,
    products: Vec<Shelved>,
}

#[derive(Entity)]
#[entity(table = "products")]
struct Shelved {
    #[entity(key)]
    product_id: i64,
    #[entity(foreign_key = Shelf)]
    shelf_id: i64,
    price: Decimal,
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
    assert_eq!(Decimal::from_value(Value::Float(0.1)).unwrap().to_string(), "0.1", "not the binary fraction closest to it");
    assert_eq!(Decimal::from_value(Value::Text("1.25E+2".into())), Ok(Decimal::from(125)));
    assert!(Decimal::from_value(Value::Text("cheap".into())).is_err());
}

/// Prices whose text does not sort as their numbers do, in a column of `price_type`.
fn shop(price_type: &str) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(&format!(
            "CREATE TABLE products (product_id INTEGER PRIMARY KEY, price {price_type} NOT NULL, discount {price_type});
             INSERT INTO products VALUES (1, '9.5', NULL), (2, '10.0', '0.5'), (3, '100.0', '-3.25'), (4, '0.1', '0.2'), (5, '-2.0', '0.1');"
        ))
        .unwrap();
    connection
}

#[test]
fn decimals_are_text_only_on_sqlite() {
    let limit = Decimal::new(95, 1);
    let query = query!(Product::query().where_(|p| p.price * Decimal::from(2) > limit && p.discount.is_some()).order_by(|p| p.price).then_by_descending(|p| p.product_id).select(|p| -p.price));
    assert_eq!(
        query.to_sql(&Sqlite).sql,
        r#"SELECT linqrs_neg("price") FROM "products" WHERE linqrs_compare(linqrs_mul("price", ?), ?) > 0 AND "discount" IS NOT NULL ORDER BY "price" COLLATE linqrs_decimal, "product_id" DESC"#
    );
    assert_eq!(
        query.to_sql(&Postgres).sql,
        r#"SELECT -"price" FROM "products" WHERE "price" * $1 > $2 AND "discount" IS NOT NULL ORDER BY "price", "product_id" DESC"#
    );
    let event = query!(Event::query().where_(|e| e.local < e.local && e.local != e.local).order_by_descending(|e| e.local).select(|e| e.name));
    assert_eq!(
        event.to_sql(&Sqlite).sql,
        r#"SELECT "name" FROM "events" WHERE "local" < "local" COLLATE linqrs_instant AND "local" <> "local" COLLATE linqrs_instant ORDER BY "local" COLLATE linqrs_instant DESC"#
    );
    assert_eq!(event.to_sql(&MySql).sql, "SELECT `name` FROM `events` WHERE `local` < `local` AND `local` <> `local` ORDER BY `local` DESC");
    // Other types are compared as they are stored.
    assert_eq!(query!(Event::query().order_by(|e| e.at).select(|e| e.at)).to_sql(&Sqlite).sql, r#"SELECT "at" FROM "events" ORDER BY "at""#);
}

#[test]
fn decimals_compare_and_sort_as_numbers() {
    // The column of Entity Framework, one that turns the text into numbers, and one that keeps
    // what it gets.
    for price_type in ["TEXT", "NUMERIC", "DECIMAL(10, 2)", ""] {
        let connection = shop(price_type);
        let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
        let ids = |query: Table<Product, &rusqlite::Connection>| query!(query.order_by(|p| p.product_id).select(|p| p.product_id)).to_list().unwrap();
        let limit = Decimal::new(95, 1);
        assert_eq!(ids(query!(products.where_(|p| p.price > limit))), [2, 3], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| p.price >= limit))), [1, 2, 3], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| limit > p.price))), [4, 5], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| p.price <= limit && p.price != Decimal::from(-2)))), [1, 4], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| p.price == Decimal::from(10)))), [2], "{price_type}");
        // Two columns, and a nullable one, which `NULL` leaves out.
        assert_eq!(ids(query!(products.where_(|p| Some(p.price) < p.discount))), [4, 5], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| p.discount.unwrap_or(Decimal::ZERO) >= p.price))), [4, 5], "{price_type}");
        let wanted = [Decimal::from(10), Decimal::new(1, 1), Decimal::from(7)];
        assert_eq!(ids(query!(products.where_(|p| wanted.contains(&p.price)))), [2, 4], "{price_type}");

        let by_price = query!(products.order_by(|p| p.price).select(|p| p.product_id)).to_list().unwrap();
        assert_eq!(by_price, [5, 4, 1, 2, 3], "{price_type}");
        assert_eq!(query!(products.min_by(|p| p.price)).execute().unwrap().map(|product| product.product_id), Some(5), "{price_type}");
        assert_eq!(query!(products.max_by(|p| p.price)).execute().unwrap().map(|product| product.product_id), Some(3), "{price_type}");
        assert_eq!(query!(products.max(|p| p.price)).execute().unwrap(), Some(Decimal::from(100)), "{price_type}");
        assert_eq!(query!(products.min(|p| p.price)).execute().unwrap(), Some(Decimal::from(-2)), "{price_type}");
        // The page of an include that sorts by a decimal.
        connection.execute_batch("ALTER TABLE products ADD COLUMN shelf_id INTEGER NOT NULL DEFAULT 1; CREATE TABLE shelves (id INTEGER PRIMARY KEY); INSERT INTO shelves VALUES (1)").unwrap();
        let dearest = query!(Shelf::query().include(|s| s.products.order_by_descending(|p| p.price).take(2))).first().execute_on(&connection).unwrap();
        assert_eq!(dearest.products.iter().map(|product| product.product_id).collect::<Vec<_>>(), [3, 2], "{price_type}");
    }
}

#[test]
fn decimals_calculate_exactly() {
    for price_type in ["TEXT", "NUMERIC"] {
        let connection = shop(price_type);
        let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
        let of = |id: i64| query!(products.where_(|p| p.product_id == id));
        let sum = query!(products.where_(|p| p.product_id > 3).sum(|p| p.discount.unwrap_or(Decimal::ZERO))).execute().unwrap();
        assert_eq!(sum, Decimal::new(3, 1), "0.2 + 0.1 in {price_type}");
        assert_eq!(query!(products.sum(|p| p.discount)).execute().unwrap(), Some(Decimal::new(-245, 2)), "`NULL` counts for nothing");
        assert_eq!(query!(products.where_(|p| p.product_id > 9).sum(|p| p.price)).execute().unwrap(), Decimal::ZERO);
        let calculated = query!(of(4).select(|p| (p.price + Decimal::new(2, 1), p.price - Decimal::from(1), p.price * p.price, Decimal::from(1) / Decimal::from(8) + p.price / Decimal::from(4), -p.price)));
        assert_eq!(
            calculated.first().execute().unwrap(),
            (Decimal::new(3, 1), Decimal::new(-9, 1), Decimal::new(1, 2), Decimal::new(15, 2), Decimal::new(-1, 1)),
            "{price_type}"
        );
        let functions = query!(of(3).select(|p| (p.discount.unwrap_or(Decimal::ZERO).abs(), p.discount.unwrap_or(Decimal::ZERO).floor(), p.discount.unwrap_or(Decimal::ZERO).ceil(), p.price.sqrt(), p.price % Decimal::from(7))));
        assert_eq!(
            functions.first().execute().unwrap(),
            (Decimal::new(325, 2), Decimal::from(-4), Decimal::from(-3), Decimal::from(10), Decimal::from(2)),
            "{price_type}"
        );
        assert_eq!(query!(of(1).select(|p| (p.price.round(), p.price.powi(2)))).first().execute().unwrap(), (Decimal::from(10), Decimal::new(9025, 2)));
        // A division by zero is `NULL`, as for other numbers in SQLite.
        assert_eq!(query!(of(1).select(|p| Some(p.price / (p.price - p.price)))).first().execute().unwrap(), None);
        assert_eq!(query!(products.average(|p| p.price)).execute().unwrap(), Some(23.52));

        // A calculated column of an update is stored as Entity Framework stores it.
        query!(of(4).execute_update(|p| p.price.set(p.price + Decimal::new(2, 1)))).unwrap();
        assert_eq!(of(4).first().execute().unwrap().price, Decimal::new(3, 1), "{price_type}");
        let half: i64 = 8;
        let prices = query!(products.where_(|p| p.product_id < half).select(|p| if p.price > Decimal::from(50) { p.price / Decimal::from(2) } else { p.price }).order_by_descending(|p| p.price)).to_list().unwrap();
        assert_eq!(prices[0], Decimal::from(50));
    }
    let connection = shop("TEXT");
    let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
    query!(products.where_(|p| p.product_id == 4).execute_update(|p| p.price.set(p.price + Decimal::new(2, 1)))).unwrap();
    let stored: String = connection.query_row("SELECT price FROM products WHERE product_id = 4", [], |row| row.get(0)).unwrap();
    assert_eq!(stored, "0.3");
}

#[test]
fn numbers_convert_to_decimals() {
    #[derive(Entity, Debug)]
    #[entity(table = "lines")]
    struct Line {
        id: i64,
        price: Decimal,
        quantity: i32,
        weight: f64,
    }

    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE lines (id INTEGER PRIMARY KEY, price TEXT NOT NULL, quantity INTEGER NOT NULL, weight REAL NOT NULL);
             INSERT INTO lines VALUES (1, '0.1', 3, 0.1), (2, '19.99', 2, 2.5), (3, '7.0', 10, -2.7);",
        )
        .unwrap();
    let lines: Table<Line, &rusqlite::Connection> = Table::from_source(&connection);
    let totals = query!(lines.order_by_descending(|l| l.price * Decimal::from(l.quantity)).select(|l| (l.id, l.price * Decimal::from(l.quantity))));
    assert_eq!(
        totals.to_sql(&Sqlite).sql,
        r#"SELECT "id", linqrs_mul("price", linqrs_decimal("quantity")) FROM "lines" ORDER BY (linqrs_mul("price", linqrs_decimal("quantity"))) COLLATE linqrs_decimal DESC"#
    );
    assert_eq!(totals.to_sql(&Postgres).sql, r#"SELECT "id", "price" * CAST("quantity" AS DECIMAL) FROM "lines" ORDER BY "price" * CAST("quantity" AS DECIMAL) DESC"#);
    assert_eq!(totals.to_list().unwrap(), [(3, Decimal::from(70)), (2, Decimal::new(3998, 2)), (1, Decimal::new(3, 1))]);
    assert_eq!(query!(lines.sum(|l| l.price * Decimal::from(l.quantity))).execute().unwrap(), Decimal::new(11028, 2));
    // Integers compare and divide as decimals once they are converted.
    let thirds = query!(lines.where_(|l| Decimal::from(l.quantity) / Decimal::from(4) > Decimal::new(5, 1)).order_by(|l| l.id).select(|l| Decimal::from(l.quantity) / Decimal::from(4)));
    assert_eq!(thirds.to_list().unwrap(), [Decimal::new(75, 2), Decimal::new(25, 1)]);
    // Rust has no operator for these, as C# has with `(decimal)` and `(double)`.
    assert_eq!(query!(lines.order_by(|l| l.id).select(|l| l.weight as Decimal)).first().execute().unwrap(), Decimal::new(1, 1));
    assert_eq!(query!(lines.order_by(|l| l.id).select(|l| l.price as f64 * l.weight)).last().execute().unwrap(), 7.0 * -2.7);
    // `as` cuts a fraction off.
    assert_eq!(query!(lines.order_by(|l| l.id).select(|l| l.weight as i64)).to_list().unwrap(), [0, 2, -2]);
    assert_eq!(query!(lines.order_by(|l| l.id).select(|l| l.price as i32)).to_list().unwrap(), [0, 19, 7]);
    query!(lines.where_(|l| l.id == 1).execute_update(|l| l.price.set(Decimal::from(l.quantity)))).unwrap();
    let stored: String = connection.query_row("SELECT price FROM lines WHERE id = 1", [], |row| row.get(0)).unwrap();
    assert_eq!(stored, "3.0", "in the format of the other prices");
}

#[test]
fn decimals_group_by_their_value() {
    let connection = shop("TEXT");
    // Text that this crate does not write, for a price that is there already.
    connection.execute_batch("INSERT INTO products VALUES (6, '10.00', '1'), (7, '1e1', '1.0')").unwrap();
    let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
    let groups = query!(products.group_by(|p| p.price).where_(|g| g.max(|p| p.discount) > Some(Decimal::ZERO)).order_by(|g| g.key()).select(|g| (g.key(), g.count(), g.sum(|p| p.price)))).to_list().unwrap();
    assert_eq!(
        groups,
        [(Decimal::from(-2), 1, Decimal::from(-2)), (Decimal::new(1, 1), 1, Decimal::new(1, 1)), (Decimal::from(10), 3, Decimal::from(30))]
    );
    assert_eq!(query!(products.select(|p| p.price).distinct()).count().execute().unwrap(), 5);
    assert!(query!(products.select(|p| p.price)).contains(&Decimal::from(100)).execute().unwrap());
}

#[test]
fn decimals_of_subqueries_are_numbers() {
    for price_type in ["TEXT", "NUMERIC", "DECIMAL(10, 2)", ""] {
        let connection = shop(price_type);
        let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
        let ids = |query: Table<Product, &rusqlite::Connection>| query!(query.order_by(|p| p.product_id).select(|p| p.product_id)).to_list().unwrap();
        // The text of 9.5 is larger than that of 10.0 and of 100.0.
        assert_eq!(ids(query!(products.where_(|p| products.where_(|q| q.price < p.price).count() == 2))), [1], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.max(|q| q.price) == Some(p.price)))), [3], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| p.price > products.where_(|q| q.product_id == 1).select(|q| q.price).first()))), [2, 3], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.where_(|q| q.product_id < p.product_id).sum(|q| q.price) > Decimal::from(100)))), [4, 5], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.where_(|q| q.price == p.price * Decimal::from(10)).any()))), [2], "{price_type}");
        let by_price = query!(products.order_by(|p| products.where_(|q| q.product_id == p.product_id).select(|q| q.price).first()).select(|p| p.product_id));
        assert_eq!(by_price.to_list().unwrap(), [5, 4, 1, 2, 3], "{price_type}");
        // Among the values of a column, and among those that SQLite calculates as text.
        assert_eq!(ids(query!(products.where_(|p| products.where_(|q| q.product_id > 2).select(|q| q.price).contains(&p.price)))), [3, 4, 5], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.select(|q| q.price * Decimal::from(10)).contains(&p.price)))), [3], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.select(|q| q.price).contains(&(p.price * Decimal::from(10)))))), [2], "{price_type}");
        assert_eq!(ids(query!(products.where_(|p| products.where_(|q| q.product_id != 2).select(|q| q.discount).contains(&p.discount)))), [1, 3, 4, 5], "{price_type}");
        assert_eq!(query!(products.where_(|p| p.product_id < 3).select(|p| products.where_(|q| q.price > p.price).min(|q| q.price)).to_list()).unwrap(), [Some(Decimal::from(10)), Some(Decimal::from(100))], "{price_type}");
    }
}

#[test]
fn a_decimal_of_a_related_entity_is_one() {
    #[derive(Entity)]
    #[entity(table = "lines")]
    struct Line {
        id: i64,
        #[entity(foreign_key = Product)]
        product_id: i64,
        #[entity(navigation)]
        product: Option<Product>,
    }

    let lines = query!(Line::query().where_(|l| l.product.price > Decimal::from(9)).select(|l| l.id));
    assert_eq!(
        lines.to_sql(&Sqlite).sql,
        r#"SELECT "j0"."id" FROM "lines" AS "j0" LEFT JOIN "products" AS "j1" ON "j0"."product_id" = "j1"."product_id" WHERE linqrs_compare("j1"."price", ?) > 0"#
    );
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE products (product_id INTEGER PRIMARY KEY, price TEXT NOT NULL, discount TEXT); CREATE TABLE lines (id INTEGER PRIMARY KEY, product_id INTEGER NOT NULL);
             INSERT INTO products VALUES (1, '10.0', NULL), (2, '9.0', NULL); INSERT INTO lines VALUES (1, 2), (2, 1);",
        )
        .unwrap();
    assert_eq!(lines.to_list_on(&connection).unwrap(), [2], "10.0 is more than 9, although its text comes before");
}

#[test]
fn decimals_that_do_not_fit_or_read_fail() {
    let connection = shop("TEXT");
    let products: Table<Product, &rusqlite::Connection> = Table::from_source(&connection);
    let error = query!(products.select(|p| p.price * Decimal::MAX)).to_list().unwrap_err();
    assert!(error.to_string().contains("does not fit"), "{error}");
    connection.execute_batch("INSERT INTO products VALUES (6, 'cheap', NULL)").unwrap();
    let error = query!(products.where_(|p| p.price > Decimal::ZERO)).to_list().unwrap_err();
    assert!(error.to_string().contains("not a decimal"), "{error}");
    // Sorting has no error: text that is no number comes last.
    assert_eq!(query!(products.order_by_descending(|p| p.price).select(|p| p.product_id)).first().execute().unwrap(), 6);
}

#[tokio::test]
async fn decimals_compare_and_calculate_asynchronously() {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
    pool.execute("CREATE TABLE products (product_id INTEGER PRIMARY KEY, price TEXT NOT NULL, discount TEXT); INSERT INTO products VALUES (1, '9.5', NULL), (2, '10.0', '0.1'), (3, '100.0', '0.2')")
        .await
        .unwrap();
    let products: Table<Product, SqlitePool> = Table::from_source(pool);
    let limit = Decimal::new(95, 1);
    let dear = query!(products.where_(|p| p.price > limit).order_by_descending(|p| p.price).select(|p| p.product_id)).to_list_async().await.unwrap();
    assert_eq!(dear, [3, 2]);
    assert_eq!(query!(products.sum_async(|p| p.discount)).await.unwrap(), Some(Decimal::new(3, 1)));
    assert_eq!(query!(products.max_async(|p| p.price)).await.unwrap(), Some(Decimal::from(100)));
    query!(products.where_(|p| p.product_id == 2).execute_update_async(|p| p.price.set(p.price * Decimal::new(11, 1)))).await.unwrap();
    assert_eq!(products.find_async(2).await.unwrap().unwrap().price, Decimal::from(11));
}

/// A type of one's own that wraps a decimal compares as one when it says so.
#[test]
fn a_type_that_wraps_a_decimal_compares_as_one() {
    use linqrs::query::{FromValue, Number, NumberType, ValueKind};

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct Price(Decimal);

    // To calculate with it.
    impl Number for Price {
        const TYPE: NumberType = NumberType::Decimal;
    }

    impl SqlValue<Price> for Price {
        fn to_value(&self) -> Value {
            self.0.to_value()
        }
    }

    impl FromValue for Price {
        const KIND: ValueKind = ValueKind::Decimal;

        const SQL_TYPE: &'static str = Decimal::SQL_TYPE;

        fn from_value(value: Value) -> Result<Self, Value> {
            Decimal::from_value(value).map(Price)
        }
    }

    #[derive(Entity, Debug)]
    #[entity(table = "products")]
    struct Item {
        #[entity(key)]
        product_id: i64,
        price: Price,
    }

    assert_eq!(
        TableSchema::of::<Item>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "products" ("product_id" INTEGER NOT NULL CONSTRAINT "PK_products" PRIMARY KEY AUTOINCREMENT, "price" TEXT NOT NULL)"#
    );
    let connection = shop("TEXT");
    let limit = Price(Decimal::from(10));
    let items = query!(Item::query().where_(|i| i.price >= limit).order_by(|i| i.price)).to_list_on(&connection).unwrap();
    assert_eq!(items.iter().map(|item| item.product_id).collect::<Vec<_>>(), [2, 3]);
    assert_eq!(items[1].price, Price(Decimal::from(100)));
    let doubled = query!(Item::query().where_(|i| i.product_id == 3).select(|i| i.price + i.price - limit)).to_list_on(&connection).unwrap();
    assert_eq!(doubled, [Price(Decimal::from(190))]);
}

// Times with an offset

/// 8:00 UTC in one offset, 9:00 UTC in another, and 8:00 UTC again.
const MOMENTS: &str = "
    INSERT INTO events (id, name, at, day, time, stamp, local, guid) VALUES
        (1, 'early', '', '', '', '', '2024-03-01 10:00:00+02:00', ''),
        (2, 'late', '', '', '', '', '2024-03-01 09:00:00+00:00', ''),
        (3, 'early too', '', '', '', '', '2024-03-01 03:00:00-05:00', '');
";

#[test]
fn times_with_an_offset_compare_as_moments() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch(MOMENTS).unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    assert_eq!(query!(events.order_by(|e| e.local).then_by(|e| e.id).select(|e| e.id)).to_list().unwrap(), [1, 3, 2]);
    let eight = at(8, 0, 0, 0).assume_utc();
    assert_eq!(query!(events.where_(|e| e.local == eight).order_by(|e| e.id).select(|e| e.id)).to_list().unwrap(), [1, 3]);
    assert_eq!(query!(events.where_(|e| e.local > eight).select(|e| e.id)).to_list().unwrap(), [2]);
    assert_eq!(query!(events.where_(|e| [eight].contains(&e.local))).count().execute().unwrap(), 2);
    assert_eq!(query!(events.max(|e| e.local)).execute().unwrap(), Some(at(9, 0, 0, 0).assume_utc()));
    assert_eq!(query!(events.min_by(|e| e.local).source()).total_changes(), 3, "the query is bound to the connection");
    let groups = query!(events.group_by(|e| e.local).order_by_descending(|g| g.key()).select(|g| (g.key(), g.count()))).to_list().unwrap();
    assert_eq!(groups.iter().map(|(_, count)| *count).collect::<Vec<_>>(), [1, 2]);
}

#[test]
fn times_of_subqueries_compare_as_moments() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch(MOMENTS).unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let ids = |query: Table<Event, &rusqlite::Connection>| query!(query.order_by(|e| e.id).select(|e| e.id)).to_list().unwrap();
    let eight = at(8, 0, 0, 0).assume_utc();
    assert_eq!(ids(query!(events.where_(|e| events.where_(|o| o.local == e.local && o.id != e.id).any()))), [1, 3]);
    assert_eq!(ids(query!(events.where_(|e| events.where_(|o| o.id != e.id).min(|o| o.local) == Some(e.local)))), [1, 3]);
    // Only the column of the outer query tells that the text is a time.
    assert_eq!(ids(query!(events.where_(|e| events.where_(|o| o.id == e.id && e.local == eight).any()))), [1, 3]);
    // So does either side of `contains` alone, also of a union, of a page of it, and of SQL by hand.
    let third = query!(events.where_(|e| e.id == 3).select(|e| e.local));
    assert_eq!(ids(query!(events.where_(|e| third.contains(&e.local)))), [1, 3]);
    assert_eq!(ids(query!(events.where_(|e| events.where_(|o| o.id == 1).select(|_| eight).contains(&e.local)))), [1, 3]);
    assert!(third.contains(&eight).execute().unwrap());
    let either = third.union(query!(events.where_(|e| e.id == 2).select(|e| e.local)));
    assert!(either.contains(&eight).execute().unwrap());
    let earliest = query!(either.order_by(|e| e.local).take(1).where_(|e| e.local <= eight));
    assert!(earliest.contains(&eight).execute().unwrap());
    let by_hand = sql!("SELECT local FROM events WHERE id = 3").query::<OffsetDateTime>();
    assert_eq!(ids(query!(events.where_(|e| by_hand.contains(&eight) && e.id > 1))), [2, 3]);
}

#[tokio::test]
async fn times_with_an_offset_compare_as_moments_async() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    conn.lock().await.unwrap().execute(MOMENTS).await.unwrap();
    let events: Table<Event, SharedConnection<SqliteConnection>> = Table::from_source(conn);
    let eight = at(8, 0, 0, 0).assume_utc();
    assert_eq!(query!(events.where_(|e| e.local <= eight).order_by_descending(|e| e.local).select(|e| e.name)).to_list_async().await.unwrap().len(), 2);
    assert_eq!(query!(events.order_by_descending(|e| e.local).select(|e| e.id)).first_async().await.unwrap(), 2);
}

// Parts of dates and times

fn events_at(times: &[PlainDateTime]) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    for (id, when) in (1..).zip(times) {
        let values = [text(*when), text(when.date()), text(when.time()), text(when.as_utc()), text(when.assume_offset(offset!(+2)))];
        connection
            .execute("INSERT INTO events VALUES (?1, 'event ' || ?1, ?2, ?3, ?4, ?5, ?6, '', NULL)", rusqlite::params![id, values[0], values[1], values[2], values[3], values[4]])
            .unwrap();
    }
    connection
}

/// Each part is what the method of the value in Rust returns, for every type, at the ends of a day, a year and the
/// range of a .NET `DateTime`, and at many times in between.
#[test]
fn parts_are_what_the_methods_of_the_values_return() {
    let ends = [
        datetime!(0001-01-01 0:00),
        datetime!(9999-12-31 23:59:59.999_999_9),
        datetime!(2024-02-29 23:59:59.999_999_9),
        datetime!(2023-12-31 23:59:59.999_5),
        datetime!(2024-12-31 0:00:00.000_000_1),
        datetime!(1900-02-28 12:30:05.123_6),
        datetime!(1969-12-31 23:00),
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |end: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % end
    };
    let first = Date::from_calendar_date(1, Month::January, 1).unwrap();
    let days = (Date::from_calendar_date(9999, Month::December, 31).unwrap() - first).whole_days() as u64;
    let random = (0..500).map(|_| {
        let time = Time::from_hms_nano(below(24) as u8, below(60) as u8, below(60) as u8, below(10_000_000) as u32 * 100).unwrap();
        PlainDateTime::new(first + time::Duration::days(below(days) as i64), time)
    });
    let times: Vec<PlainDateTime> = ends.into_iter().chain(random).collect();
    let connection = events_at(&times);
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let events = query!(events.order_by(|e| e.id));

    macro_rules! check {
        ($($field:ident: $($part:ident)+;)+) => {
            $($(
                let read = query!(events.select(|e| e.$field.$part())).to_list().unwrap();
                let expected: Vec<_> = times.iter().map(|when| event("", *when).$field.$part()).collect();
                assert!(read == expected, "{}.{}", stringify!($field), stringify!($part));
            )+)+
        };
    }

    check! {
        at: year month day ordinal weekday hour minute second millisecond microsecond nanosecond date time;
        stamp: year month day ordinal weekday hour minute second millisecond microsecond nanosecond date time;
        local: year month day ordinal weekday hour minute second millisecond microsecond nanosecond date time;
        day: year month day ordinal weekday;
        time: hour minute second millisecond microsecond nanosecond;
    }
    // They compare with the values in the database too.
    assert_eq!(query!(events.where_(|e| e.at.date() == e.day && e.at.time() == e.time && e.local.date() == e.day && e.local.time() == e.time)).count().execute().unwrap(), times.len());
}

#[test]
fn parts_filter_group_and_sort() {
    let times = [datetime!(2023-05-07 8:00), datetime!(2024-03-03 9:15:30), datetime!(2024-03-09 0:00), datetime!(2024-12-24 18:00)];
    let connection = events_at(&times);
    connection.execute_batch("UPDATE events SET ended = '2025-06-01 12:00:00' WHERE id = 2; UPDATE events SET ended = '2024-01-01 00:00:00' WHERE id = 3").unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let ids = |query: Table<Event, &rusqlite::Connection>| query!(query.order_by(|e| e.id).select(|e| e.id)).to_list().unwrap();
    let now = datetime!(2024-06-15 10:00);
    assert_eq!(ids(query!(events.where_(|e| e.at.year() == now.year()))), [2, 3, 4], "that of a value is taken in Rust");
    assert_eq!(ids(query!(events.where_(|e| e.at.month() == Month::March && e.at.day() < 9))), [2]);
    assert_eq!(ids(query!(events.where_(|e| [Month::May, Month::December].contains(&e.at.month())))), [1, 4]);
    assert_eq!(ids(query!(events.where_(|e| e.at.weekday() == Weekday::Sunday))), [1, 2]);
    assert_eq!(ids(query!(events.where_(|e| e.at.date() == now.date() || e.at.date() == date!(2024-03-09)))), [3]);
    assert_eq!(ids(query!(events.where_(|e| e.at.time() >= time!(9:15:30)))), [2, 4]);
    assert_eq!(ids(query!(events.where_(|e| e.at.date().year() == 2023 || e.at.time().hour() == 18))), [1, 4]);
    // A month is a number for a calculation.
    let quarters = query!(events.order_by(|e| e.id).select(|e| ((e.at.month() as i32 + 2) / 3, u8::from(e.at.month())))).to_list().unwrap();
    assert_eq!(quarters, [(2, 5), (1, 3), (1, 3), (4, 12)]);

    let months = query!(events.group_by(|e| (e.at.year(), e.at.month())).order_by(|g| g.key().0).then_by_descending(|g| g.count()).select(|g| (g.key().0, g.key().1, g.count()))).to_list().unwrap();
    assert_eq!(months, [(2023, Month::May, 1), (2024, Month::March, 2), (2024, Month::December, 1)]);
    assert_eq!(query!(events.order_by(|e| e.at.month()).then_by_descending(|e| e.at).select(|e| e.id)).to_list().unwrap(), [3, 2, 1, 4]);
    assert_eq!(query!(events.max(|e| e.at.hour())).execute().unwrap(), Some(18));

    // `unwrap` is `.Value`: a missing time has no year, so that is another one than 2025.
    assert_eq!(ids(query!(events.where_(|e| e.ended.unwrap().year() == 2025))), [2]);
    assert_eq!(ids(query!(events.where_(|e| e.ended.unwrap().year() != 2025))), [1, 3, 4]);
    assert_eq!(ids(query!(events.where_(|e| e.ended.is_some() && e.ended.unwrap().year() != 2025))), [3]);
    let years = query!(events.order_by(|e| e.id).select(|e| Some(e.ended.unwrap().year()))).to_list().unwrap();
    assert_eq!(years, [None, Some(2025), Some(2024), None]);
    assert!(query!(events.select(|e| e.ended.unwrap().year())).to_list().is_err(), "the first one has none");
    assert_eq!(ids(query!(events.where_(|e| e.ended.unwrap_or(now).date() == now.date()))), [1, 4]);
    assert_eq!(query!(events.where_(|e| e.id == 1).execute_update(|e| (e.day.set(e.local.date()), e.time.set(e.local.time())))).unwrap(), 1);
}

/// A time with an offset has the parts of its own offset, where SQLite takes the moment in UTC, in every form in which it
/// is read.
#[test]
fn parts_of_a_time_with_an_offset_are_those_of_its_offset() {
    let connection = events_at(&[at(0, 0, 0, 0); 3]);
    connection
        .execute_batch("UPDATE events SET local = '2024-01-01 00:30:00.5+02:00' WHERE id = 1; UPDATE events SET local = '2024-3-1T22:34-0500' WHERE id = 2; UPDATE events SET local = '2024-03-01T10:34Z' WHERE id = 3")
        .unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let parts = query!(events.order_by(|e| e.id).select(|e| (e.local.date(), e.local.time(), e.local.millisecond()))).to_list().unwrap();
    assert_eq!(parts, [(date!(2024-01-01), time!(0:30:00.5), 500), (date!(2024-03-01), time!(22:34), 0), (date!(2024-03-01), time!(10:34), 0)]);
    assert_eq!(query!(events.where_(|e| e.local.year() == 2024 && e.local.hour() == 22).select(|e| e.id)).to_list().unwrap(), [2]);
}

#[tokio::test]
async fn parts_of_dates_async() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let events: Table<Event, SharedConnection<SqliteConnection>> = Table::from_source(conn);
    events.add(&event("late", at(23, 59, 59, 999_999_900)));
    events.source().save_changes_async().await.unwrap();
    let parts = query!(events.where_(|e| e.at.month() == Month::March).select(|e| (e.at.weekday(), e.at.millisecond(), e.local.hour(), e.local.time()))).to_list_async().await.unwrap();
    assert_eq!(parts, [(Weekday::Friday, 999, 23, time!(23:59:59.999_999_9))]);
}

#[test]
fn parts_in_the_sql_of_each_database() {
    let query = query!(Event::query().where_(|e| e.at.year() == 2024 && e.ended.unwrap().month() != Month::March).select(|e| (e.at.weekday(), e.local.day(), e.at.millisecond(), e.local.date(), e.at.time())));
    assert_eq!(
        query.to_sql(&Sqlite).sql,
        r#"SELECT CAST(strftime('%w', "at") AS INTEGER), CAST(strftime('%d', linqrs_local("local")) AS INTEGER), (linqrs_nanosecond("at") / 1000000), date(linqrs_local("local")), linqrs_time("at") FROM "events" WHERE CAST(strftime('%Y', "at") AS INTEGER) = ? AND (CAST(strftime('%m', "ended") AS INTEGER) <> ? OR CAST(strftime('%m', "ended") AS INTEGER) IS NULL)"#
    );
    assert_eq!(query.to_sql(&Sqlite).params, [Value::Int(2024), Value::Int(3)]);
    assert_eq!(
        query.to_sql(&Postgres).sql,
        r#"SELECT CAST(EXTRACT(DOW FROM "at") AS INTEGER), CAST(EXTRACT(DAY FROM "local" AT TIME ZONE 'UTC') AS INTEGER), (CAST(EXTRACT(MICROSECONDS FROM "at") AS INTEGER) % 1000000 / 1000), CAST("local" AT TIME ZONE 'UTC' AS DATE), CAST("at" AS TIME) FROM "events" WHERE CAST(EXTRACT(YEAR FROM "at") AS INTEGER) = $1 AND (CAST(EXTRACT(MONTH FROM "ended") AS INTEGER) <> $2 OR CAST(EXTRACT(MONTH FROM "ended") AS INTEGER) IS NULL)"#
    );
    assert_eq!(
        query.to_sql(&MySql).sql,
        "SELECT (DAYOFWEEK(`at`) - 1), DAYOFMONTH(`local`), (MICROSECOND(`at`) DIV 1000), DATE(`local`), TIME(`at`) FROM `events` WHERE YEAR(`at`) = ? AND (MONTH(`ended`) <> ? OR MONTH(`ended`) IS NULL)"
    );
}

/// Text that is no time gives `NULL`, as with the functions of SQLite.
#[test]
fn parts_of_what_is_no_time_are_missing() {
    let connection = events_at(&[at(0, 0, 0, 0)]);
    connection.execute_batch("UPDATE events SET at = 'soon', local = 'later'").unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let parts = query!(events.select(|e| (Some(e.at.year()), Some(e.at.time()), Some(e.at.nanosecond()), Some(e.local.day()), Some(e.local.date())))).to_list().unwrap();
    assert_eq!(parts, [(None, None, None, None, None)]);
}

// Calculations with dates and times

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tasks")]
struct Task {
    id: i64,
    started: PlainDateTime,
    ended: Option<PlainDateTime>,
    planned: Duration,
    days: i32,
    due: Date,
}

/// Three tasks: one took two hours, one is not finished, and one took nine days and a bit.
fn tasks() -> Table<Task, SharedConnection<rusqlite::Connection>> {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(TableSchema::of::<Task>().create_sql()).unwrap();
    let tasks: Table<Task, _> = Table::from_source(SharedConnection::new(connection));
    let task = |started: PlainDateTime, ended, planned, days| Task { id: 0, started, ended, planned, days, due: started.date() };
    tasks.add_range(&[
        task(datetime!(2024-01-31 8:00), Some(datetime!(2024-01-31 10:00)), Duration::hours(3), 1),
        task(datetime!(2024-02-10 23:30), None, Duration::days(10), 5),
        task(datetime!(2024-02-29 12:00), Some(datetime!(2024-03-09 12:00:00.000_000_1)), Duration::days(9), 9),
    ]);
    tasks.source().save_changes().unwrap();
    tasks
}

/// `+` and `-` do what they do in Rust, for every type and also for what a time drops of a day, and the months are those
/// of .NET.
#[test]
fn calculations_are_those_of_rust() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut below = |end: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % end
    };
    let mut times = vec![datetime!(0001-01-01 0:00), datetime!(9999-12-31 23:59:59.999_999_9), datetime!(2024-02-29 23:59:59.999_999_9), datetime!(2024-01-31 0:00), datetime!(1969-12-31 23:59:59.5)];
    times.extend((0..200).map(|_| datetime!(1600-01-01 0:00) + Duration::seconds(below(25_000_000_000) as i64) + Duration::nanoseconds(below(10_000_000) as i64 * 100)));
    let mut durations = vec![Duration::ZERO, Duration::nanoseconds(-100), Duration::nanoseconds(100), Duration::days(1), Duration::days(-1), Duration::seconds_f64(-90_061.5)];
    durations.extend((0..12).map(|_| Duration::seconds(below(200_000_000) as i64 - 100_000_000) + Duration::nanoseconds(below(10_000_000) as i64 * 100)));
    let connection = events_at(&times);
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let events = query!(events.order_by(|e| e.id));
    let year = |date: Option<Date>| date.is_some_and(|date| (1..=9999).contains(&date.year()));

    macro_rules! check {
        ($duration:ident: $($field:ident $date:expr;)+) => {
            $(
                let read = query!(events.select(|e| (Some(e.$field + $duration), Some(e.$field - $duration)))).to_list().unwrap();
                for (when, (after, before)) in times.iter().zip(read) {
                    let value = event("", *when).$field;
                    let expected = |sum: Option<_>| sum.filter(|sum| year($date(sum)));
                    assert_eq!((after, before), (expected(value.checked_add($duration)), expected(value.checked_sub($duration))), "{} {when} {}", stringify!($field), $duration);
                }
            )+
        };
    }

    for duration in durations {
        check!(duration: at |sum: &PlainDateTime| Some(sum.date()); stamp |sum: &UtcDateTime| Some(sum.date()); local |sum: &OffsetDateTime| Some(sum.date()); day |sum: &Date| Some(*sum););
        let read = query!(events.select(|e| (e.time + duration, e.time - duration))).to_list().unwrap();
        assert!(times.iter().zip(read).all(|(when, read)| read == (when.time() + duration, when.time() - duration)));
    }
    let other = datetime!(2001-09-09 1:46:40.123_456_7);
    let one = event("", other);
    let read = query!(events.select(|e| (e.at - other, other - e.at, e.stamp - one.stamp, e.local - one.local, e.day - one.day, e.time - one.time, one.time - e.time))).to_list().unwrap();
    for (when, read) in times.iter().zip(&read) {
        let of = event("", *when);
        assert_eq!(*read, (of.at - other, other - of.at, of.stamp - one.stamp, of.local - one.local, of.day - one.day, of.time - one.time, one.time - of.time), "{when}");
    }
    let units = query!(events.select(|e| ((e.at - other).whole_weeks(), (e.at - other).whole_days(), (e.at - other).whole_hours(), (e.at - other).whole_minutes(), (e.at - other).whole_seconds(), (e.at - other).as_seconds_f64()))).to_list().unwrap();
    for (when, units) in times.iter().zip(units) {
        let duration = *when - other;
        assert_eq!((units.0, units.1, units.2, units.3, units.4), (duration.whole_weeks(), duration.whole_days(), duration.whole_hours(), duration.whole_minutes(), duration.whole_seconds()), "{when}");
        assert!((units.5 - duration.as_seconds_f64()).abs() < 1e-4, "{when}");
    }

    // The last day of a month stays in the month, as in .NET.
    for months in [0, 1, -1, 11, 12, -13, 48, 1200, -1200, 200_000] {
        let read = query!(events.select(|e| (Some(functions::add_months(e.at, months)), Some(functions::add_months(e.day, months)), Some(functions::add_months(e.local, months))))).to_list().unwrap();
        for (when, read) in times.iter().zip(read) {
            let count = i64::from(when.year()) * 12 + i64::from(u8::from(when.month())) - 1 + i64::from(months);
            let month = Month::try_from(count.rem_euclid(12) as u8 + 1).unwrap();
            let date = Some(count.div_euclid(12) as i32).filter(|year| (1..=9999).contains(year)).map(|year| (1..=when.day()).rev().find_map(|day| Date::from_calendar_date(year, month, day).ok()).unwrap());
            let expected = date.map(|date| event("", when.replace_date(date)));
            assert_eq!(read, (expected.as_ref().map(|event| event.at), expected.as_ref().map(|event| event.day), expected.map(|event| event.local)), "{when} {months}");
        }
    }
}

#[test]
fn calculations_filter_sort_and_group() {
    let tasks = tasks();
    let ids = |query: Table<Task, SharedConnection<rusqlite::Connection>>| query!(query.order_by(|t| t.id).select(|t| t.id)).to_list().unwrap();
    let now = datetime!(2024-02-15 0:00);
    assert_eq!(ids(query!(tasks.where_(|t| t.started + Duration::days(7) > now))), [2, 3]);
    assert_eq!(ids(query!(tasks.where_(|t| now - t.started > Duration::days(7)))), [1]);
    assert_eq!(ids(query!(tasks.where_(|t| now - Duration::days(7) > t.started))), [1], "a value is calculated in Rust");
    // With the columns of the row.
    assert_eq!(ids(query!(tasks.where_(|t| t.started + t.planned > now))), [2, 3]);
    assert_eq!(ids(query!(tasks.where_(|t| t.started + Duration::days(t.days) + Duration::minutes(30) >= now + Duration::DAY))), [2, 3]);
    assert_eq!(ids(query!(tasks.where_(|t| t.due + Duration::days(t.days * 2) == date!(2024-02-20)))), [2]);
    assert_eq!(ids(query!(tasks.where_(|t| t.ended.unwrap() - t.started > t.planned))), [3]);
    assert_eq!(ids(query!(tasks.where_(|t| t.ended.unwrap() - t.started != Duration::hours(2)))), [2, 3], "one without an end has no such duration");
    assert_eq!(ids(query!(tasks.where_(|t| (t.ended.unwrap_or(now) - t.started).whole_days() == 4))), [2]);
    assert_eq!(ids(query!(tasks.where_(|t| functions::add_months(t.started, 1) < datetime!(2024-03-01 0:00)))), [1]);
    assert_eq!(ids(query!(tasks.where_(|t| functions::add_years(t.due, t.days) == date!(2025-01-31)))), [1]);
    assert_eq!(query!(tasks.select(|t| functions::add_years(t.due, 1))).to_list().unwrap()[2], date!(2025-02-28));

    // Durations sort by their length, and not by their text.
    assert_eq!(query!(tasks.order_by_descending(|t| t.planned).select(|t| t.id)).to_list().unwrap(), [2, 3, 1]);
    assert_eq!(query!(tasks.max(|t| t.planned)).execute().unwrap(), Some(Duration::days(10)));
    assert_eq!(query!(tasks.max(|t| t.ended.unwrap_or(t.started) - t.started)).execute().unwrap(), Some(Duration::days(9) + Duration::nanoseconds(100)));
    assert_eq!(query!(tasks.select(|t| Some(t.ended.unwrap() - t.started))).to_list().unwrap()[..2], [Some(Duration::hours(2)), None]);
    assert_eq!(query!(tasks.sum(|t| t.planned.whole_hours())).execute().unwrap(), 3 + 240 + 216);
    assert_eq!(query!(tasks.average(|t| (t.planned - Duration::hours(1) + Duration::hours(1)).as_seconds_f64())).execute().unwrap(), Some(153.0 * 3600.0));
    let weeks = query!(tasks.group_by(|t| (t.started - datetime!(2024-01-29 0:00)).whole_weeks()).order_by(|g| g.key()).select(|g| (g.key(), g.count()))).to_list().unwrap();
    assert_eq!(weeks, [(0, 1), (1, 1), (4, 1)]);

    assert_eq!(query!(tasks.where_(|t| t.ended == None).execute_update(|t| (t.ended.set(Some(t.started + t.planned)), t.planned.set(t.planned + Duration::DAY)))).unwrap(), 1);
    let second = tasks.find(2).execute().unwrap().unwrap();
    assert_eq!((second.ended, second.planned), (Some(datetime!(2024-02-20 23:30)), Duration::days(11)));
    let source = tasks.source().lock();
    assert_eq!(source.query_row("SELECT group_concat(planned, ' | ') FROM (SELECT planned FROM tasks ORDER BY id)", [], |row| row.get::<_, String>(0)).unwrap(), "03:00:00 | 11.00:00:00 | 9.00:00:00");
}

/// The last time of .NET stands for "never" in many tables. A duration after it is out of range, and `NULL` as on SQLite, so
/// that it does not fail the query.
#[test]
fn a_result_out_of_range_is_missing() {
    let connection = events_at(&[datetime!(9999-12-31 23:59:59.999_999_9), datetime!(0001-01-01 0:00), datetime!(2024-03-01 0:00)]);
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    let now = datetime!(2024-01-01 0:00);
    assert_eq!(query!(events.where_(|e| e.at + Duration::days(7) > now).select(|e| e.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(events.where_(|e| e.at - Duration::days(70) < now).select(|e| e.id)).to_list().unwrap(), [3], "the first day has none before it");
    assert_eq!(query!(events.select(|e| Some(functions::add_months(e.day, 1)))).to_list().unwrap(), [None, Some(date!(0001-02-01)), Some(date!(2024-04-01))]);
}

#[test]
fn durations_have_the_format_of_a_time_span() {
    use linqrs::query::FromValue;

    // As Entity Framework has written them.
    let written = [
        (Duration::minutes(90), "01:30:00"),
        (Duration::ZERO, "00:00:00"),
        (-(Duration::days(1) + Duration::hours(2) + Duration::minutes(3) + Duration::seconds(4) + Duration::milliseconds(500)), "-1.02:03:04.5000000"),
        (Duration::nanoseconds(100), "00:00:00.0000001"),
        (Duration::days(10_675_199), "10675199.00:00:00"),
    ];
    for (duration, form) in written {
        assert_eq!((text(duration).as_str(), Duration::from_value(Value::Text(form.into()))), (form, Ok(duration)));
    }
    assert_eq!(text(Duration::nanoseconds(-99)), "00:00:00", "finer than a tick");
    assert_eq!(Duration::from_value(Value::Text("1.02:03".into())), Ok(Duration::hours(26) + Duration::minutes(3)));
    for wrong in ["", "1", "1:2:3:4", "--01:00:00", "+1.00:00:00", "1.-1:00:00", "24:00:00", "1.5.00:00:00", "99999999999999999999.00:00:00", "x"] {
        assert_eq!(Duration::from_value(Value::Text(wrong.into())), Err(Value::Text(wrong.into())), "{wrong}");
    }
}

#[tokio::test]
async fn calculations_async() {
    let conn = SharedConnection::connect("sqlite::memory:").await.unwrap();
    conn.lock().await.unwrap().execute(SCHEMA).await.unwrap();
    let events: Table<Event, SharedConnection<SqliteConnection>> = Table::from_source(conn);
    events.add(&event("one", at(8, 0, 0, 0)));
    events.source().save_changes_async().await.unwrap();
    let now = at(9, 0, 0, 0);
    let read = query!(events.where_(|e| e.at + Duration::hours(2) > now && now - e.at >= Duration::HOUR).select(|e| (e.local + Duration::DAY, (now - e.at).whole_minutes()))).to_list_async().await.unwrap();
    assert_eq!(read, [(datetime!(2024-03-02 8:00 +2), 60)]);
}

#[test]
fn calculations_in_the_sql_of_each_database() {
    let now = datetime!(2024-02-15 0:00);
    let query = query!(Task::query().where_(|t| t.started + Duration::days(7) > now && now - t.started > t.planned).select(|t| (Duration::hours(t.days), (t.planned + t.planned).whole_days())));
    let sql = query.to_sql(&Sqlite);
    assert_eq!(
        sql.sql,
        r#"SELECT linqrs_duration(("days") * 36000000000), (linqrs_ticks(linqrs_duration(linqrs_ticks("planned") + linqrs_ticks("planned"))) / 864000000000) FROM "tasks" WHERE linqrs_date_add("started", ?) > ? AND linqrs_date_diff(?, "started") > "planned" COLLATE linqrs_duration"#
    );
    assert_eq!(sql.params[0], Value::Text("7.00:00:00".into()));
    assert_eq!(
        query.to_sql(&Postgres).sql,
        r#"SELECT (CAST("days" AS DOUBLE PRECISION) * INTERVAL '3600000000 microseconds'), CAST(TRUNC(EXTRACT(EPOCH FROM ("planned" + "planned")) * 1000000 / 86400000000) AS BIGINT) FROM "tasks" WHERE ("started" + CAST($1 AS INTERVAL)) > $2 AND (CAST($3 AS TIMESTAMP) - "started") > "planned""#
    );
    // A duration is a number of microseconds there, unless it is a column.
    let sql = query.to_sql(&MySql);
    assert_eq!(
        sql.sql,
        "SELECT ((`days`) * 3600000000), (((TIMESTAMPDIFF(MICROSECOND, '2000-01-01', TIMESTAMP('2000-01-01', `planned`)) + TIMESTAMPDIFF(MICROSECOND, '2000-01-01', TIMESTAMP('2000-01-01', `planned`)))) DIV 86400000000) FROM `tasks` \
         WHERE DATE_ADD(`started`, INTERVAL ? MICROSECOND) > ? AND TIMESTAMPDIFF(MICROSECOND, `started`, CAST(? AS DATETIME(6))) > TIMESTAMPDIFF(MICROSECOND, '2000-01-01', TIMESTAMP('2000-01-01', `planned`))"
    );
    assert_eq!(sql.params[0], Value::Int(604_800_000_000));
}

/// The type of a literal comes from the column beside it, on either side.
#[test]
fn literals_have_the_type_of_the_column_beside_them() {
    let tasks = tasks();
    let numbers = query!(tasks.where_(|t| t.id == 2).select(|t| (10 - t.days, t.days - 10, 1 + t.days, (if t.id == 1 { 1 } else { 2 }) + t.days, (if t.id == 1 { 1 } else { 2 }) - t.days, t.days + (if t.id == 1 { 1 } else { 2 }), -(1 - t.days)))).to_list().unwrap();
    assert_eq!(numbers, [(5, -5, 6, 7, -3, 7, 4)]);
}

/// Columns of a month and a weekday are the numbers of .NET.
#[test]
fn months_and_weekdays_are_columns() {
    use linqrs::query::FromValue;

    assert_eq!((Month::January.to_value(), Weekday::Sunday.to_value(), Weekday::Saturday.to_value()), (Value::Int(1), Value::Int(0), Value::Int(6)));
    for number in 0..7 {
        assert_eq!(Weekday::from_value(Value::Int(number)).unwrap().to_value(), Value::Int(number));
    }
    assert_eq!((Weekday::from_value(Value::Int(7)), Month::from_value(Value::Int(0)), Month::from_value(Value::Int(12))), (Err(Value::Int(7)), Err(Value::Int(0)), Ok(Month::December)));
}

#[test]
fn offsets_are_read_in_every_form_and_written_in_one() {
    use linqrs::query::FromValue;

    let read = |text: &str| OffsetDateTime::from_value(Value::Text(text.into()));
    let moment = at(12, 34, 0, 0).assume_offset(offset!(+2));
    for written in ["2024-03-01 12:34:00+02:00", "2024-03-01T12:34:00.000+0200", "2024-03-01 12:34:00 +02:00", "2024-3-1 12:34+02:00", " 2024-03-01T10:34Z "] {
        assert_eq!(read(written), Ok(moment), "{written}");
    }
    assert_eq!(read("2024-03-01 12:34:00-02:00").unwrap().offset(), offset!(-2), "the offset is kept, not only the moment");
    // One without an offset is in UTC, as in Entity Framework 10.
    assert_eq!(read("2024-03-01 10:34:00"), Ok(moment));
    for wrong in ["2024-03-01", "2024-03-01+02:00", "2024-03-01 12:34:00+2", "2024-02-30 12:34:00+02:00", "24-03-01 12:34:00+02:00"] {
        assert_eq!(read(wrong), Err(Value::Text(wrong.into())));
    }
    // An offset of less than an hour has its sign too, and one with seconds, which .NET does not
    // have, is stored as the same moment in an offset of whole minutes.
    assert_eq!(text(at(8, 0, 0, 0).assume_offset(offset!(-0:30))), "2024-03-01 08:00:00-00:30");
    let odd = at(8, 0, 0, 0).assume_offset(offset!(-0:30:20));
    assert_eq!(text(odd), "2024-03-01 08:00:20-00:30");
    assert_eq!(OffsetDateTime::from_value(odd.to_value()), Ok(odd));
}

#[test]
fn the_first_and_the_last_time_of_dotnet_round_trip() {
    use linqrs::query::FromValue;

    let last = datetime!(9999-12-31 23:59:59.9999999);
    assert_eq!(text(last), "9999-12-31 23:59:59.9999999");
    assert_eq!(PlainDateTime::from_value(last.to_value()), Ok(last));
    assert_eq!(text(datetime!(0001-01-01 0:00)), "0001-01-01 00:00:00");
    assert_eq!(text(date!(-0044-03-15)), "-0044-03-15");
    assert_eq!(Date::from_value(date!(-0044-03-15).to_value()), Ok(date!(-0044-03-15)));
    // Its time in UTC is in a year that neither .NET nor `time` has.
    let late = Value::Text("9999-12-31 23:59:59-05:00".into());
    assert_eq!(UtcDateTime::from_value(late.clone()), Err(late));

    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(SCHEMA).unwrap();
    connection.execute_batch(MOMENTS).unwrap();
    connection.execute_batch("UPDATE events SET local = '9999-12-31 23:59:59-05:00' WHERE id = 1; UPDATE events SET local = '0001-01-01 00:00:00+05:00' WHERE id = 2").unwrap();
    let events: Table<Event, &rusqlite::Connection> = Table::from_source(&connection);
    assert_eq!(query!(events.order_by(|e| e.local).select(|e| e.id)).to_list().unwrap(), [2, 3, 1]);
}

#[test]
fn a_leap_second_is_not_read() {
    use linqrs::query::FromValue;

    // The types of `time` have none.
    let leap = Value::Text("23:59:60".into());
    assert_eq!(Time::from_value(leap.clone()), Err(leap));
    assert!(PlainDateTime::from_value(Value::Text("2016-12-31 23:59:60".into())).is_err());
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
