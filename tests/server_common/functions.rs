// Functions in closures. The file that includes this says what `Conn` and `connect` are.

use linqrs::query;
#[allow(unused_imports)]
use linqrs::query::RawSql;
use linqrs::query::{DbContext, Entity, SharedConnection, Table};
use rust_decimal::Decimal;
use time::macros::datetime;
use time::{Duration, PlainDateTime};

type Shared = SharedConnection<Conn>;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "samples")]
struct Sample {
    id: i64,
    kind: i32,
    ratio: f64,
    small: i16,
    price: Decimal,
    name: String,
    note: Option<String>,
    at: PlainDateTime,
    span: Duration,
}

#[derive(DbContext)]
struct Db {
    sample: Table<Sample, Shared>,
}

fn sample(number: i32) -> Sample {
    Sample {
        id: 0,
        kind: number % 3,
        ratio: f64::from(number) * 0.7 - 3.1,
        small: number as i16 * 7 - 20,
        price: Decimal::new(i64::from(number) * 275 - 900, 2),
        name: ["Zoë b", "abc", "", "b%_\\'", "xbxb"][number as usize % 5].into(),
        note: (number % 2 == 0).then(|| format!("n{number}")),
        at: datetime!(2024-02-28 22:30) + Duration::hours(i64::from(number) * 13),
        span: Duration::minutes(i64::from(number) * 700 - 2000),
    }
}

#[tokio::test]
async fn functions_give_what_rust_gives() {
    let Some(conn) = connect("functions_more").await else {
        return;
    };
    let db = Db::new(conn);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    for number in 0..12 {
        db.sample.add(&sample(number));
    }
    db.save_changes_async().await.unwrap();
    let rows = query!(db.sample.order_by(|s| s.id)).to_list_async().await.unwrap();
    macro_rules! same {
        ($(|$s:ident| $sql:expr => $rust:expr;)+) => { $({
            let read = query!(db.sample.order_by(|s| s.id).select(|$s| $sql)).to_list_async().await.unwrap();
            assert_eq!(read, rows.iter().map(|$s| $rust).collect::<Vec<_>>(), "{}", stringify!($sql));
        })+ };
    }
    macro_rules! close {
        ($(|$s:ident| $both:expr;)+) => { $({
            let read: Vec<f64> = query!(db.sample.order_by(|s| s.id).select(|$s| $both)).to_list_async().await.unwrap();
            for (read, $s) in read.into_iter().zip(&rows) {
                assert!((read - $both).abs() < 1e-9, "{}: {read}", stringify!($both));
            }
        })+ };
    }
    let (limit, price, part, at, span) = (5, Decimal::new(125, 2), "b".to_owned(), datetime!(2024-03-02 0:00), Duration::hours(30));
    same! {
        |s| s.ratio.trunc() => s.ratio.trunc();
        |s| s.price.trunc() => s.price.trunc();
        |s| s.small.signum() => s.small.signum();
        |s| s.kind.signum() => s.kind.signum();
        |s| s.price.signum() => Decimal::from(i32::from(s.price > Decimal::ZERO) - i32::from(s.price < Decimal::ZERO));
        |s| s.kind.min(limit) => s.kind.min(limit);
        |s| s.small.max(3) => s.small.max(3);
        |s| s.ratio.max(0.5) => s.ratio.max(0.5);
        |s| s.price.min(price) => s.price.min(price);
        |s| s.price.max(price) + s.price => s.price.max(price) + s.price;
        |s| s.at.max(at) => s.at.max(at);
        |s| s.span.min(span) => s.span.min(span);
        |s| (s.at - at).max(s.span) => (s.at - at).max(s.span);
        |s| s.name.find("b") => s.name.chars().position(|ch| ch == 'b');
        |s| s.name.find(&part).unwrap_or(99) => s.name.chars().position(|ch| ch == 'b').unwrap_or(99);
        |s| s.name.find("%_\\'").is_some() => s.name.contains("%_\\'");
        |s| s.name.find("") => s.name.find("");
    }
    close! {
        |s| s.ratio.exp();
        |s| (s.ratio.abs() + 0.5).ln();
        |s| (s.ratio.abs() + 0.5).log10();
        |s| s.ratio.sin() + s.ratio.cos() * s.ratio.tan();
        |s| (s.ratio / 10.0).asin() + (s.ratio / 10.0).acos() + s.ratio.atan();
        |s| s.ratio.atan2(2.0);
    }
    let found = query!(db.sample.where_(|s| s.price.max(price) > price && s.small.max(0) > 5).count()).execute_async().await.unwrap();
    assert_eq!(found, rows.iter().filter(|s| s.price > price && s.small > 5).count());

    let groups = query!(db.sample.group_by(|s| s.kind).order_by(|g| g.key()).select(|g| (g.key(), g.join_text(|s| s.note.unwrap_or("-"), ", "), g.join_text(|s| s.name, "|'\\"), g.max(|s| s.small), g.min(|s| s.small.max(0))))).to_list_async().await.unwrap();
    for (kind, notes, names, most, least) in groups {
        let of_kind: Vec<&Sample> = rows.iter().filter(|s| s.kind == kind).collect();
        let sorted = |text: &str, separator: &str| {
            let mut parts: Vec<String> = text.split(separator).map(str::to_owned).collect();
            parts.sort();
            parts
        };
        let expected = |of: fn(&Sample) -> String, separator: &str| sorted(&of_kind.iter().map(|s| of(s)).collect::<Vec<_>>().join(separator), separator);
        assert_eq!(sorted(&notes, ", "), expected(|s| s.note.clone().unwrap_or("-".into()), ", "));
        assert_eq!(sorted(&names, "|'\\"), expected(|s| s.name.clone(), "|'\\"));
        assert_eq!((Some(most), Some(least)), (of_kind.iter().map(|s| s.small).max(), of_kind.iter().map(|s| s.small.max(0)).min()));
    }
    let long = query!(db.sample.group_by(|s| s.id > 0).select(|g| g.join_text(|s| s.name.replace("b", "0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789"), ""))).to_list_async().await.unwrap();
    assert!(long[0].len() > 1024, "{}", long[0].len());
}
