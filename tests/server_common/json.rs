// JSON documents. The file that includes this says what `Conn` and `connect` are.

use std::collections::HashMap;

use linqrs::query;
use linqrs::query::RawSql;
use linqrs::query::{Change, CompiledQuery, DbContext, Entity, EntityValues, Json, JsonType, Param, Queryable, SharedConnection, Table, functions};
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

/// A document whose fields a closure names, as the properties of a complex type with `ToJson()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
#[serde(rename_all = "camelCase")]
struct Shape {
    name: String,
    side_count: i32,
    area: Option<f64>,
    is_round: bool,
    kind: Kind,
    #[serde(rename = "a b-c")]
    odd: Option<Kind>,
    big: i64,
    number: Number,
    owner: Option<Person>,
    corners: Vec<Corner>,
    labels: Vec<String>,
    extra: serde_json::Value,
    #[serde(flatten)]
    place: Place,
    #[serde(skip)]
    #[allow(dead_code)]
    secret: i32,
    next: Option<Box<Shape>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonType)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    VeryPlain,
    #[serde(rename = "it's odd")]
    Odd,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
struct Number(i32);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
struct Person {
    name: String,
    age: Option<i32>,
    r#type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
struct Corner {
    x: f64,
    tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
struct Place {
    city: String,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "shapes")]
struct Drawing {
    id: i64,
    title: String,
    shape: Json<Shape>,
    more: Option<Json<Person>>,
    shapes: Json<Vec<Corner>>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "shape_notes")]
struct ShapeNote {
    id: i64,
    #[entity(foreign_key = Drawing)]
    drawing_id: i64,
    drawing: Option<Drawing>,
}

#[derive(DbContext)]
struct Drawings {
    drawing: Table<Drawing, Shared>,
    note: Table<ShapeNote, Shared>,
}

