use linqrs::query::{DataSource, DbContext, Entity, Json, Table};
use rust_decimal::Decimal;
use time::{Date, Duration, PlainDateTime, Time, UtcDateTime};
use uuid::Uuid;

#[derive(DbContext)]
pub struct ShopDb<S: DataSource> {
    pub customer: Table<Customer, S>,
    pub order_count: Table<OrderCount, S>,
    pub order_note: Table<OrderNote, S>,
    pub order: Table<Order, S>,
    pub product: Table<Product, S>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "Customers")]
pub struct Customer {
    #[entity(column = "Id")]
    pub id: i64,
    #[entity(column = "FullName", unique, sql_type = "character varying(100)")]
    pub full_name: String,
    #[entity(column = "CreatedAt", default_sql = "now()", sentinel = UtcDateTime::MIN)]
    pub created_at: UtcDateTime,
    #[entity(column = "IsActive", default = true)]
    pub is_active: bool,
    #[entity(column = "Mood", sql_type = "mood", default = "good")]
    pub mood: String,
    pub orders: Vec<Order>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(view = "order_counts")]
pub struct OrderCount {
    pub customer_id: Option<i64>,
    pub orders: Option<i64>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "order_notes", foreign_key(order_id, references = Order, on_delete = Restrict, name = "to_order"))]
pub struct OrderNote {
    #[entity(key)]
    pub order_id: i32,
    #[entity(key)]
    pub line: i32,
    pub note: Option<String>,
    pub order: Option<Order>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "orders")]
pub struct Order {
    pub id: i32,
    #[entity(foreign_key = Customer)]
    pub customer_id: i64,
    #[entity(foreign_key = Product, on_delete = SetNull)]
    pub product_code: Option<Uuid>,
    pub r#type: Option<String>,
    #[entity(default = 7)]
    pub number: i32,
    pub customer: Option<Customer>,
    pub order_notes: Vec<OrderNote>,
}

// Left out: the index `by_tags`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "products", index(descending(price), name, name = "by_price", filter = "price > (1)::numeric"), check("CK_price", "price >= (0)::numeric"))]
pub struct Product {
    // The default of the database is gen_random_uuid().
    #[entity(key)]
    pub code: Uuid,
    #[entity(default = "it's")]
    pub name: String,
    #[entity(sql_type = "numeric(10,2)")]
    pub price: Decimal,
    pub weight: Option<f32>,
    #[entity(default = 2.5)]
    pub size: f64,
    pub small: i16,
    pub tags: Option<Json<serde_json::Value>>,
    #[entity(sql_type = "json")]
    pub raw: Option<Json<serde_json::Value>>,
    pub data: Option<Vec<u8>>,
    pub day: Option<Date>,
    pub clock: Time,
    pub made: Option<PlainDateTime>,
    pub length: Option<Duration>,
    #[entity(computed = "price * (2)::numeric", stored)]
    pub doubled: Option<Decimal>,
    pub orders: Vec<Order>,
}
