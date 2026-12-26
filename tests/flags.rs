//! Sets of flags as columns: `BitFlags` of the crate `enumflags2`, stored as their number, as
//! Entity Framework stores an enum with `[Flags]`.

use enumflags2::{BitFlags, bitflags};
use linqrs::query;
use linqrs::query::sqlx::SqliteConnection;
use linqrs::query::{DbContext, Entity, FromValue, MySql, Postgres, QueryError, SeaQuery, SharedConnection, SqlValue, Sqlite, Table, TableSchema, Value};

#[bitflags]
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq)]
enum Permission {
    Read,
    Write,
    Delete,
    Share = 32,
}

use Permission::{Delete, Read, Share, Write};

type Permissions = BitFlags<Permission>;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "members")]
struct Member {
    id: i64,
    granted: Permissions,
    requested: Option<Permissions>,
    mask: i32,
}

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "teams")]
struct Team {
    id: i64,
    leader_id: i64,
}

#[derive(DbContext)]
struct Db {
    member: Table<Member, SharedConnection<rusqlite::Connection>>,
    team: Table<Team, SharedConnection<rusqlite::Connection>>,
}

#[derive(DbContext)]
struct AsyncDb {
    member: Table<Member, SharedConnection<SqliteConnection>>,
}

/// The members 1 to 4.
fn members() -> Vec<Member> {
    let member = |granted, requested, mask| Member { id: 0, granted, requested, mask };
    vec![
        member(Permissions::empty(), Some(Read.into()), 0),
        member(Read.into(), None, 1),
        member(Read | Write, Some(Delete | Share), 6),
        member(Permissions::all(), Some(Permissions::empty()), 12),
    ]
}

fn open() -> Db {
    let db = Db::new(SharedConnection::new(rusqlite::Connection::open_in_memory().unwrap()));
    db.ensure_created().unwrap();
    db.member.add_range(&members());
    db.team.add_range(&[Team { id: 0, leader_id: 4 }, Team { id: 0, leader_id: 9 }]);
    db.save_changes().unwrap();
    db
}

fn number(db: &Db, sql: &str) -> i64 {
    db.source().lock().query_row(sql, [], |row| row.get(0)).unwrap()
}

/// The ids of the members that a filter keeps.
macro_rules! ids {
    ($db:expr, $($filter:tt)+) => {
        query!($db.member.where_($($filter)+).order_by(|m| m.id).select(|m| m.id)).to_list().unwrap()
    };
}

#[test]
fn a_set_of_flags_is_its_number() {
    let numbers = [Permissions::empty(), Read.into(), Read | Write, Permissions::all()].map(|flags| flags.to_value());
    assert_eq!(numbers, [0, 1, 3, 39].map(Value::Int));
    for flags in [Permissions::empty(), Read | Share, Permissions::all()] {
        assert_eq!(Permissions::from_value(flags.to_value()), Ok(flags));
    }
    // No flag has the number 8, and 256 does not fit the type of the enum.
    for value in [Value::Int(8), Value::Int(1 + 8), Value::Int(256), Value::Int(-1), Value::Null, Value::Text("Read".into())] {
        assert_eq!(Permissions::from_value(value.clone()), Err(value));
    }
    assert_eq!(
        TableSchema::of::<Member>().create_sql(),
        r#"CREATE TABLE IF NOT EXISTS "members" ("id" INTEGER NOT NULL CONSTRAINT "PK_members" PRIMARY KEY AUTOINCREMENT, "granted" INTEGER NOT NULL, "requested" INTEGER, "mask" INTEGER NOT NULL)"#
    );
}

#[test]
fn an_enum_of_64_bits_uses_the_ones_that_a_column_holds() {
    #[bitflags]
    #[repr(u64)]
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Wide {
        Low = 1,
        High = 1 << 62,
    }

    let all = Wide::Low | Wide::High;
    assert_eq!(all.to_value(), Value::Int((1 << 62) + 1));
    assert_eq!(BitFlags::<Wide>::from_value(all.to_value()), Ok(all));
}

