// Tables in schemas. The file that includes this says what `Conn`, `connect` and `HAS_SCHEMAS` are.

use linqrs::query;
#[allow(unused_imports)]
use linqrs::query::RawSql;
use linqrs::query::{DbContext, Entity, Migration, NewMigration, SharedConnection, Table};

type Shared = SharedConnection<Conn>;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "people", schema = "linqrs_hr")]
struct Person {
    id: i64,
    #[entity(unique)]
    name: String,
    orders: Vec<Order>,
    #[entity(many_to_many)]
    tags: Vec<Tag>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "tags", schema = "linqrs_hr")]
struct Tag {
    id: i64,
    name: String,
    #[entity(many_to_many)]
    people: Vec<Person>,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "orders", schema = "linqrs_sales", index(descending(total), person_id), check("CK_total", "total >= 0"))]
struct Order {
    id: i64,
    #[entity(foreign_key = Person)]
    person_id: i64,
    total: i32,
    paid: i32,
    person: Option<Box<Person>>,
    notes: Vec<Note>,
}

/// In the schema that the connection uses.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "notes")]
struct Note {
    id: i64,
    #[entity(foreign_key = Order)]
    order_id: Option<i64>,
    text: String,
}

#[derive(DbContext)]
struct Db {
    person: Table<Person, Shared>,
    order: Table<Order, Shared>,
    note: Table<Note, Shared>,
    tag: Table<Tag, Shared>,
}

#[tokio::test]
async fn a_context_with_several_schemas() {
    let Some(conn) = connect("schemas").await else {
        return;
    };
    let db = Db::new(conn.clone());
    db.ensure_deleted_async().await.unwrap();
    assert!(db.ensure_created_async().await.unwrap() && !db.ensure_created_async().await.unwrap());
    let order = |total, texts: &[&str]| Order { id: 0, person_id: 0, total, paid: 0, person: None, notes: texts.iter().map(|text| Note { id: 0, order_id: None, text: (*text).into() }).collect() };
    let person = |name: &str, orders, tags| Person { id: 0, name: name.into(), orders, tags };
    let tag = |name: &str| Tag { id: 0, name: name.into(), people: Vec::new() };
    db.person.add(&person("An", vec![order(5, &["a", "b"]), order(7, &[])], vec![tag("x"), tag("y")]));
    db.person.add(&person("Bình", vec![order(9, &["c"])], vec![]));
    db.person.add(&person("Chi", vec![], vec![]));
    assert_eq!(db.save_changes_async().await.unwrap(), 13);

    // Navigations, includes and subqueries go from one schema to the other.
    let db = Db::new(conn.clone());
    let people = query!(db.person.include(|p| p.orders).then_include(|o| o.notes).include(|p| p.tags).order_by(|p| p.id)).to_list_async().await.unwrap();
    assert_eq!(people.iter().map(|person| (person.orders.len(), person.orders.iter().map(|order| order.notes.len()).sum::<usize>(), person.tags.len())).collect::<Vec<_>>(), [(2, 2, 2), (1, 1, 0), (0, 0, 0)]);
    assert_eq!(query!(db.order.where_(|o| o.person.name == "An" && o.notes.any()).select(|o| o.total)).to_list_async().await.unwrap(), [5]);
    assert_eq!(query!(db.person.where_(|p| p.tags.any()).select(|p| (p.name, p.orders.sum(|o| o.total)))).to_list_async().await.unwrap(), [("An".to_owned(), 12)]);
    assert_eq!(query!(db.person.join(&db.order, |p| p.id, |o| o.person_id).where_(|(_, o)| o.total > 6).order_by(|(_, o)| o.total).select(|(p, o)| (p.name, o.total))).to_list_async().await.unwrap(), [("An".to_owned(), 7), ("Bình".to_owned(), 9)]);

    // Changes of many rows, also where a value reads the table that changes.
    assert_eq!(query!(db.order.where_(|o| o.person.name == "An").execute_update_async(|o| (o.paid.set(o.total), o.total.set(o.total + 1)))).await.unwrap(), 2);
    assert_eq!(query!(db.order.order_by(|o| o.id).select(|o| (o.total, o.paid))).to_list_async().await.unwrap(), [(6, 5), (8, 7), (9, 0)]);
    assert_eq!(query!(db.order.order_by(|o| o.total).take(1).execute_update_async(|o| o.paid.set(o.person.orders.sum(|o| o.total)))).await.unwrap(), 1);
    assert_eq!(query!(db.order.where_(|o| o.total == 6).select(|o| o.paid)).to_list_async().await.unwrap(), [14]);

    // Changes of entities, with a key of the program, and one that is read again.
    let mut an = db.person.find_async(people[0].id).await.unwrap().unwrap();
    an.name = "Ân".into();
    db.person.update(&an);
    db.person.remove(&people[2]);
    db.tag.add(&Tag { id: 50, name: "z".into(), people: Vec::new() });
    assert_eq!(db.save_changes_async().await.unwrap(), 3);
    an.name.clear();
    assert!(db.person.reload_async(&mut an).await.unwrap() && an.name == "Ân");
    assert_eq!(db.tag.find_async(50).await.unwrap().map(|tag| tag.name), Some("z".to_owned()));
    assert_eq!(query!(db.note.where_(|n| n.text == "c")).execute_delete_async().await.unwrap(), 1);
    assert_eq!(query!(db.person.where_(|p| p.orders.where_(|o| o.total == 9).any())).execute_delete_async().await.unwrap(), 1);
    assert_eq!(db.order.count_async().await.unwrap(), 2, "the orders of a person go with it");

    assert!(db.ensure_deleted_async().await.unwrap() && !db.ensure_deleted_async().await.unwrap());
}

