//! Fields that are structs or enums with columns in the table of their entity, like owned and complex types and
//! table-per-hierarchy inheritance in Entity Framework.
#![cfg(all(feature = "dbctx", feature = "db-sqlite"))]

use linqrs::query;
use linqrs::query::{Change, DataSource, DbContext, DbEnum, Entity, EntityValues, Owned, QueryError, SharedConnection, Sqlite, Table, TableSchema, Value};

type Shared = SharedConnection<rusqlite::Connection>;

#[derive(Owned, Debug, Clone, PartialEq)]
struct Address {
    street: Option<String>,
    #[owned(column = "town")]
    city: String,
    #[owned(owned)]
    place: Place,
}

#[derive(Owned, Debug, Clone, PartialEq)]
struct Place {
    lat: f64,
    lon: f64,
}

#[derive(DbEnum, Debug, Clone, Copy, PartialEq)]
enum Status {
    Open,
    Paid,
    Sent,
}

/// One variant with fields, one with a struct and one without anything.
#[derive(Owned, Debug, Clone, PartialEq)]
enum Payment {
    Card { number: String, holder: Option<String>, year: i32 },
    #[owned(name = "bank")]
    Transfer(Transfer),
    Cash,
}

#[derive(Owned, Debug, Clone, PartialEq)]
struct Transfer {
    iban: String,
    days: i32,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "orders")]
struct Order {
    // The columns of owned fields come last.
    #[entity(owned)]
    ship_to: Address,
    id: i64,
    #[entity(owned, column = "bill")]
    bill_to: Option<Address>,
    status: Status,
    #[entity(owned)]
    payment: Payment,
    #[entity(foreign_key = Shop)]
    shop_id: Option<i64>,
    shop: Option<Shop>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "shops")]
struct Shop {
    id: i64,
    #[entity(owned)]
    address: Address,
    #[entity(owned)]
    last: Option<Payment>,
}

#[derive(DbContext)]
struct Db<S: DataSource> {
    order: Table<Order, S>,
    shop: Table<Shop, S>,
}

fn open() -> Db<Shared> {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db
}

fn address(city: &str) -> Address {
    Address { street: None, city: city.into(), place: Place { lat: 1.5, lon: 2.0 } }
}

fn order(city: &str, payment: Payment) -> Order {
    Order { ship_to: address(city), id: 0, bill_to: None, status: Status::Open, payment, shop_id: None, shop: None }
}

fn card(number: &str, year: i32) -> Payment {
    Payment::Card { number: number.into(), holder: None, year }
}

fn seeded() -> Db<Shared> {
    let db = open();
    db.order.add(&order("Hue", card("1", 2030)));
    db.order.add(&Order { bill_to: Some(address("Vinh")), status: Status::Paid, ..order("Hanoi", Payment::Transfer(Transfer { iban: "DE1".into(), days: 3 })) });
    db.order.add(&Order { shop: Some(Shop { id: 0, address: address("Dalat"), last: Some(Payment::Cash) }), ..order("Hue", Payment::Cash) });
    db.save_changes().unwrap();
    db
}

#[test]
fn the_fields_are_columns_of_the_table() {
    assert_eq!(
        Order::COLUMNS,
        [
            "id", "status", "shop_id", "ship_to_street", "ship_to_town", "ship_to_place_lat", "ship_to_place_lon", "bill_street", "bill_town", "bill_place_lat", "bill_place_lon", "payment", "payment_card_number",
            "payment_card_holder", "payment_card_year", "payment_transfer_iban", "payment_transfer_days"
        ]
    );
    assert!(TableSchema::of::<Order>().create_sql().contains(
        r#""ship_to_street" TEXT, "ship_to_town" TEXT NOT NULL, "ship_to_place_lat" REAL NOT NULL, "ship_to_place_lon" REAL NOT NULL, "bill_street" TEXT, "bill_town" TEXT, "bill_place_lat" REAL, "bill_place_lon" REAL, "payment" TEXT NOT NULL, "payment_card_number" TEXT,"#
    ));
    let values = order("Hue", Payment::Transfer(Transfer { iban: "DE1".into(), days: 3 })).values();
    assert_eq!(values.len(), Order::COLUMNS.len());
    assert_eq!(values[11..], [Value::Text("bank".into()), Value::Null, Value::Null, Value::Null, Value::Text("DE1".into()), Value::Int(3)]);
}

