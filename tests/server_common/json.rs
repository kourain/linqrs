// JSON documents. The file that includes this says what `Conn` and `connect` are.

use std::collections::HashMap;

use linqrs::query;
#[allow(unused_imports)]
use linqrs::query::RawSql;
use linqrs::query::{DbContext, Entity, Json, SharedConnection, Table, functions};
use serde::{Deserialize, Serialize};

type Shared = SharedConnection<Conn>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Details {
    views: Option<i64>,
    rating: f64,
    is_open: bool,
    author: Author,
    notes: HashMap<String, i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Author {
    name: String,
    langs: Vec<String>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "pages")]
struct Page {
    id: i64,
    tags: Json<Vec<String>>,
    numbers: Json<Vec<i32>>,
    details: Json<Details>,
    extra: Option<Json<serde_json::Value>>,
}

#[derive(DbContext)]
struct Db {
    page: Table<Page, Shared>,
}

fn page(number: i64) -> Page {
    let tags = [&["rust", "it's \"ok\" \\ é"][..], &["db"], &[], &["Rust", "db", "rust"]][number as usize % 4];
    Page {
        id: 0,
        tags: Json(tags.iter().map(|tag| tag.to_string()).collect()),
        numbers: Json((0..number as i32).collect()),
        details: Json(Details {
            views: (number % 3 != 0).then_some(number * 10_000_000_000),
            rating: number as f64 / 4.0,
            is_open: number % 2 == 0,
            author: Author { name: ["Ann", "null", "Zoë's"][number as usize % 3].into(), langs: vec!["vi".into(); number as usize] },
            notes: (0..5).map(|note| (format!("note {note}"), note)).collect(),
        }),
        extra: (number % 2 == 0).then(|| Json(serde_json::json!({"a": [1, null], "b": number}))),
    }
}

#[tokio::test]
async fn documents_are_columns() {
    let Some(conn) = connect("json").await else {
        return;
    };
    let db = Db::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    let mut pages: Vec<Page> = (0..8).map(page).collect();
    let added: Vec<_> = pages.iter().map(|page| db.page.add(page)).collect();
    db.save_changes_async().await.unwrap();
    added.iter().zip(&mut pages).for_each(|(added, page)| assert!(added.assign_key(page)));
    // The same document is no change, whatever the order of its map is.
    pages[1].details.notes = pages[1].details.notes.clone().into_iter().collect();
    db.page.update_range(&pages);
    assert_eq!(db.save_changes_async().await.unwrap(), 0);
    db.source().discard_changes();
    assert_eq!(query!(db.page.order_by(|p| p.id)).to_list_async().await.unwrap(), pages);

    macro_rules! finds {
        ($(|$p:ident| $sql:expr => $rust:expr;)+) => { $({
            let found = query!(db.page.where_(|$p| $sql).order_by(|p| p.id).select(|p| p.id)).to_list_async().await.unwrap();
            assert_eq!(found, pages.iter().filter(|$p| $rust).map(|page| page.id).collect::<Vec<_>>(), "{}", stringify!($sql));
        })+ };
    }
    let (wanted, list) = ("it's \"ok\" \\ é".to_owned(), Json(vec!["db".to_owned()]));
    finds! {
        |p| p.tags.contains("rust") => p.tags.iter().any(|tag| tag == "rust");
        |p| p.tags.contains(&wanted) => p.tags.contains(&wanted);
        |p| !p.tags.contains("db") => !p.tags.iter().any(|tag| tag == "db");
        |p| p.numbers.contains(3) => p.numbers.contains(&3);
        |p| p.tags.len() > 1 => p.tags.len() > 1;
        |p| p.tags.is_empty() => p.tags.is_empty();
        |p| p.tags == list => p.tags == list;
        |p| p.extra.is_none() => p.extra.is_none();
        |p| functions::json_value::<i64, _>(p.details, "$.views") > Some(20_000_000_000) => p.details.views > Some(20_000_000_000);
        |p| functions::json_value::<i64, _>(p.details, "$.views").is_none() => p.details.views.is_none();
        |p| functions::json_value::<i64, _>(p.details, "$.views") != Some(20_000_000_000) => p.details.views != Some(20_000_000_000);
        |p| functions::json_value::<String, _>(p.details, "$.author.name") == Some("null") => p.details.author.name == "null";
        |p| functions::json_value::<String, _>(p.details, "$.author.langs[1]") == Some("vi") => p.details.author.langs.len() > 1;
        |p| functions::json_value::<bool, _>(p.details, "$.is_open") == Some(true) => p.details.is_open;
        |p| functions::json_value::<f64, _>(p.details, "$.rating").unwrap_or(0.0) >= 1.0 => p.details.rating >= 1.0;
        |p| functions::json_value::<i64, _>(p.details, "$.nothing.there").is_some() => p.id < 0;
    }
    let read = query!(db.page.order_by(|p| p.id).select(|p| (functions::json_value::<String, _>(p.details, "$.author.name"), functions::json_value::<f64, _>(p.details, "$.rating"), functions::json_value::<bool, _>(p.details, "$.is_open"), functions::json_value::<Json<Author>, _>(p.details, "$.author"), p.numbers.len())))
        .to_list_async()
        .await
        .unwrap();
    for ((name, rating, is_open, author, count), page) in read.into_iter().zip(&pages) {
        let details = &page.details;
        assert_eq!((name.as_deref(), rating, is_open, author, count), (Some(details.author.name.as_str()), Some(details.rating), Some(details.is_open), Some(Json(details.author.clone())), page.numbers.len()));
    }

    let mut one = db.page.find_async(pages[1].id).await.unwrap().unwrap();
    one.tags.push("new".into());
    one.details.author.name = "Bob".into();
    one.extra = None;
    db.page.update(&one);
    assert_eq!(db.save_changes_async().await.unwrap(), 1);
    assert_eq!(db.page.as_no_tracking().find_async(one.id).await.unwrap(), Some(one));
    let none: Json<Vec<String>> = Json(Vec::new());
    assert_eq!(query!(db.page.where_(|p| p.tags.contains("rust")).execute_update_async(|p| p.tags.set(none))).await.unwrap(), 4);
    assert_eq!(query!(db.page.where_(|p| p.tags.is_empty()).count()).execute_async().await.unwrap(), 6);
}