fn person(number: i32) -> Person {
    Person { name: ["Ann", "Bob \"B\"", "null"][number as usize % 3].into(), age: (number % 2 == 0).then_some(number * 10), r#type: "x".into() }
}

fn shape(number: i32) -> Shape {
    Shape {
        name: format!("shape {number}"),
        side_count: number % 4,
        area: (number % 3 != 0).then_some(f64::from(number) / 4.0),
        is_round: number % 2 == 0,
        kind: if number % 2 == 0 { Kind::VeryPlain } else { Kind::Odd },
        odd: (number % 3 == 0).then_some(Kind::Odd),
        big: i64::from(number) * 10_000_000_000,
        number: Number(number),
        owner: (number % 4 != 0).then(|| person(number)),
        corners: (0..number % 3).map(|x| Corner { x: f64::from(x) + 0.5, tags: vec![format!("t{x}")] }).collect(),
        labels: (0..number % 4).map(|label| format!("l{label}")).collect(),
        extra: serde_json::json!({"n": number}),
        place: Place { city: ["Huế", "Đà Nẵng"][number as usize % 2].into() },
        secret: 0,
        next: (number > 5).then(|| Box::new(shape(number - 6))),
    }
}

fn drawing(number: i32) -> Drawing {
    Drawing {
        id: 0,
        title: format!("drawing {number}"),
        shape: Json(shape(number)),
        more: (number % 3 == 0).then(|| Json(person(number))),
        shapes: Json((0..number % 3).map(|x| Corner { x: f64::from(x), tags: Vec::new() }).collect()),
    }
}

async fn drawings(name: &str) -> Option<(Drawings, Vec<Drawing>)> {
    let db = Drawings::new(connect(name).await?);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    let mut all: Vec<Drawing> = (0..12).map(drawing).collect();
    let added: Vec<_> = all.iter().map(|one| db.drawing.add(one)).collect();
    db.save_changes_async().await.unwrap();
    added.iter().zip(&mut all).for_each(|(added, one)| assert!(added.assign_key(one)));
    db.note.add(&ShapeNote { id: 0, drawing_id: all[2].id, drawing: None });
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    Some((db, all))
}

#[tokio::test]
async fn closures_go_into_documents() {
    let Some((db, all)) = drawings("json_paths").await else {
        return;
    };
    macro_rules! finds {
        ($(|$d:ident| $sql:expr => $rust:expr;)+) => { $({
            let found = query!(db.drawing.where_(|$d| $sql).order_by(|d| d.id).select(|d| d.id)).to_list_async().await.unwrap_or_else(|error| panic!("{}: {error}", stringify!($sql)));
            assert_eq!(found, all.iter().filter(|$d| $rust).map(|one| one.id).collect::<Vec<_>>(), "{}", stringify!($sql));
        })+ };
    }
    let (name, second, ann) = ("shape 3".to_owned(), 1, Json(person(3)));
    let sides = [1, 3];
    finds! {
        |d| d.shape.name == name => d.shape.name == name;
        |d| d.shape.name.starts_with("shape 1") => d.shape.name.starts_with("shape 1");
        |d| d.shape.side_count > 1 && d.shape.is_round => d.shape.side_count > 1 && d.shape.is_round;
        |d| !d.shape.is_round => !d.shape.is_round;
        |d| d.shape.side_count + 1 == 3 => d.shape.side_count + 1 == 3;
        |d| sides.contains(&d.shape.side_count) => sides.contains(&d.shape.side_count);
        |d| d.shape.area >= Some(1.0) => d.shape.area >= Some(1.0);
        |d| d.shape.area.is_none() => d.shape.area.is_none();
        |d| d.shape.area != Some(0.25) => d.shape.area != Some(0.25);
        |d| d.shape.area.unwrap_or(9.0) > 2.0 => d.shape.area.unwrap_or(9.0) > 2.0;
        |d| d.shape.kind == Kind::Odd => d.shape.kind == Kind::Odd;
        |d| matches!(d.shape.kind, Kind::VeryPlain) => matches!(d.shape.kind, Kind::VeryPlain);
        |d| d.shape.odd == Some(Kind::Odd) => d.shape.odd == Some(Kind::Odd);
        |d| matches!(d.shape.odd, Some(Kind::Odd)) => matches!(d.shape.odd, Some(Kind::Odd));
        |d| d.shape.odd == None => d.shape.odd.is_none();
        |d| d.shape.big > 50_000_000_000 => d.shape.big > 50_000_000_000;
        |d| d.shape.number == 7 => d.shape.number.0 == 7;
        |d| d.shape.owner.name == "Ann" => d.shape.owner.as_ref().is_some_and(|owner| owner.name == "Ann");
        |d| d.shape.owner.name == "null" => d.shape.owner.as_ref().is_some_and(|owner| owner.name == "null");
        |d| d.shape.owner.name != "Ann" => d.shape.owner.as_ref().is_none_or(|owner| owner.name != "Ann");
        |d| d.shape.owner.r#type == "x" => d.shape.owner.is_some();
        |d| d.shape.owner == None => d.shape.owner.is_none();
        |d| d.shape.owner == Some(ann.clone()) => d.shape.owner.as_ref() == Some(&ann.0);
        |d| d.shape.owner.age > Some(20) => d.shape.owner.as_ref().and_then(|owner| owner.age) > Some(20);
        |d| d.shape.place.city == "Huế" => d.shape.place.city == "Huế";
        |d| d.shape.next.name == "shape 2" => d.shape.next.as_ref().is_some_and(|next| next.name == "shape 2");
        |d| d.shape.labels.contains("l2") => d.shape.labels.iter().any(|label| label == "l2");
        |d| d.shape.labels.len() == 2 => d.shape.labels.len() == 2;
        |d| d.shape.labels.is_empty() => d.shape.labels.is_empty();
        |d| d.shape.labels[second] == "l1" => d.shape.labels.len() > 1;
        |d| d.shape.corners[1].x > 1.0 => d.shape.corners.len() > 1;
        |d| d.shape.corners[0].tags[0] == "t0" => !d.shape.corners.is_empty();
        |d| d.shapes[1].x == 1.0 => d.shapes.len() > 1;
        |d| d.more.name == "Ann" => d.more.as_ref().is_some_and(|more| more.name == "Ann");
        |d| d.more.age == None => d.more.as_ref().is_none_or(|more| more.age.is_none());
        |d| d.title.contains(&d.shape.name.replace("shape", "drawing")) => d.id > 0;
        // A list is a query of its elements, like a navigation to many entities.
        |d| d.shape.corners.any() => !d.shape.corners.is_empty();
        |d| !d.shape.corners.any() => d.shape.corners.is_empty();
        |d| d.shape.corners.where_(|c| c.x > 1.0).any() => d.shape.corners.iter().any(|c| c.x > 1.0);
        |d| d.shape.corners.all(|c| c.x < 1.0) => d.shape.corners.iter().all(|c| c.x < 1.0);
        |d| d.shape.corners.count() == 2 => d.shape.corners.len() == 2;
        |d| d.shape.corners.where_(|c| c.x < d.shape.area.unwrap_or(0.0)).count() > 0 => d.shape.corners.iter().any(|c| c.x < d.shape.area.unwrap_or(0.0));
        |d| d.shape.corners.max(|c| c.x) == Some(1.5) => d.shape.corners.len() == 2;
        |d| d.shape.corners.sum(|c| c.x) > 1.0 => d.shape.corners.iter().map(|c| c.x).sum::<f64>() > 1.0;
        |d| d.shape.corners.order_by_descending(|c| c.x).select(|c| c.x).first_or_default() == Some(1.5) => d.shape.corners.len() == 2;
        |d| d.shape.corners.order_by(|c| c.x).skip(1).any() => d.shape.corners.len() > 1;
        |d| d.shape.corners.select(|c| c.x).contains(&1.5) => d.shape.corners.len() == 2;
        |d| d.shape.corners.where_(|c| c.tags.where_(|tag| tag == "t1").any()).any() => d.shape.corners.len() == 2;
        |d| d.shape.corners.where_(|c| c.tags.contains("t1")).any() => d.shape.corners.len() == 2;
        |d| d.shape.corners.where_(|c| c.tags[0] == "t1").any() => d.shape.corners.len() == 2;
        |d| d.shape.corners[0].tags.any() => !d.shape.corners.is_empty();
        |d| d.shape.labels.where_(|label| label.starts_with("l") && label != "l0").any() => d.shape.labels.len() > 1;
        |d| d.shape.labels.where_(|label| label == d.shape.labels[0]).any() => !d.shape.labels.is_empty();
        |d| d.shapes.where_(|s| s.x == 1.0).any() => d.shapes.len() == 2;
        |d| d.shapes.where_(|s| s.tags.any()).any() => d.id < 0;
        |d| d.shape.next.labels.any() => d.shape.next.as_ref().is_some_and(|next| !next.labels.is_empty());
        |d| db.note.where_(|n| n.drawing_id == d.id && n.drawing.shape.corners.any()).any() => d.title == "drawing 2";
        |d| d.shape.corners.where_(|c| db.note.where_(|n| n.drawing_id == d.id && c.x > 1.0).any()).any() => d.title == "drawing 2";
    }
    assert_eq!(query!(db.note.where_(|n| n.drawing.shape.corners.where_(|c| c.x > 1.0).any()).select(|n| n.drawing.shape.corners.count())).to_list_async().await.unwrap(), [2]);
    let most = query!(db.drawing.order_by(|d| d.id).select(|d| (d.shape.corners.max(|c| c.x), d.shape.labels.order_by_descending(|l| l).select(|l| l).first_or_default()))).to_list_async().await.unwrap();
    assert_eq!(most, all.iter().map(|d| (d.shape.corners.last().map(|c| c.x), d.shape.labels.last().cloned())).collect::<Vec<_>>());
    let read = query!(db.drawing.order_by_descending(|d| d.shape.side_count).then_by(|d| d.shape.big).select(|d| (d.shape.name, d.shape.area, d.shape.kind, d.shape.owner, d.shape.corners, Some(d.shape.labels[0])))).to_list_async().await.unwrap();
    let mut sorted: Vec<&Drawing> = all.iter().collect();
    sorted.sort_by_key(|one| (-one.shape.side_count, one.shape.big));
    let fields = |one: &&Drawing| (one.shape.name.clone(), one.shape.area, one.shape.kind, one.shape.owner.clone().map(Json), Json(one.shape.corners.clone()), one.shape.labels.first().cloned());

    assert_eq!(read, sorted.iter().map(fields).collect::<Vec<_>>());
    let groups = query!(db.drawing.group_by(|d| d.shape.place.city).select(|g| (g.key(), g.sum(|d| d.shape.side_count)))).to_list_async().await.unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups.iter().map(|(_, sum)| i64::from(*sum)).sum::<i64>(), 18);
    assert_eq!(query!(db.note.where_(|n| n.drawing.shape.name == "shape 2").select(|n| n.drawing.shape.owner.name)).to_list_async().await.unwrap(), ["null"]);
}

