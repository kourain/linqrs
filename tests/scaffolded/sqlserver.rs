use linqrs::query::{DataSource, DbContext, Entity, Table};
use rust_decimal::Decimal;
use time::{Date, OffsetDateTime, PlainDateTime, Time};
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

// Left out: the column `Version`, a `rowversion` that only the database writes.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "Customers")]
pub struct Customer {
    #[entity(column = "Id")]
    pub id: i64,
    #[entity(column = "FullName", unique, sql_type = "nvarchar(100)")]
    pub full_name: String,
    #[entity(column = "Code", unique)]
    pub code: Option<String>,
    #[entity(column = "CreatedAt", default_sql = "getutcdate()", sentinel = PlainDateTime::MIN)]
    pub created_at: PlainDateTime,
    #[entity(column = "IsActive", default = true)]
    pub is_active: bool,
    #[entity(column = "Mood", sql_type = "nchar(10)", default = "good")]
    pub mood: String,
    pub orders: Vec<Order>,
    pub reviews: Vec<Review>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(view = "order_counts")]
pub struct OrderCount {
    pub customer_id: i64,
    pub orders: Option<i32>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "order_notes", foreign_key(order_id, references = Order, on_delete = NoAction, name = "to_order"))]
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
    pub product_id: Option<i32>,
    #[entity(index)]
    pub r#type: Option<String>,
    #[entity(default = 7)]
    pub number: i32,
    pub customer: Option<Customer>,
    pub product: Option<Product>,
    pub order_notes: Vec<OrderNote>,
}

// Left out: the index `with_more`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "products", index(descending(price), small, name = "by_price", filter = "[small]>(1)"), check("CK_price", "[price]>=(0)"))]
pub struct Product {
    pub id: i32,
    #[entity(default = "it's")]
    pub name: String,
    #[entity(default_sql = "1.5")]
    pub price: Decimal,
    #[entity(sql_type = "money")]
    pub cost: Option<Decimal>,
    pub weight: Option<f32>,
    #[entity(default = 2.5)]
    pub size: f64,
    pub small: i16,
    #[entity(sql_type = "tinyint")]
    pub byte: u8,
    #[entity(default_sql = "newid()")]
    pub guid: Uuid,
    pub data: Option<Vec<u8>>,
    pub day: Option<Date>,
    pub clock: Time,
    #[entity(sql_type = "datetimeoffset(3)")]
    pub seen: Option<OffsetDateTime>,
    #[entity(sql_type = "datetime")]
    pub old: Option<PlainDateTime>,
    #[entity(sql_type = "decimal(20,2)", computed = "[price]*(2)", stored)]
    pub doubled: Option<Decimal>,
    #[entity(computed = "[name]+N'!'")]
    pub loud: String,
    pub orders: Vec<Order>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "reviews")]
pub struct Review {
    pub id: i64,
    #[entity(foreign_key = Customer, principal_key = full_name, sql_type = "nvarchar(100)")]
    pub customer_full_name: String,
    pub customer: Option<Customer>,
}
