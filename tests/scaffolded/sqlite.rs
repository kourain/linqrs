use linqrs::query::{DataSource, DbContext, Entity, Table};
use rust_decimal::Decimal;
use time::PlainDateTime;

#[derive(DbContext)]
pub struct ShopDb<S: DataSource> {
    pub author: Table<Author, S>,
    pub blog: Table<Blog, S>,
    pub blog_tag: Table<BlogTag, S>,
    pub node: Table<Node, S>,
    pub review: Table<Review, S>,
    pub blog_title: Table<BlogTitle, S>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "Authors")]
pub struct Author {
    #[entity(column = "Id")]
    pub id: i64,
    #[entity(column = "FullName", unique)]
    pub full_name: String,
    #[entity(column = "Balance", sql_type = "DECIMAL(10,2)", default_sql = "0")]
    pub balance: Decimal,
    #[entity(column = "IsActive", sql_type = "BOOLEAN", default = true)]
    pub is_active: bool,
    #[entity(column = "Joined", sql_type = "DATETIME")]
    pub joined: Option<PlainDateTime>,
    pub blogs: Vec<Blog>,
    pub reviews: Vec<Review>,
}

// Left out: the index `odd`.
// Left out: a check without a name, `rating >= 0`.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blogs", index(descending(stars), title, name = "by_stars", filter = "stars > 1"), check("CK_stars", "stars < 100"))]
pub struct Blog {
    pub id: i64,
    #[entity(default = "it's new")]
    pub title: String,
    #[entity(sql_type = "INT", default = 3)]
    pub stars: Option<i64>,
    pub rating: f64,
    #[entity(foreign_key = Author)]
    pub owner_id: i64,
    #[entity(computed = "title || '!'", stored)]
    pub loud: Option<String>,
    pub owner: Option<Author>,
    pub blog_tags: Vec<BlogTag>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "blog_tags")]
pub struct BlogTag {
    #[entity(key, foreign_key = Blog)]
    pub blog_id: i64,
    #[entity(key)]
    pub tag: String,
    pub r#type: Option<Vec<u8>>,
    pub blog: Option<Blog>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "nodes")]
pub struct Node {
    pub id: i64,
    #[entity(foreign_key = Node, on_delete = SetNull)]
    pub parent_id: Option<i64>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "reviews")]
pub struct Review {
    pub id: i64,
    #[entity(foreign_key = Author, principal_key = full_name)]
    pub author_full_name: String,
    pub author: Option<Author>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(view = "blog_titles")]
pub struct BlogTitle {
    pub id: Option<i64>,
    pub title: Option<String>,
}