#[tokio::test]
async fn an_update_changes_a_part_of_a_document() {
    let Some((db, mut all)) = drawings("json_sets").await else {
        return;
    };
    let new_owner = Json(person(9));
    let changed = query!(db.drawing.where_(|d| d.shape.side_count > 0).execute_update_async(|d| [
        d.shape.side_count.set(d.shape.side_count * 2),
        d.shape.is_round.set(d.shape.side_count > 2),
        d.shape.name.set(d.title + "é'\""),
        d.shape.area.set(None),
        d.shape.kind.set(Kind::Odd),
        d.shape.odd.set(Some(Kind::VeryPlain)),
        d.shape.big.set(5),
        d.shape.number.set(6),
        d.shape.labels[0].set("first"),
        d.shape.corners[0].x.set(2.5),
        d.shape.place.city.set("Vinh"),
        d.title.set("changed"),
    ]))
    .await
    .unwrap();
    assert_eq!(changed, 9);
    for one in all.iter_mut().filter(|one| one.shape.side_count > 0) {
        let shape = &mut one.shape.0;
        shape.is_round = shape.side_count > 2;
        shape.side_count *= 2;
        shape.name = format!("{}é'\"", one.title);
        (shape.area, shape.kind, shape.odd, shape.big, shape.number) = (None, Kind::Odd, Some(Kind::VeryPlain), 5, Number(6));
        shape.labels[0] = "first".into();
        if let Some(corner) = shape.corners.first_mut() {
            corner.x = 2.5;
        }
        shape.place.city = "Vinh".into();
        one.title = "changed".into();
    }

    query!(db.drawing.where_(|d| d.shape.owner != None).execute_update_async(|d, s| {
        s.set(d.shape.owner, Some(new_owner.clone()));
        s.set(d.shape.owner.age, Some(77));
        s.set(d.more.name, d.shape.name);
    }))
    .await
    .unwrap();
    for one in all.iter_mut().filter(|one| one.shape.owner.is_some()) {
        one.shape.owner = Some(Person { age: Some(77), ..person(9) });
        if let Some(more) = &mut one.more {
            more.name = one.shape.name.clone();
        }
    }
    let read = query!(db.drawing.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap();
    assert_eq!(read, all);
}

/// Every two conditions together, and each beside the opposite of another one: MySQL answers some of them wrongly when it
/// changes the order in which it reads the lists.
#[tokio::test]
async fn questions_about_lists_come_together() {
    type Ask = fn(&Queryable<Drawing, Drawing, linqrs::query::Unordered, Shared>, bool) -> Queryable<Drawing, Drawing, linqrs::query::Unordered, Shared>;
    let Some((db, all)) = drawings("json_pairs").await else {
        return;
    };
    macro_rules! questions {
        ($(|$d:ident| $sql:expr => $rust:expr;)+) => { vec![$((
            stringify!($sql),
            (|query, holds| if holds { query!(query.where_(|$d| $sql)) } else { query!(query.where_(|$d| !($sql))) }) as Ask,
            (|$d: &Drawing| $rust) as fn(&Drawing) -> bool,
        )),+] };
    }
    let questions = questions! {
        |d| d.shape.corners.any() => !d.shape.corners.is_empty();
        |d| d.shape.corners.where_(|c| c.x > 1.0).any() => d.shape.corners.len() == 2;
        |d| d.shape.corners.where_(|c| c.tags.any()).any() => !d.shape.corners.is_empty();
        |d| d.shape.labels.where_(|label| label == "l1").any() || d.id == 1 => d.shape.labels.len() > 1 || d.id == 1;
        |d| d.shapes.count() == 1 => d.shapes.len() == 1;
        |d| d.shapes.select(|s| s.x).contains(&1.0) => d.shapes.len() == 2;
        |d| d.shape.labels.contains("l2") => d.shape.labels.len() == 3;
        |d| d.shape.owner.name == "Ann" => d.shape.owner.as_ref().is_some_and(|owner| owner.name == "Ann");
        |d| d.shape.next.corners.all(|c| c.x < 1.0) => d.shape.next.as_ref().is_none_or(|next| next.corners.len() < 2);
    };
    let start = query!(db.drawing.as_no_tracking().where_(|d| d.id > 0));
    for (one, ask_one, is_one) in &questions {
        for (other, ask_other, is_other) in &questions {
            for (first, second) in [(true, true), (true, false), (false, false)] {
                let mut found = ask_other(&ask_one(&start, first), second).to_list_async().await.unwrap();
                found.sort_by_key(|one| one.id);
                let expected: Vec<Drawing> = all.iter().filter(|d| is_one(d) == first && is_other(d) == second).cloned().collect();
                assert_eq!(found, expected, "{one} is {first} and {other} is {second}");
            }
        }
    }
    let labelled = CompiledQuery::<(String, i32), Drawing>::on(DIALECT, |(label, sides): (Param<String>, Param<i32>)| {
        query!(Drawing::query().where_(|d| d.shape.labels.where_(|l| l == label).any() && d.shape.side_count > sides).order_by(|d| d.id))
    });
    for (label, sides, count) in [("l0", 1, 6), ("l2", 1, 3), ("l9", 0, 0)] {
        assert_eq!(labelled.to_list_async(&db, (label.into(), sides)).await.unwrap().len(), count);
    }
    assert_eq!(query!(db.drawing.where_(|d| d.shape.corners.where_(|c| c.x > 1.0).any())).execute_delete_async().await.unwrap(), 4);
    assert_eq!(db.drawing.count_async().await.unwrap(), 8);
}

/// Values that a document has as texts, and a column in another form.
#[cfg(all(feature = "uuid", feature = "rust_decimal"))]
mod texts {
    use rust_decimal::Decimal;
    use uuid::Uuid;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
    struct Offer {
        code: Uuid,
        price: Decimal,
        old: Option<Decimal>,
        codes: Vec<Uuid>,
    }

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "offers")]
    struct Row {
        id: i64,
        code: Uuid,
        price: Decimal,
        offer: Json<Offer>,
    }

    #[derive(DbContext)]
    struct Offers {
        row: Table<Row, Shared>,
    }

    #[tokio::test]
    async fn texts_in_documents_have_their_own_types() {
        let Some(conn) = connect("json_texts").await else {
            return;
        };
        let db = Offers::new(conn);
        db.ensure_deleted_async().await.unwrap();
        db.ensure_created_async().await.unwrap();
        let code = |number: u128| Uuid::from_u128(0xabcd_0000_0000_0000_0000_0000_0000_ef00 + number);
        let price = |number: i64| Decimal::new(number * 1000 + 50, 2);
        for number in 1..5 {
            let offer = Offer { code: code(number as u128), price: price(number), old: (number % 2 == 0).then(|| price(number + 1)), codes: vec![code(0), code(number as u128)] };
            db.row.add(&Row { id: 0, code: code(2), price: price(3), offer: Json(offer) });
        }
        db.save_changes_async().await.unwrap();
        db.source().discard_changes();
        let (two, limit) = (code(2), Decimal::new(20, 0));
        macro_rules! finds {
            ($(|$r:ident| $sql:expr => $ids:expr;)+) => { $(
                assert_eq!(query!(db.row.where_(|$r| $sql).order_by(|r| r.id).select(|r| r.id)).to_list_async().await.unwrap(), Vec::<i64>::from($ids), "{}", stringify!($sql));
            )+ };
        }
        finds! {
            |r| r.offer.code == two => [2];
            |r| r.offer.code == r.code => [2];
            |r| r.offer.codes[1] == two => [2];
            |r| r.offer.codes.contains(two) => [2];
            |r| r.offer.codes.where_(|code| code == two).any() => [2];
            |r| r.offer.price > limit => [2, 3, 4];
            |r| r.offer.price < r.price => [1, 2];
            |r| r.offer.old > Some(limit) => [2, 4];
        }
        query!(db.row.where_(|r| r.id == 1).execute_update_async(|r| (r.offer.code.set(r.code), r.offer.price.set(limit), r.offer.old.set(Some(r.price)), r.offer.codes[0].set(two)))).await.unwrap();
        query!(db.row.where_(|r| r.id == 2).execute_update_async(|r| (r.offer.code.set(code(9)), r.offer.price.set(r.offer.price * r.price), r.code.set(r.offer.codes[0]), r.price.set(r.offer.price)))).await.unwrap();
        let rows = query!(db.row.order_by(|r| r.id)).to_list_async().await.unwrap();
        assert_eq!(rows[0].offer.0, Offer { code: two, price: limit, old: Some(price(3)), codes: vec![two, code(1)] });
        assert_eq!((rows[1].offer.code, rows[1].offer.price, rows[1].code, rows[1].price), (code(9), price(2) * price(3), code(0), price(2)));
    }
}

