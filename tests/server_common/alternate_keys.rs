// Alternate keys. The file that includes this says what `Conn` and `connect` are.

use std::collections::BTreeMap;

use linqrs::query;
#[allow(unused_imports)]
use linqrs::query::RawSql;
use linqrs::query::{DbContext, Entity, SharedConnection, Table};

type Shared = SharedConnection<Conn>;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "countries")]
struct Country {
    id: i64,
    #[entity(unique)]
    code: String,
    name: String,
    cities: Vec<City>,
}

/// The numbers of a mayor are other ones than the keys.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "mayors")]
struct Mayor {
    id: i64,
    #[entity(unique)]
    number: i32,
    city: Option<Box<City>>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "cities")]
struct City {
    id: i64,
    name: String,
    #[entity(foreign_key = Country, principal_key = code)]
    country_code: String,
    country: Option<Country>,
    #[entity(foreign_key = Mayor, principal_key = number, on_delete = SetNull)]
    mayor_number: Option<i32>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "regions", unique(country, number))]
struct Region {
    #[entity(key)]
    name: String,
    country: String,
    number: i32,
    /// A region of the same table, by its own name.
    #[entity(foreign_key = Region)]
    parent: Option<String>,
    places: Vec<Place>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "places", foreign_key(land, region, references = Region, principal_key(country, number), on_delete = Restrict))]
struct Place {
    id: i64,
    region: i32,
    land: String,
    region_of: Option<Region>,
}

#[derive(DbContext)]
struct Db {
    country: Table<Country, Shared>,
    mayor: Table<Mayor, Shared>,
    city: Table<City, Shared>,
    region: Table<Region, Shared>,
    place: Table<Place, Shared>,
}

fn country(code: &str, cities: Vec<City>) -> Country {
    Country { id: 0, code: code.into(), name: format!("Country {code}"), cities }
}

fn city(name: &str, code: &str) -> City {
    City { id: 0, name: name.into(), country_code: code.into(), country: None, mayor_number: None }
}

async fn open(name: &str) -> Option<Db> {
    let db = Db::new(connect(name).await?);
    db.ensure_deleted_async().await.unwrap();
    db.ensure_created_async().await.unwrap();
    // The keys of the rows are no numbers of theirs.
    for number in 0..3 {
        db.country.add(&country(&format!("x{number}"), Vec::new()));
        db.mayor.add(&Mayor { id: 0, number: 100 + number, city: None });
    }
    db.save_changes_async().await.unwrap();
    db.source().discard_changes();
    Some(db)
}

/// The names of the cities by the codes of their countries.
async fn cities(db: &Db) -> Vec<(String, String)> {
    query!(db.city.order_by(|c| c.name).select(|c| (c.name, c.country_code))).to_list_async().await.unwrap()
}