/// Two tables have one name, each in its schema.
mod same_names {
    use super::*;

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "items", schema = "linqrs_new", unique(code))]
    pub struct Item {
        pub id: i64,
        pub code: i32,
        pub count: i32,
    }

    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(table = "items", schema = "linqrs_old's", unique(code))]
    pub struct OldItem {
        pub id: i64,
        pub code: i32,
        pub count: i32,
        #[entity(foreign_key = Item)]
        pub item_id: Option<i64>,
        pub item: Option<Item>,
    }

    /// Someone else creates a view.
    #[derive(Entity, Debug, Clone, PartialEq)]
    #[entity(view = "counts", schema = "linqrs_new")]
    pub struct Count {
        #[entity(key)]
        pub id: i64,
        pub count: i32,
    }

    #[derive(DbContext)]
    pub struct Items {
        pub item: Table<Item, Shared>,
        pub old: Table<OldItem, Shared>,
        pub count: Table<Count, Shared>,
    }
}

#[tokio::test]
async fn tables_of_one_name_in_two_schemas() {
    use same_names::*;

    let Some(conn) = connect("schemas_same").await.filter(|_| HAS_SCHEMAS) else {
        return;
    };
    let db = Items::new(conn.clone());
    db.ensure_deleted_async().await.unwrap();
    assert!(db.ensure_created_async().await.unwrap());
    db.migrate_async(&[Migration::new("1_view", "CREATE VIEW linqrs_new.counts AS SELECT id, count FROM linqrs_new.items")]).await.unwrap();
    let item = |id, count| Item { id, code: id as i32, count };
    let old = |id, item_id| OldItem { id, code: id as i32, count: 0, item_id, item: None };
    // The context tells the entities with one key apart.
    for id in [1, 2] {
        db.item.add(&item(id, 10));
        db.old.add(&old(id, (id == 1).then_some(2)));
    }
    assert_eq!(db.save_changes_async().await.unwrap(), 4);
    db.item.update(&item(1, 11));
    db.old.remove(&old(2, None));
    assert_eq!(db.save_changes_async().await.unwrap(), 2);
    assert_eq!((db.item.count_async().await.unwrap(), db.old.count_async().await.unwrap()), (2, 1));
    assert_eq!(query!(db.old.include(|o| o.item)).to_list_async().await.unwrap()[0].item, Some(item(2, 10)));
    assert_eq!(query!(db.item.where_(|i| db.old.where_(|o| o.id == i.id).any()).select(|i| i.count)).to_list_async().await.unwrap(), [11]);
    assert_eq!(query!(db.old.execute_update_async(|o| o.count.set(db.item.where_(|i| i.id == o.id).sum(|i| i.count)))).await.unwrap(), 1);
    assert_eq!(query!(db.old.where_(|o| o.count == 11 && o.item.count == 10)).count_async().await.unwrap(), 1);
    assert_eq!(query!(db.count.where_(|c| c.count > 10).select(|c| c.id)).to_list_async().await.unwrap(), [1]);

    // The entities that are written from them are in the same schemas.
    let program = conn.scaffold_schemas_async("Items", &["linqrs_new"], &["linqrs_old's.items"]).await.unwrap();
    for part in ["table = \"items\", schema = \"linqrs_new\")]\npub struct Item {", "table = \"items\", schema = \"linqrs_old's\")]\npub struct Item2 {", "view = \"counts\", schema = \"linqrs_new\")]\npub struct Count {", "foreign_key = Item)]", "pub item: Option<Item>"] {
        assert!(program.contains(part), "{part}: {program}");
    }
    let one = conn.scaffold_schemas_async("Items", &["linqrs_old's"], &[]).await.unwrap();
    assert!(one.contains("pub struct Item {") && !one.contains("Count") && one.contains("The foreign key `FK_items_items_item_id` to `linqrs_new.items` is left out"), "{one}");
    assert!(conn.scaffold_schemas_async("Items", &["nothing"], &[]).await.unwrap_err().to_string().contains("no tables in a schema `nothing`"));
    db.ensure_deleted_async().await.unwrap();
}

