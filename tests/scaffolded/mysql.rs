use linqrs::query::{DataSource, DbContext, Entity, Json, Table};
use rust_decimal::Decimal;
use time::{Date, PlainDateTime, Time, UtcDateTime};
use uuid::Uuid;

#[derive(DbContext)]
pub struct ShopDb<S: DataSource> {
    pub customer: Table<Customer, S>,
    pub order_count: Table<OrderCount, S>,
    pub order_note: Table<OrderNote, S>,
    pub order: Table<Order, S>,
    pub product: Table<Product, S>,
    pub review: Table<Review, S>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "customers")]
pub struct Customer {
    pub id: i64,
    #[entity(unique, sql_type = "varchar(100)")]
    pub full_name: String,
    pub code: Uuid,
    #[entity(default_sql = "now(6)", sentinel = PlainDateTime::MIN)]
    pub created_at: PlainDateTime,
    #[entity(default = true)]
    pub is_active: bool,
    #[entity(sql_type = "enum('good','bad')", default = "good")]
    pub mood: String,
    pub orders: Vec<Order>,
    pub reviews: Vec<Review>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(view = "order_counts")]
pub struct OrderCount {
    pub customer_id: i64,
    pub orders: i64,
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
    #[entity(foreign_key = Product, on_delete = SetNull, sql_type = "int unsigned")]
    pub product_id: Option<u32>,
    #[entity(index)]
    pub r#type: Option<String>,
    #[entity(default = 7)]
    pub number: i32,
    pub customer: Option<Customer>,
    pub product: Option<Product>,
    pub order_notes: Vec<OrderNote>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "products", index(descending(price), small, name = "by_price"), check("CK_price", "`price` >= 0"))]
pub struct Product {
    #[entity(sql_type = "int unsigned")]
    pub id: u32,
    #[entity(default = "it's")]
    pub name: String,
    #[entity(sql_type = "decimal(10,2)", default_sql = "1.50")]
    pub price: Decimal,
    #[entity(sql_type = "bigint unsigned")]
    pub big: Option<u64>,
    pub weight: Option<f32>,
    #[entity(default = 2.5)]
    pub size: f64,
    pub small: i16,
    pub tags: Option<Json<serde_json::Value>>,
    pub data: Option<Vec<u8>>,
    pub day: Option<Date>,
    pub clock: Time,
    #[entity(sql_type = "timestamp")]
    pub seen: Option<UtcDateTime>,
    #[entity(computed = "`price` * 2", stored)]
    pub doubled: Option<Decimal>,
    #[entity(sql_type = "varchar(300)", computed = "concat(_utf8mb4'it\\'s ',`small`)")]
    pub loud: Option<String>,
    pub orders: Vec<Order>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "reviews")]
pub struct Review {
    pub id: i64,
    #[entity(foreign_key = Customer, principal_key = full_name, sql_type = "varchar(100)")]
    pub customer_full_name: String,
    pub customer: Option<Customer>,
}