#[test]
fn contains_is_has_flag() {
    let members = Member::query();
    let ids = query!(members.where_(|m| m.granted.contains(Write)).select(|m| m.id));
    let sql = ids.to_sql(&Postgres);
    assert_eq!(sql.sql, r#"SELECT "id" FROM "members" WHERE ("granted" & $1) = $2"#);
    assert_eq!(sql.params, [2, 2].map(Value::Int));
    assert_eq!(ids.to_sql(&MySql).sql, "SELECT `id` FROM `members` WHERE (`granted` & ?) = ?");
    assert_eq!(
        ids.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder),
        r#"SELECT "id" FROM "members" WHERE ("granted" & 2) = 2"#
    );

    let sql = query!(members.where_(|m| !m.granted.contains(Read | Share) || m.granted.intersects(Write | Delete)).select(|m| m.id)).to_sql(&Sqlite);
    assert_eq!(sql.sql, r#"SELECT "id" FROM "members" WHERE NOT ("granted" & ?) = ? OR ("granted" & ?) > ?"#);
    assert_eq!(sql.params, [33, 33, 6, 0].map(Value::Int));
}

#[test]
fn members_are_found_by_their_flags() {
    let db = open();
    assert_eq!(ids!(db, |m| m.granted.contains(Write)), [3, 4]);
    assert_eq!(ids!(db, |m| m.granted.contains(Read | Write)), [3, 4]);
    assert_eq!(ids!(db, |m| m.granted.contains(Write | Share)), [4]);
    assert_eq!(ids!(db, |m| !m.granted.contains(Write)), [1, 2]);
    // Every set holds no flag, also in .NET.
    assert_eq!(ids!(db, |m| m.granted.contains(Permissions::empty())), [1, 2, 3, 4]);
    assert_eq!(ids!(db, |m| m.granted.intersects(Write | Share)), [3, 4]);
    assert_eq!(ids!(db, |m| m.granted.is_empty()), [1]);
    assert_eq!(ids!(db, |m| m.granted == Permissions::from(Read)), [2]);
    assert_eq!(ids!(db, |m| m.granted != Read | Write), [1, 2, 4]);
    let sets = [Permissions::empty(), Read | Write];
    assert_eq!(ids!(db, |m| sets.contains(&m.granted)), [1, 3]);

    // A flag, or a set of them, that is a variable, or another column.
    let (flag, flags) = (Write, Read | Write);
    assert_eq!(ids!(db, |m| m.granted.contains(flag) && m.granted.contains(flags)), [3, 4]);
    assert_eq!(ids!(db, |m| m.requested.is_some() && m.granted.contains(m.requested.unwrap_or(Permissions::all()))), [4]);
    assert_eq!(ids!(db, |m| m.requested == Some(Delete | Share)), [3]);
    assert_eq!(ids!(db, |m| m.requested.unwrap_or(Permissions::empty()).contains(Read)), [1]);

    // The set of another member, and the others that have what a member has.
    assert_eq!(ids!(db, |m| m.granted.contains(db.member.where_(|o| o.id == 3).select(|o| o.granted).first())), [3, 4]);
    assert_eq!(ids!(db, |m| db.member.where_(|o| o.id != m.id && o.granted.contains(m.granted)).count() > 1), [1, 2]);

    assert_eq!(query!(db.member.order_by(|m| m.id).select(|m| (m.granted, m.granted & Write | Delete))).to_list().unwrap()[3], (Permissions::all(), Write | Delete));
    assert_eq!(query!(db.member.group_by(|m| m.granted & Read).order_by(|g| g.key()).select(|g| (g.key(), g.count()))).to_list().unwrap(), [(Permissions::empty(), 1), (Read.into(), 3)]);
}

#[test]
fn bits_of_an_integer_are_combined() {
    let db = open();
    assert_eq!(ids!(db, |m| m.mask & 4 != 0), [3, 4]);
    assert_eq!(ids!(db, |m| m.mask & 1 << 3 == 8), [4]);
    assert_eq!(ids!(db, |m| (m.mask | 1) == 7), [3]);
    assert_eq!(query!(db.member.order_by(|m| m.id).select(|m| m.mask + 1 & 3 | 8)).to_list().unwrap(), [9, 10, 11, 9]);

    // `&` and `|` bind alike on SQLite and not on MySQL, so each is in parentheses.
    let bits = query!(Member::query().select(|m| ((m.mask | 1) & 6, m.mask | 1 & 6, m.mask & 4 & 2)));
    assert_eq!(bits.to_sql(&MySql).sql, "SELECT (`mask` | ?) & ?, `mask` | ?, (`mask` & ?) & ? FROM `members`");
    let sql = bits.translate(&SeaQuery).to_string(sea_query::MysqlQueryBuilder);
    assert_eq!(sql, "SELECT (`mask` | 1) & 6, `mask` | 0, (`mask` & 4) & 2 FROM `members`");
}

#[test]
fn a_missing_set_holds_no_flag() {
    let db = open();
    let missing = |read: Vec<i64>| assert_eq!(read, [2]);
    let led = |read: Vec<i64>| assert_eq!(read, [1]);
    led(query!(db.team.left_join(&db.member, |t| t.leader_id, |m| m.id).where_(|(_, m)| m.granted.contains(Write)).select(|(t, _)| t.id)).to_list().unwrap());
    led(query!(db.team.left_join(&db.member, |t| t.leader_id, |m| m.id).where_(|(_, m)| m.granted.intersects(Write | Read)).select(|(t, _)| t.id)).to_list().unwrap());
    missing(query!(db.team.left_join(&db.member, |t| t.leader_id, |m| m.id).where_(|(_, m)| !m.granted.contains(Write)).select(|(t, _)| t.id)).to_list().unwrap());
    missing(query!(db.team.left_join(&db.member, |t| t.leader_id, |m| m.id).where_(|(_, m)| !m.granted.intersects(Write | Read)).select(|(t, _)| t.id)).to_list().unwrap());
}

#[test]
fn flags_are_set_and_cleared() {
    let db = open();
    let changed = query!(db.member.where_(|m| !m.granted.contains(Delete)).execute_update(|m| m.granted.set(m.granted | Delete))).unwrap();
    assert_eq!(changed, 3);
    query!(db.member.where_(|m| m.id > 2).execute_update(|m| m.granted.set(m.granted & !Read))).unwrap();
    let granted = query!(db.member.order_by(|m| m.id).select(|m| m.granted)).to_list().unwrap();
    assert_eq!(granted, [Delete.into(), Read | Delete, Write | Delete, Write | Delete | Share]);

    // A tracked entity: only the column that changed is written.
    let mut member = db.member.find(2).execute().unwrap().unwrap();
    member.granted.insert(Share);
    member.granted.remove(Read);
    db.member.update(&member);
    assert_eq!(db.source().pending_changes()[0].to_sql(&Sqlite).sql, r#"UPDATE "members" SET "granted" = ? WHERE "id" = ?"#);
    db.save_changes().unwrap();
    assert_eq!(number(&db, "SELECT granted FROM members WHERE id = 2"), 36);
}

#[test]
fn a_flag_that_the_enum_does_not_have_is_an_error() {
    let db = open();
    db.source().lock().execute_batch("UPDATE members SET granted = 9 WHERE id = 1").unwrap();
    let error = db.member.to_list().unwrap_err();
    assert!(matches!(&error, QueryError::Conversion { column: 1, found: Value::Int(9), .. }), "{error}");
    assert!(error.to_string().contains("Permission"), "{error}");
}

#[tokio::test]
async fn flags_on_an_async_connection() {
    let db = AsyncDb::new(SharedConnection::connect("sqlite::memory:").await.unwrap());
    db.ensure_created_async().await.unwrap();
    db.member.add_range(&members());
    db.save_changes_async().await.unwrap();
    let found = query!(db.member.where_(|m| m.granted.contains(Write)).order_by(|m| m.id)).to_list_async().await.unwrap();
    assert_eq!(found.iter().map(|member| member.granted).collect::<Vec<_>>(), [Read | Write, Permissions::all()]);
    query!(db.member.execute_update_async(|m| m.granted.set(m.granted | Share))).await.unwrap();
    assert_eq!(query!(db.member.where_(|m| m.granted.contains(Share))).count_async().await.unwrap(), 4);
}