#[test]
fn an_entity_comes_back_as_it_was() {
    let db = seeded();
    let orders = query!(db.order.include(|o| o.shop).order_by(|o| o.id)).to_list().unwrap();
    assert_eq!(orders[0], Order { id: 1, ..order("Hue", card("1", 2030)) });
    assert_eq!((orders[1].bill_to.clone(), orders[1].payment.clone()), (Some(address("Vinh")), Payment::Transfer(Transfer { iban: "DE1".into(), days: 3 })));
    assert_eq!(orders[2].payment, Payment::Cash);
    assert_eq!(orders[2].shop, Some(Shop { id: 1, address: address("Dalat"), last: Some(Payment::Cash) }));
}

#[test]
fn only_the_changed_columns_are_written() {
    let db = seeded();
    let mut first = db.order.find(1).execute().unwrap().unwrap();
    let written = |db: &Db<Shared>| db.source().pending_changes().iter().map(|change| change.to_sql(&Sqlite).sql).collect::<Vec<_>>();
    first.ship_to.place.lat = 9.0;
    first.bill_to = Some(address("Hoi An"));
    db.order.update(&first);
    assert_eq!(written(&db), [r#"UPDATE "orders" SET "ship_to_place_lat" = ?, "bill_town" = ?, "bill_place_lat" = ?, "bill_place_lon" = ? WHERE "id" = ?"#]);
    db.save_changes().unwrap();
    first.payment = Payment::Cash;
    db.order.update(&first);
    assert_eq!(written(&db), [r#"UPDATE "orders" SET "payment" = ?, "payment_card_number" = ?, "payment_card_year" = ? WHERE "id" = ?"#]);
    db.save_changes().unwrap();
    first.bill_to = None;
    db.order.update(&first);
    db.save_changes().unwrap();
    assert_eq!(db.order.as_no_tracking().find(1).execute().unwrap(), Some(first));
}

#[test]
fn closures_reach_the_columns() {
    let db = seeded();
    let query = query!(db.order.where_(|o| o.ship_to.city == "Hue" && o.ship_to.place.lat > 1.0).order_by(|o| o.payment.card.number).select(|o| (o.id, o.ship_to.city)));
    assert_eq!(query.to_sql(&Sqlite).sql, r#"SELECT "id", "ship_to_town" FROM "orders" WHERE "ship_to_town" = ? AND "ship_to_place_lat" > ? ORDER BY "payment_card_number""#);
    assert_eq!(query.to_list().unwrap(), [(3, "Hue".into()), (1, "Hue".into())]);
    // Of an owned value that may be missing.
    assert_eq!(query!(db.order.where_(|o| o.bill_to == None).count()).execute().unwrap(), 2);
    assert_eq!(query!(db.order.where_(|o| o.bill_to != None).select(|o| o.bill_to.city)).to_list().unwrap(), ["Vinh"]);
    assert_eq!(query!(db.order.where_(|o| o.bill_to.city != "Vinh").count()).execute().unwrap(), 2, "a missing one is another one, as in Rust");
    // Through a navigation.
    assert_eq!(query!(db.order.where_(|o| o.shop.address.city == "Dalat").select(|o| o.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(db.order.where_(|o| matches!(o.shop.last, Some(Payment::Cash))).select(|o| o.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(db.order.group_by(|o| o.ship_to.city).order_by(|g| g.key()).select(|g| (g.key(), g.max(|o| Some(o.payment.card.year))))).to_list().unwrap(), [("Hanoi".into(), None), ("Hue".into(), Some(2030))]);

    assert_eq!(query!(db.order.where_(|o| o.id == 1).execute_update(|o| (o.ship_to.city.set("Tam Ky"), o.ship_to.place.lat.set(o.ship_to.place.lat + 1.0)))).unwrap(), 1);
    assert_eq!(query!(db.order.where_(|o| o.id == 1).execute_update(|o, s| { s.set(o.ship_to.street, Some("Main".to_owned())); })).unwrap(), 1);
    let changed = db.order.as_no_tracking().find(1).execute().unwrap().unwrap().ship_to;
    assert_eq!((changed.city.as_str(), changed.place.lat, changed.street.as_deref()), ("Tam Ky", 2.5, Some("Main")));
}

#[test]
fn matches_asks_for_a_variant() {
    let db = seeded();
    macro_rules! ids {
        ($pattern:pat) => {
            query!(db.order.where_(|o| matches!(o.payment, $pattern)).order_by(|o| o.id).select(|o| o.id)).to_list().unwrap()
        };
    }
    assert_eq!(ids!(Payment::Card { .. }), [1]);
    assert_eq!(ids!(Payment::Cash), [3]);
    assert_eq!(ids!(Payment::Transfer(_)), [2]);
    assert_eq!(ids!(Payment::Card { .. } | Payment::Cash), [1, 3]);
    assert_eq!(ids!(Payment::Card { year: 2020..=2029, .. }), [0i64; 0]);
    assert_eq!(ids!(Payment::Card { year: 2030.., holder: None, .. }), [1]);
    assert_eq!(ids!(Payment::Transfer(Transfer { days: 1 | 3, .. })), [2]);
    assert_eq!(query!(db.order.where_(|o| !matches!(o.payment, Payment::Card { .. }) && matches!(o.status, Status::Paid | Status::Sent)).select(|o| o.id)).to_list().unwrap(), [2]);
    assert_eq!(query!(db.order.where_(|o| matches!(o.id, 2..) && matches!(o.shop_id, Some(_))).select(|o| o.id)).to_list().unwrap(), [3]);
    assert_eq!(query!(db.order.where_(|o| matches!(o.ship_to.city, "Hue" | "Hanoi") && matches!(o.shop_id, None)).order_by(|o| o.id).select(|o| o.id)).to_list().unwrap(), [1, 2]);
    assert_eq!(query!(db.order.where_(|o| matches!(o.status, Status::Open if o.id > 1)).select(|o| o.id)).to_list().unwrap(), [3]);
}

#[test]
fn a_variant_that_is_not_known_is_an_error() {
    let db = seeded();
    db.source().lock().execute_batch("UPDATE orders SET payment = 'Shell' WHERE id = 1").unwrap();
    assert!(matches!(db.order.find(1).execute(), Err(QueryError::Conversion { found: Value::Text(found), .. }) if found == "Shell"));
}

#[test]
fn an_insert_writes_all_columns() {
    let sql = Change::insert(&Shop { id: 0, address: address("Hue"), last: None }).to_sql(&Sqlite);
    assert_eq!(
        sql.sql,
        r#"INSERT INTO "shops" ("address_street", "address_town", "address_place_lat", "address_place_lon", "last", "last_card_number", "last_card_holder", "last_card_year", "last_transfer_iban", "last_transfer_days") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING "id""#
    );
    assert_eq!(sql.params[4..], [const { Value::Null }; 6]);
}

#[cfg(feature = "db-sqlite-async")]
#[tokio::test]
async fn owned_async() {
    use linqrs::query::sqlx::SqliteConnection;

    let db: Db<SharedConnection<SqliteConnection>> = Db::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.order.add(&order("Hue", card("7", 2031)));
    db.save_changes_async().await.unwrap();
    let mut found = query!(db.order.where_(|o| matches!(o.payment, Payment::Card { year: 2031, .. }))).single_async().await.unwrap();
    found.payment = Payment::Cash;
    db.order.update(&found);
    db.save_changes_async().await.unwrap();
    assert_eq!(db.order.as_no_tracking().first_async().await.unwrap(), found);
}