/// Versions of a model whose tables move from one schema to another.
mod versions {
    use super::*;

    pub mod one {
        use super::*;

        #[derive(Entity, Debug, Clone, PartialEq)]
        #[entity(table = "buyers")]
        pub struct Buyer {
            pub id: i64,
            #[entity(unique)]
            pub name: String,
        }

        #[derive(Entity, Debug, Clone, PartialEq)]
        #[entity(table = "bills", schema = "linqrs_v1", index(total, filter = "total > 1"), check("CK_total", "total >= 0"))]
        pub struct Bill {
            pub id: i64,
            #[entity(foreign_key = Buyer)]
            pub buyer_id: i64,
            pub total: i32,
        }

        #[derive(DbContext)]
        pub struct Shop {
            pub buyer: Table<Buyer, Shared>,
            pub bill: Table<Bill, Shared>,
        }
    }

    pub mod two {
        use super::*;

        #[derive(Entity, Debug, Clone, PartialEq)]
        #[entity(table = "customers", schema = "linqrs_v2")]
        pub struct Customer {
            pub id: i64,
            #[entity(unique)]
            pub name: String,
            #[entity(default = 3)]
            pub stars: i32,
        }

        #[derive(Entity, Debug, Clone, PartialEq)]
        #[entity(table = "bills", index(sum, name = "by_sum", filter = "sum > 1"), check("CK_sum", "sum >= 1"))]
        pub struct Bill {
            pub id: i64,
            #[entity(foreign_key = Customer)]
            pub buyer_id: i64,
            pub sum: i64,
        }

        #[derive(Entity, Debug, Clone, PartialEq)]
        #[entity(table = "bills", schema = "linqrs_v2")]
        pub struct OldBill {
            pub id: i64,
            #[entity(foreign_key = Bill)]
            pub bill_id: i64,
        }

        #[derive(DbContext)]
        pub struct Shop {
            pub customer: Table<Customer, Shared>,
            pub bill: Table<Bill, Shared>,
            pub old: Table<OldBill, Shared>,
        }
    }
}