/// A document that has got more fields since the first rows, and another name for one of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonType)]
struct Profile {
    name: String,
    #[serde(alias = "years")]
    age: i32,
    #[serde(default)]
    home: Home,
    #[serde(default)]
    notes: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonType)]
struct Home {
    city: String,
    rooms: Vec<i32>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "users_with_profiles")]
struct User {
    id: i64,
    profile: Json<Profile>,
    more: Option<Json<Profile>>,
}

#[derive(DbContext)]
struct Users {
    user: Table<User, Shared>,
}

fn profile(name: &str) -> Profile {
    Profile { name: name.into(), age: 1, home: Home { city: "Huế".into(), rooms: vec![1, 2] }, notes: HashMap::new() }
}

/// `update` leaves what it has not changed as another writer has left it, and loses nothing where the document in the row
/// is another one than the struct makes.
#[tokio::test]
async fn an_update_writes_what_has_changed_in_a_document() {
    let Some(conn) = connect("json_parts").await else {
        return;
    };
    let db = Users::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    for name in ["a", "b", "c", "d"] {
        db.user.add(&User { id: 0, profile: Json(profile(name)), more: (name == "a").then(|| Json(profile("more"))) });
    }
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    db.execute_sql_async(RawSql::trusted(r#"UPDATE users_with_profiles SET profile = '{"name": "old", "years": 50}' WHERE id = 2"#)).await.unwrap();
    let mut users = query!(db.user.order_by(|u| u.id)).to_list_async().await.unwrap();
    assert_eq!(users[1].profile.0, Profile { name: "old".into(), age: 50, home: Home::default(), notes: HashMap::new() });

    // Another writer changes other parts, a list, and what is in the document with the changed one.
    query!(db.user.where_(|u| u.id == 1).execute_update_async(|u| (u.profile.age.set(90), u.profile.home.rooms.set(Json(vec![7])), u.more.name.set("theirs")))).await.unwrap();
    users[0].profile.home.city = "it's \"new\" \\ é".into();
    users[0].profile.notes.insert("it's '$.a'".into(), "x".into());
    users[0].more.as_mut().unwrap().age = 5;
    // Neither has the second row the struct around the city, nor the age by its name.
    users[1].profile.home.city = "Vinh".into();
    users[2].profile.age += 1;
    users[2].more = Some(Json(profile("new")));
    db.user.update_range(&users);
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    let read = query!(db.user.as_no_tracking().order_by(|u| u.id)).to_list_async().await.unwrap();
    let mut expected = users.clone();
    expected[0].profile.age = 90;
    expected[0].profile.home.rooms = vec![7];
    expected[0].more.as_mut().unwrap().name = "theirs".into();
    assert_eq!(read, expected);
    users[1].profile.age = 51;
    db.user.update(&users[1]);
    db.save_changes_async().await.unwrap();
    assert_eq!(db.user.as_no_tracking().find_async(2).await.unwrap().unwrap(), users[1]);

    // The statement itself, and that a document of another kind is written as a whole.
    let before = users[3].values();
    users[3].profile.age = 2;
    let one = Change::update_from(&before, &users[3]).unwrap();
    assert_eq!(one.to_sql(DIALECT).params.len(), 3, "the part, the whole and the key: {}", one.to_sql(DIALECT).sql);
    assert_eq!(one.value("profile"), Some(&users[3].values()[1]), "an interceptor sees the document");
    db.user.update(&users[3]);
    db.save_changes_async().await.unwrap();
    // A document that has become `NULL` meanwhile.
    users[0].more.as_mut().unwrap().age = 6;
    query!(db.user.where_(|u| u.id == 1).execute_update_async(|u| u.more.set(None))).await.unwrap();
    db.user.update(&users[0]);
    db.save_changes_async().await.unwrap();
    assert_eq!(db.user.as_no_tracking().find_async(1).await.unwrap().unwrap().more, users[0].more);
}

/// Random changes of documents are in the database as the program has them.
#[tokio::test]
async fn random_changes_of_documents_are_saved() {
    let Some((db, mut all)) = drawings("json_random").await else {
        return;
    };
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % end as u64) as usize
    };
    all = query!(db.drawing.order_by(|d| d.id)).to_list_async().await.unwrap_or(all);
    for step in 0..60 {
        for _ in 0..1 + below(4) {
            let number = below(1000) as i32;
            let one = &mut all[below(12)];
            let shape = &mut one.shape.0;
            match below(16) {
                0 => shape.name = format!("n'{number}\""),
                1 => shape.side_count = number,
                2 => shape.area = (number % 2 == 0).then_some(f64::from(number) / 8.0),
                3 => shape.is_round = !shape.is_round,
                4 => shape.kind = Kind::Odd,
                5 => shape.odd = shape.odd.map_or(Some(Kind::VeryPlain), |_| None),
                6 => shape.owner = shape.owner.is_none().then(|| person(number)),
                7 => shape.owner.iter_mut().for_each(|owner| owner.age = Some(number)),
                8 => shape.corners.push(Corner { x: 1.0, tags: vec!["é".into()] }),
                9 => shape.corners.iter_mut().for_each(|corner| corner.x += 0.5),
                10 => drop(shape.labels.pop()),
                11 => shape.extra = serde_json::json!({"n": number, "m": [number]}),
                12 => shape.place.city = format!("city {number}"),
                13 => shape.next = shape.next.is_none().then(|| Box::new(self::shape(number % 6))),
                14 => shape.next.iter_mut().for_each(|next| next.owner.iter_mut().for_each(|owner| owner.name = format!("deep {number}"))),
                _ => one.more = one.more.is_none().then(|| Json(person(number))),
            }
        }
        db.drawing.update_range(&all);
        db.save_changes_async().await.unwrap_or_else(|error| panic!("{step}: {error}"));
        assert_eq!(query!(db.drawing.as_no_tracking().order_by(|d| d.id)).to_list_async().await.unwrap(), all, "{step}");
        if below(5) == 0 {
            db.source().discard_changes();
            all = query!(db.drawing.order_by(|d| d.id)).to_list_async().await.unwrap();
        }
    }
}
