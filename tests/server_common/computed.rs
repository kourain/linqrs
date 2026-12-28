// The models with computed columns and checks, whose SQL is that of PostgreSQL and MySQL.

// Defaults, computed columns and checks.
model! {
    fifth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "length(name) > 1"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs")]
    pub struct Blog { id: i64, title: String, #[entity(default = "none")] url: String, #[entity(default = 5)] stars: i32, #[entity(default_sql = "abs(-2)")] rating: f64, #[entity(computed = "title || '!'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, #[entity(default = "empty")] body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, #[entity(computed = "length(body)", stored)] size: Option<i64> }
}

// The same with other ones.
model! {
    sixth { author: Author, blog: Blog, post: Post, }
    #[entity(table = "authors", check("CK_name", "length(name) > 0"))]
    pub struct Author { id: i64, name: String }
    #[entity(table = "blogs", check("CK_stars", "stars < 100"))]
    pub struct Blog { id: i64, title: String, url: Option<String>, #[entity(default = 6)] stars: i32, rating: f64, #[entity(computed = "title || '?'")] loud: String }
    #[entity(table = "posts")]
    pub struct Post { id: i64, body: Option<String>, #[entity(foreign_key = Blog)] blog_id: i64, size: Option<i64>, #[entity(computed = "blog_id * 2")] sum: i64 }
}