#[tokio::test]
async fn a_foreign_key_refers_to_another_unique_column() {
    let Some(db) = open("alternate_keys").await else {
        return;
    };
    // A graph from the one side, and from the other.
    let mut vn = country("vn", vec![city("Huế", ""), city("Vinh", "")]);
    let added = db.country.add(&vn);
    let mut lyon = City { country: Some(country("fr", Vec::new())), mayor_number: Some(101), ..city("Lyon", "") };
    let other = db.city.add(&lyon);
    assert_eq!(db.save_changes_async().await.unwrap(), 5);
    added.assign_key(&mut vn);
    other.assign_key(&mut lyon);
    assert_eq!((vn.cities[1].country_code.as_str(), lyon.country_code.as_str()), ("vn", "fr"));
    db.country.update(&vn);
    db.city.update(&lyon);
    assert_eq!(db.save_changes_async().await.unwrap(), 0);
    db.source().discard_changes();

    // Queries follow the key, in both directions.
    let read = query!(db.country.where_(|c| c.code == "vn").include(|c| c.cities.order_by(|c| c.id))).first_async().await.unwrap();
    assert_eq!(read, vn);
    let read = query!(db.city.where_(|c| c.country.name == "Country fr").include(|c| c.country)).to_list_async().await.unwrap();
    assert_eq!(read, [lyon.clone()]);
    assert_eq!(query!(db.country.where_(|c| c.cities.any()).order_by(|c| c.code).select(|c| (c.code, c.cities.count()))).to_list_async().await.unwrap(), [("fr".into(), 1), ("vn".into(), 2)]);
    let mut mayor = query!(db.mayor.where_(|m| m.number == 101)).first_async().await.unwrap();
    query!(db.mayor.entry(&mut mayor).reference(|m| m.city)).load_async().await.unwrap();
    assert_eq!(mayor.city.as_ref().map(|city| city.name.as_str()), Some("Lyon"));
    let mut one = db.city.find_async(lyon.id).await.unwrap().unwrap();
    query!(db.city.entry(&mut one).reference(|c| c.country)).load_async().await.unwrap();
    assert_eq!(one.country.unwrap().code, "fr");

    db.source().discard_changes();
    // Only the foreign key has changed: the other country takes the place of the one that is there.
    let mut one = query!(db.city.where_(|c| c.name == "Lyon").include(|c| c.country)).first_async().await.unwrap();
    assert!(query!(db.city.entry(&mut one).reference(|c| c.country)).is_loaded());
    one.country_code = "vn".into();
    query!(db.city.entry(&mut one).reference(|c| c.country)).load_async().await.unwrap();
    assert_eq!(one.country.as_ref().map(|country| country.code.as_str()), Some("vn"));
    db.city.update(&one);
    db.save_changes_async().await.unwrap();
    // The navigation counts when that has changed.
    one.country = Some(query!(db.country.where_(|c| c.code == "fr")).first_async().await.unwrap());
    let updated = db.city.update(&one);
    db.save_changes_async().await.unwrap();
    assert!(cities(&db).await.contains(&("Lyon".into(), "fr".into())));
    updated.assign_key(&mut one);
    assert_eq!(one.country_code, "fr");

    // A city comes into another country, one goes, and one is new.
    db.source().discard_changes();
    let mut all = query!(db.country.where_(|c| c.cities.any()).include(|c| c.cities.order_by(|c| c.name)).order_by(|c| c.code)).to_list_async().await.unwrap();
    let hue = all[1].cities.remove(0);
    all[1].cities.push(city("Đà Nẵng", ""));
    let vinh = all[1].cities.remove(0);
    all[0].cities.push(hue);
    db.country.update_range(&all);
    db.save_changes_async().await.unwrap();
    let mut expected = vec![("Huế".to_owned(), "fr".to_owned()), ("Lyon".into(), "fr".into()), ("Đà Nẵng".into(), "vn".into())];
    let mut found = cities(&db).await;
    expected.sort();
    found.sort();
    assert_eq!(found, expected, "{vinh:?} is deleted with its country's list");
}

/// The rows are written in the order that the keys need, whatever the order of the calls is.
#[tokio::test]
async fn saves_wait_for_the_row_with_the_key() {
    let Some(db) = open("alternate_order").await else {
        return;
    };
    db.city.add(&city("Rome", "it"));
    db.city.add(&city("Milan", "it"));
    let added = db.country.add(&country("it", Vec::new()));
    db.region.add(&Region { name: "South".into(), country: "it".into(), number: 2, parent: Some("Italy".into()), places: Vec::new() });
    db.region.add(&Region { name: "Italy".into(), country: "it".into(), number: 1, parent: Some("Italy".into()), places: Vec::new() });
    let mut place = Place { id: 0, region: 2, land: "it".into(), region_of: None };
    let place_added = db.place.add(&place);
    db.save_changes_async().await.unwrap();
    place_added.assign_key(&mut place);
    let mut italy = country("it", Vec::new());
    added.assign_key(&mut italy);

    // The code changes hands in one save: the cities move to a new country before the old one goes.
    db.source().discard_changes();
    let mut all = query!(db.city.order_by(|c| c.id)).to_list_async().await.unwrap();
    let old = query!(db.country.where_(|c| c.code == "it")).first_async().await.unwrap();
    db.country.remove(&old);
    for city in &mut all {
        city.country_code = "sm".into();
        db.city.update(city);
    }
    db.country.add(&country("sm", Vec::new()));
    db.save_changes_async().await.unwrap();
    assert_eq!(cities(&db).await, [("Milan".into(), "sm".into()), ("Rome".into(), "sm".into())]);

    // Another country takes the code of one that goes, and a city refers to it.
    let old = query!(db.country.where_(|c| c.code == "x0")).first_async().await.unwrap();
    let mut other = query!(db.country.where_(|c| c.code == "x1")).first_async().await.unwrap();
    db.city.add(&city("New", "x0"));
    other.code = "x0".into();
    db.country.update(&other);
    db.country.remove(&old);
    db.save_changes_async().await.unwrap();
    assert_eq!(query!(db.city.where_(|c| c.name == "New").select(|c| c.country.id)).first_async().await.unwrap(), other.id);

    // Several columns, and `Restrict`: the place goes before its region.
    let read = query!(db.region.where_(|r| r.places.any()).include(|r| r.places)).first_async().await.unwrap();
    assert_eq!((read.name.as_str(), &read.places), ("South", &vec![place.clone()]));
    assert_eq!(query!(db.place.where_(|p| p.region_of.parent == Some("Italy")).count()).execute_async().await.unwrap(), 1);
    let south = Region { places: Vec::new(), ..read };
    db.region.remove(&south);
    db.place.remove(&place);
    assert_eq!(db.save_changes_async().await.unwrap(), 2);

    // Nor does a value change to which rows refer.
    let mut used = query!(db.country.where_(|c| c.code == "sm")).first_async().await.unwrap();
    used.code = "sn".into();
    db.country.update(&used);
    assert!(db.save_changes_async().await.is_err());
    db.source().discard_changes();
    // A missing one is refused, and nothing is written.
    db.city.add(&city("Nowhere", "??"));
    assert!(db.save_changes_async().await.is_err());
    db.source().discard_changes();
    // `SetNull` of the database.
    let mut lyon = city("Lyon", "sm");
    lyon.mayor_number = Some(102);
    db.city.add(&lyon);
    db.save_changes_async().await.unwrap();
    let mayor = query!(db.mayor.where_(|m| m.number == 102)).first_async().await.unwrap();
    db.mayor.remove(&mayor);
    db.save_changes_async().await.unwrap();
    assert_eq!(query!(db.city.as_no_tracking().where_(|c| c.name == "Lyon").select(|c| c.mayor_number)).to_list_async().await.unwrap(), [None]);
}

