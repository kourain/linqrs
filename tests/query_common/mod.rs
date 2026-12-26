#![allow(dead_code)]

use linqrs::query::Entity;

#[derive(Entity, Debug, PartialEq)]
#[entity(table = "users")]
pub struct User {
    pub id: i64,
    pub name: String,
    pub age: i32,
    pub email: Option<String>,
}

#[derive(Entity, Debug)]
pub struct OrderLine {
    #[entity(column = "order_id")]
    pub order: i64,
    pub quantity: i32,
}

#[derive(Entity, Debug, PartialEq)]
#[entity(table = "orders")]
pub struct Order {
    pub id: i64,
    pub user_id: i64,
    pub total: f64,
}