#[tokio::test]
async fn migrations_between_schemas() {
    use versions::{one, two};

    let Some(conn) = connect("schemas_moved").await.filter(|_| HAS_SCHEMAS) else {
        return;
    };
    const SCHEMAS: &[&str] = &["linqrs_v1", "linqrs_v2"];
    let folder = std::env::temp_dir().join(format!("linqrs-schemas-{}-{}", std::process::id(), std::any::type_name::<Conn>().replace(|ch: char| !ch.is_alphanumeric(), "")));
    let _ = std::fs::remove_dir_all(&folder);
    let read = || {
        let mut files: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|file| file.unwrap().path()).filter(|path| !path.to_str().unwrap().ends_with(".down.sql")).collect();
        files.sort();
        let text = |path: &std::path::Path| -> &'static str { std::fs::read_to_string(path).unwrap().leak() };
        files.iter().map(|path| Migration::new(path.file_stem().unwrap().to_str().unwrap().to_owned().leak(), text(path)).with_down(text(&path.with_extension("down.sql")))).collect::<Vec<_>>()
    };
    let (first, second) = (one::Shop::new(conn.clone()), two::Shop::new(conn.clone()));
    first.ensure_deleted_async().await.unwrap();
    second.ensure_deleted_async().await.unwrap();

    one::Shop::add_migration(&folder, "create").unwrap();
    first.migrate_async(&read()).await.unwrap();
    assert!(!one::Shop::has_pending_model_changes(&read()).unwrap());
    let made_first = scaffolded(&conn, SCHEMAS).await;
    first.buyer.add(&one::Buyer { id: 0, name: "An".into() });
    first.save_changes_async().await.unwrap();
    let buyer_id = query!(first.buyer.select(|b| b.id)).first_async().await.unwrap();
    first.bill.add(&one::Bill { id: 0, buyer_id, total: 4 });
    first.save_changes_async().await.unwrap();

    let moved = NewMigration::new("move").rename("buyers", "linqrs_v2.customers").rename("linqrs_v1.bills", "bills").rename("linqrs_v1.bills.total", "sum");
    two::Shop::add_migration(&folder, moved).unwrap();
    let migrations = read();
    assert!(!two::Shop::has_pending_model_changes(&migrations).unwrap());
    second.migrate_async(&migrations).await.unwrap_or_else(|error| panic!("{error}: {}", migrations[1].sql()));
    assert_eq!(second.customer.to_list_async().await.unwrap(), [two::Customer { id: buyer_id, name: "An".into(), stars: 3 }]);
    assert_eq!(query!(second.bill.select(|b| (b.buyer_id, b.sum))).to_list_async().await.unwrap(), [(buyer_id, 4)]);
    let made = scaffolded(&conn, SCHEMAS).await;

    // The way back leads to the same tables, with their rows.
    second.migrate_to_async(&migrations, migrations[0].id()).await.unwrap_or_else(|error| panic!("{error}: {:?}", migrations[1]));
    assert_eq!(scaffolded(&conn, SCHEMAS).await, made_first);
    assert_eq!(query!(first.bill.select(|b| (b.buyer_id, b.total))).to_list_async().await.unwrap(), [(buyer_id, 4)]);

    // The migrations make what the entities do.
    first.ensure_deleted_async().await.unwrap();
    second.ensure_deleted_async().await.unwrap();
    second.ensure_created_async().await.unwrap();
    assert_eq!(scaffolded(&conn, SCHEMAS).await, made);
    second.ensure_deleted_async().await.unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The entities for all tables, which tell every column, key, index and check.
async fn scaffolded(conn: &Shared, schemas: &[&str]) -> String {
    let own = ["bills", "buyers"];
    let mut tables = Vec::new();
    for name in own {
        if conn.scaffold_schemas_async("Shop", &[], &[name]).await.is_ok() {
            tables.push(name);
        }
    }
    let mut used = Vec::new();
    for schema in schemas {
        if conn.scaffold_schemas_async("Shop", &[schema], &[]).await.is_ok() {
            used.push(*schema);
        }
    }
    let program = conn.scaffold_schemas_async("Shop", &used, &tables).await.unwrap();
    let mut lines: Vec<String> = program.lines().map(str::to_owned).collect();
    lines.sort_unstable();
    lines.join("\n")
}