/// Random programs that move, add and take out cities of countries in memory: the database has what the program has.
#[tokio::test]
async fn random_graphs_are_saved_as_they_are() {
    let Some(db) = open("alternate_random").await else {
        return;
    };
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut below = |end: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % end as u64) as usize
    };
    let mut countries: Vec<Country> = Vec::new();
    let mut number = 0;
    for step in 0..150 {
        number += 1;
        match below(6) {
            0 if countries.len() < 5 => {
                let mut new = country(&format!("c{number}"), (0..below(3)).map(|index| city(&format!("{number}-{index}"), "")).collect());
                let added = db.country.add(&new);
                db.save_changes_async().await.unwrap();
                added.assign_key(&mut new);
                countries.push(new);
            }
            1 if !countries.is_empty() => {
                let gone = countries.swap_remove(below(countries.len()));
                db.country.remove(&gone);
                db.save_changes_async().await.unwrap();
            }
            _ if !countries.is_empty() => {
                for _ in 0..1 + below(3) {
                    let (from, to) = (below(countries.len()), below(countries.len()));
                    match below(4) {
                        0 | 1 if !countries[from].cities.is_empty() => {
                            let place = below(countries[from].cities.len());
                            let moved = countries[from].cities.remove(place);
                            countries[to].cities.push(moved);
                        }
                        2 if !countries[from].cities.is_empty() => {
                            let place = below(countries[from].cities.len());
                            countries[from].cities.remove(place);
                        }
                        3 => countries[from].cities.push(city(&format!("{number}-{}", below(1000)), "")),
                        _ => countries[from].name.push('!'),
                    }
                }
                let updated: Vec<_> = countries.iter().map(|country| db.country.update(country)).collect();
                db.save_changes_async().await.unwrap_or_else(|error| panic!("{step}: {error}"));
                updated.iter().zip(&mut countries).for_each(|(updated, country)| {
                    let _ = updated.assign_key(country);
                });
            }
            _ => continue,
        }
        if below(4) == 0 {
            // From the database again.
            db.source().discard_changes();
            let ids: Vec<i64> = countries.iter().map(|country| country.id).collect();
            countries = query!(db.country.where_(|c| ids.contains(&c.id)).include(|c| c.cities)).to_list_async().await.unwrap();
        }
        let mut expected: BTreeMap<String, String> = BTreeMap::new();
        for country in &countries {
            expected.extend(country.cities.iter().map(|city| (city.name.clone(), country.code.clone())));
            assert!(country.cities.iter().all(|city| city.country_code == country.code && city.id != 0), "{step}: {country:?}");
        }
        let stored: BTreeMap<String, String> = cities(&db).await.into_iter().collect();
        assert_eq!(stored, expected, "{step}");
        assert_eq!(db.country.as_no_tracking().count_async().await.unwrap(), countries.len() + 3, "{step}");
    }
}
