//! Random queries find on SQLite what the same code finds in memory, through both translators.
//! The seeds are fixed, so a failure repeats.

use linqrs::query::macro_support as sql;
use linqrs::query::{Entity, Expr, FromRow, IntoExpr, JoinOperand, QuerySource, Queryable, SeaQuery, SqlRows, Sqlite};
use linqrs::sql;
use rusqlite::Connection;

#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "items")]
struct Item {
    id: i64,
    size: Option<i64>,
    count: i64,
    name: Option<String>,
}

impl From<Item> for i64 {
    fn from(item: Item) -> Self {
        item.id
    }
}

/// Every mix of a few sizes, counts and names, the missing ones among them.
fn items() -> (Connection, Vec<Item>) {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, size INTEGER, count INTEGER NOT NULL, name TEXT)").unwrap();
    let mut items = Vec::new();
    for size in [Some(2), None, Some(0), Some(1)] {
        for name in [Some("y"), None, Some("x")] {
            for count in 0..2 {
                // Neither the ids nor the rows are in the order of another column.
                let id = (items.len() as i64 * 7) % 24 + 1;
                connection.execute("INSERT INTO items VALUES (?, ?, ?, ?)", rusqlite::params![id, size, count, name]).unwrap();
                items.push(Item { id, size, count, name: name.map(str::to_owned) });
            }
        }
    }
    (connection, items)
}

/// One query with its query filters, without the filter "Size", and without any, which is what
/// `ignore_query_filters` has to make of the first.
type Queries<E, R> = [Queryable<E, R>; 3];

fn assert_filters_are_ignored<E: QuerySource, R>([query, without_size, without_any]: &Queries<E, R>, text: &str) {
    assert_eq!(query.ignore_query_filters_named(["Size"]).model(), without_size.model(), "{text}");
    assert_eq!(query.ignore_query_filters().model(), without_any.model(), "{text}");
    assert_eq!(without_any.ignore_query_filters().model(), without_any.model(), "{text}");
}

/// The items, from their table or from SQL written by hand, which of them the query filters show, and
/// how the query was built.
fn source(random: &mut Random, items: &[Item]) -> (Queries<Item, Item>, Vec<Item>, String) {
    let (size, has_count, is_table) = (random.flip().then(|| random.below(3) as i64), random.flip(), random.flip());
    let build = |with_size: bool, with_count: bool| {
        let mut table = Item::query();
        if let Some(size) = size
            && with_size
        {
            table.has_query_filter("Size", |i| sql::ne(i.size.into_expr(), sql::value(&Some(size))));
        }
        if has_count && with_count {
            table.has_query_filter("Count", |i| sql::eq(i.count.into_expr(), sql::value(&1i64)));
        }
        if is_table { table } else { table.from_sql(sql!("SELECT name, id, count, size FROM items WHERE id > {}", 0)) }
    };
    let is_shown = |item: &&Item| size.is_none_or(|size| item.size != Some(size)) && (!has_count || item.count == 1);
    let log = format!("items(size != {size:?}, count == 1: {has_count}){}", if is_table { "" } else { ".from_sql(...)" });
    ([build(true, true), build(false, true), build(false, false)], items.iter().filter(is_shown).cloned().collect(), log)
}

/// A xorshift generator.
struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % end
    }

    fn flip(&mut self) -> bool {
        self.below(2) == 0
    }
}

type Columns = <Item as Entity>::Columns;

/// A nullable number, as an expression of a query and as a function.
#[derive(Debug, Clone)]
enum Number {
    Size,
    Count,
    Literal(Option<i64>),
    Add(Box<Number>, Box<Number>),
    OrZero(Box<Number>),
    If(Box<Condition>, Box<Number>, Box<Number>),
}

#[derive(Debug, Clone)]
enum Condition {
    Compare(u64, Number, Number),
    Named(Option<&'static str>),
    OneOf(Number, Vec<Option<i64>>),
    IsNone(Number),
    IsSome(Number),
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Not(Box<Condition>),
    If(Box<Condition>, Box<Condition>, Box<Condition>),
}

impl Number {
    fn random(random: &mut Random, depth: u32) -> Self {
        let inner = |random: &mut Random| Box::new(Number::random(random, depth - 1));
        match random.below(if depth == 0 { 5 } else { 8 }) {
            0 | 1 => Number::Size,
            2 => Number::Count,
            3 => Number::Literal(Some(random.below(3) as i64)),
            4 => Number::Literal(None),
            5 => Number::Add(inner(random), inner(random)),
            6 => Number::OrZero(inner(random)),
            _ => Number::If(Box::new(Condition::random(random, depth - 1)), inner(random), inner(random)),
        }
    }

    fn sql(&self, i: &Columns) -> Expr<Option<i64>> {
        match self {
            Number::Size => i.size.into_expr(),
            Number::Count => sql::some(i.count.into_expr()),
            Number::Literal(None) => sql::null(),
            Number::Literal(number) => sql::value(number),
            Number::Add(left, right) => sql::add(left.sql(i), right.sql(i)),
            Number::OrZero(number) => sql::some(sql::unwrap_or(number.sql(i), sql::value(&0i64))),
            Number::If(condition, then, otherwise) => sql::case(condition.sql(i), then.sql(i), otherwise.sql(i)),
        }
    }

    fn of(&self, item: &Item) -> Option<i64> {
        match self {
            Number::Size => item.size,
            Number::Count => Some(item.count),
            Number::Literal(number) => *number,
            Number::Add(left, right) => Some(left.of(item)? + right.of(item)?),
            Number::OrZero(number) => Some(number.of(item).unwrap_or(0)),
            Number::If(condition, then, otherwise) => if condition.holds(item) { then.of(item) } else { otherwise.of(item) },
        }
    }
}

impl Condition {
    fn random(random: &mut Random, depth: u32) -> Self {
        let number = |random: &mut Random| Number::random(random, depth.saturating_sub(1));
        let inner = |random: &mut Random| Box::new(Condition::random(random, depth - 1));
        match random.below(if depth == 0 { 7 } else { 13 }) {
            0..=2 => Condition::Compare(random.below(6), number(random), number(random)),
            3 => Condition::Named([None, Some("x"), Some("z")][random.below(3) as usize]),
            4 => {
                let candidates = (0..random.below(4)).map(|_| if random.below(4) == 0 { None } else { Some(random.below(3) as i64) }).collect();
                Condition::OneOf(number(random), candidates)
            }
            5 => Condition::IsNone(number(random)),
            6 => Condition::IsSome(number(random)),
            7 | 8 => Condition::And(inner(random), inner(random)),
            9 | 10 => Condition::Or(inner(random), inner(random)),
            11 => Condition::Not(inner(random)),
            _ => Condition::If(inner(random), inner(random), inner(random)),
        }
    }

    fn sql(&self, i: &Columns) -> Expr<bool> {
        match self {
            Condition::Compare(operator, left, right) => {
                let (left, right) = (left.sql(i), right.sql(i));
                match operator {
                    0 => sql::eq(left, right),
                    1 => sql::ne(left, right),
                    2 => sql::lt(left, right),
                    3 => sql::le(left, right),
                    4 => sql::gt(left, right),
                    _ => sql::ge(left, right),
                }
            }
            Condition::Named(name) => sql::ne(i.name.into_expr(), sql::value(name)),
            Condition::OneOf(number, candidates) => sql::is_in(number.sql(i), candidates),
            Condition::IsNone(number) => sql::is_none(number.sql(i)),
            Condition::IsSome(number) => sql::is_some(number.sql(i)),
            Condition::And(left, right) => sql::and(left.sql(i), right.sql(i)),
            Condition::Or(left, right) => sql::or(left.sql(i), right.sql(i)),
            Condition::Not(condition) => sql::not(condition.sql(i)),
            Condition::If(condition, then, otherwise) => sql::case(condition.sql(i), then.sql(i), otherwise.sql(i)),
        }
    }

    fn holds(&self, item: &Item) -> bool {
        match self {
            Condition::Compare(operator, left, right) => match (operator, left.of(item), right.of(item)) {
                (0, left, right) => left == right,
                (1, left, right) => left != right,
                (2, Some(left), Some(right)) => left < right,
                (3, Some(left), Some(right)) => left <= right,
                (4, Some(left), Some(right)) => left > right,
                (_, Some(left), Some(right)) => left >= right,
                // As in C#: in Rust, `None` comes before every number.
                _ => false,
            },
            Condition::Named(name) => item.name.as_deref() != *name,
            Condition::OneOf(number, candidates) => candidates.contains(&number.of(item)),
            Condition::IsNone(number) => number.of(item).is_none(),
            Condition::IsSome(number) => number.of(item).is_some(),
            Condition::And(left, right) => left.holds(item) && right.holds(item),
            Condition::Or(left, right) => left.holds(item) || right.holds(item),
            Condition::Not(condition) => !condition.holds(item),
            Condition::If(condition, then, otherwise) => if condition.holds(item) { then.holds(item) } else { otherwise.holds(item) },
        }
    }
}

#[test]
fn conditions_hold_for_the_same_rows() {
    let (connection, mut items) = items();
    items.sort_by_key(|item| item.id);
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    for _ in 0..1500 {
        let depth = 1 + random.below(3) as u32;
        let condition = Condition::random(&mut random, depth);
        let ([query, ..], items, _) = source(&mut random, &items);
        let holds: Vec<bool> = items.iter().map(|item| condition.holds(item)).collect();
        let ids: Vec<i64> = items.iter().filter(|item| condition.holds(item)).map(|item| item.id).collect();

        let found = query.where_(|i| condition.sql(i)).order_by(|i| i.id.into_expr()).select(|i| i.id.into_expr());
        assert_eq!(found.to_list_on(&connection).unwrap(), ids, "{condition:?}\n{}", found.to_sql(&Sqlite).sql);
        let text = found.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder);
        let by_sea_query: Vec<i64> = connection.prepare(&text).unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(by_sea_query, ids, "{condition:?}\n{text}");

        let read = query.order_by(|i| i.id.into_expr()).select(|i| condition.sql(i));
        assert_eq!(read.to_list_on(&connection).unwrap(), holds, "{condition:?}\n{}", read.to_sql(&Sqlite).sql);
        let all = query.all(|i| condition.sql(i));
        assert_eq!(all.execute_on(&connection).unwrap(), !holds.contains(&false), "{condition:?}\n{}", all.to_sql(&Sqlite).sql);
    }
}

/// A query, the rows it stands for, whether their order is known, and how it was built.
struct Chain<R> {
    queries: Queries<Item, R>,
    rows: Vec<Item>,
    is_ordered: bool,
    log: String,
}

impl<R> Chain<R> {
    /// Filters, sorts or pages the rows. Only sorted rows are paged, since any others have no
    /// first one.
    fn step(mut self, random: &mut Random) -> Self {
        match random.below(6) {
            0 | 1 => {
                let size = random.below(3) as i64;
                self.log += &format!(".where_(size != {size})");
                self.queries = self.queries.map(|query| query.where_(|i| sql::ne(i.size.into_expr(), sql::value(&Some(size)))));
                self.rows.retain(|item| item.size != Some(size));
            }
            2 | 3 => {
                let (by_size, reverse) = (random.flip(), random.flip());
                self.log += &format!(".order_by({}){}", if by_size { "size" } else { "name" }, if reverse { ".reverse()" } else { "" });
                if by_size {
                    self.rows.sort_by_key(|item| (item.size, item.id));
                } else {
                    self.rows.sort_by_key(|item| (item.name.clone(), item.id));
                }
                if reverse {
                    self.rows.reverse();
                }
                self.queries = self.queries.map(|query| {
                    let sorted = if by_size { query.order_by(|i| i.size.into_expr()) } else { query.order_by(|i| i.name.into_expr()) }.then_by(|i| i.id.into_expr());
                    let sorted = if reverse { sorted.reverse() } else { sorted };
                    // A filter keeps the order and gives the type of an unordered query back.
                    sorted.where_(|_| sql::value(&true))
                });
                self.is_ordered = true;
            }
            4 if self.is_ordered => {
                let count = random.below(6);
                self.log += &format!(".skip({count})");
                self.queries = self.queries.map(|query| query.skip(count));
                self.rows.drain(..self.rows.len().min(count as usize));
            }
            5 if self.is_ordered => {
                let count = random.below(24);
                self.log += &format!(".take({count})");
                self.queries = self.queries.map(|query| query.take(count));
                self.rows.truncate(count as usize);
            }
            _ => {}
        }
        self
    }

    /// Checks the rows, read as `project` reads them, and what aggregates make of them.
    fn check<T: Ord + std::fmt::Debug>(&self, connection: &Connection, project: impl Fn(&Item) -> T)
    where
        R: linqrs::query::FromRow + Into<T>,
    {
        let query = &self.queries[0];
        let text = format!("{}\n{}", self.log, query.to_sql(&Sqlite).sql);
        let mut found: Vec<T> = query.to_list_on(connection).unwrap_or_else(|error| panic!("{error}\n{text}")).into_iter().map(Into::into).collect();
        let mut expected: Vec<T> = self.rows.iter().map(project).collect();
        if !self.is_ordered {
            found.sort();
            expected.sort();
        }
        assert_eq!(found, expected, "{text}");
        assert_eq!(query.count().execute_on(connection).unwrap(), self.rows.len(), "{text}");
        assert_eq!(query.any().execute_on(connection).unwrap(), !self.rows.is_empty(), "{text}");
        assert_eq!(query.sum(|i| i.count.into_expr()).execute_on(connection).unwrap(), self.rows.iter().map(|item| item.count).sum::<i64>(), "{text}");
        assert_eq!(query.max(|i| i.size.into_expr()).execute_on(connection).unwrap().flatten(), self.rows.iter().filter_map(|item| item.size).max(), "{text}");
        assert_filters_are_ignored(&self.queries, &text);
    }
}

fn distinct(mut items: Vec<Item>) -> Vec<Item> {
    items.sort_by_key(|item| item.id);
    items.dedup();
    items
}

impl Chain<Item> {
    fn random(random: &mut Random, items: &[Item], may_nest: bool) -> Self {
        let (queries, rows, log) = source(random, items);
        let mut chain = Chain { queries, rows, is_ordered: false, log };
        for _ in 0..random.below(6) {
            chain = match random.below(8) {
                0 => {
                    chain.log += ".distinct()";
                    Chain {
                        queries: chain.queries.map(|query| query.distinct()),
                        rows: distinct(chain.rows),
                        is_ordered: false,
                        log: chain.log,
                    }
                }
                1 if may_nest => {
                    let other = Chain::random(random, items, false);
                    let (left, right) = (distinct(chain.rows.clone()), &other.rows);
                    let operator = random.below(4) as usize;
                    let rows = match operator {
                        0 => distinct([&left[..], right].concat()),
                        1 => [&chain.rows[..], right].concat(),
                        2 => left.into_iter().filter(|item| right.contains(item)).collect(),
                        _ => left.into_iter().filter(|item| !right.contains(item)).collect(),
                    };
                    let name = ["union", "concat", "intersect", "except"][operator];
                    let queries = std::array::from_fn(|index| {
                        let (query, other) = (&chain.queries[index], &other.queries[index]);
                        match operator {
                            0 => query.union(other),
                            1 => query.concat(other),
                            2 => query.intersect(other),
                            _ => query.except(other),
                        }
                    });
                    let log = format!("{}.{name}({})", chain.log, other.log);
                    Chain { queries, rows, is_ordered: false, log }
                }
                _ => chain.step(random),
            };
        }
        chain
    }
}

#[test]
fn chains_of_operators_return_the_same_rows() {
    let (connection, items) = items();
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    for _ in 0..1500 {
        let chain = Chain::random(&mut random, &items, true);
        chain.check(&connection, |item| item.id);

        // A projection in the middle of the chain changes what is read, not which rows.
        let mut chain = Chain {
            queries: chain.queries.map(|query| query.select(|i| (i.name.into_expr(), i.id.into_expr()))),
            rows: chain.rows,
            is_ordered: chain.is_ordered,
            log: chain.log + ".select((name, id))",
        };
        for _ in 0..random.below(4) {
            chain = chain.step(&mut random);
        }
        chain.check(&connection, |item| (item.name.clone(), item.id));

        let names = chain.queries[0].select(|i| i.name.into_expr()).distinct();
        let mut found = names.to_list_on(&connection).unwrap();
        let mut expected: Vec<_> = chain.rows.iter().map(|item| item.name.clone()).collect();
        found.sort();
        expected.sort();
        expected.dedup();
        assert_eq!(found, expected, "{}.select(name).distinct()", chain.log);
        for name in [None, Some("x"), Some("z")] {
            let contains = names.contains(&name);
            let expected = expected.iter().any(|found| found.as_deref() == name);
            assert_eq!(contains.execute_on(&connection).unwrap(), expected, "{}.contains({name:?})\n{}", chain.log, contains.to_sql(&Sqlite).sql);
        }
    }
}

/// A row that random joins read, from a table or from SQL that returns values.
trait Row: FromRow + Clone + PartialEq + std::fmt::Debug {
    type Source: QuerySource;

    fn numbers(&self) -> [Option<i64>; 2];

    /// The same two numbers, the id and the size, as expressions.
    fn columns(columns: &<Self::Source as QuerySource>::Columns) -> [Expr<Option<i64>>; 2];
}

impl Row for Item {
    type Source = Item;

    fn numbers(&self) -> [Option<i64>; 2] {
        [Some(self.id), self.size]
    }

    fn columns(i: &Columns) -> [Expr<Option<i64>>; 2] {
        [sql::some(i.id.into_expr()), i.size.into_expr()]
    }
}

type Numbers = (i64, Option<i64>);

impl Row for Numbers {
    type Source = SqlRows<Numbers>;

    fn numbers(&self) -> [Option<i64>; 2] {
        [Some(self.0), self.1]
    }

    fn columns((id, size): &<SqlRows<Numbers> as QuerySource>::Columns) -> [Expr<Option<i64>>; 2] {
        [sql::some(id.into_expr()), size.into_expr()]
    }
}

/// A side of a join: a query, the rows it stands for, and how it was built.
struct Side<R: Row> {
    queries: Queries<R::Source, R>,
    rows: Vec<R>,
    log: String,
}

impl Side<Item> {
    fn items(random: &mut Random, items: &[Item]) -> Self {
        let Chain { queries, rows, log, .. } = Chain::random(random, items, true);
        Side { queries, rows, log }
    }
}

impl Side<Numbers> {
    fn numbers(random: &mut Random, items: &[Item]) -> Self {
        let least = random.below(8) as i64;
        let mut query = sql!("SELECT id, size FROM items WHERE id > {least}").query::<Numbers>();
        let mut rows: Vec<Numbers> = items.iter().filter(|item| item.id > least).map(|item| (item.id, item.size)).collect();
        let mut log = format!("sql_query(id > {least})");
        for _ in 0..random.below(3) {
            match random.below(3) {
                0 => {
                    let size = random.below(3) as i64;
                    query = query.where_(|(_, found)| sql::ne(found.into_expr(), sql::value(&Some(size))));
                    rows.retain(|(_, found)| *found != Some(size));
                    log += &format!(".where_(size != {size})");
                }
                1 => {
                    let (skip, take) = (random.below(6), random.below(12));
                    query = query.order_by(|(id, _)| id.into_expr()).skip(skip).take(take).where_(|_| sql::value(&true));
                    rows.sort();
                    rows = rows.into_iter().skip(skip as usize).take(take as usize).collect();
                    log += &format!(".order_by(id).skip({skip}).take({take})");
                }
                _ => {
                    query = query.concat(&query);
                    rows.extend(rows.clone());
                    log += ".concat(itself)";
                }
            }
        }
        // SQL that returns values has no table whose filters it could apply.
        Side { queries: std::array::from_fn(|_| query.clone()), rows, log }
    }
}

/// A comparison of two numbers of a joined row, each from one of its sides or a literal.
#[derive(Debug)]
struct Comparison {
    operator: u64,
    operands: [Result<(usize, usize), Option<i64>>; 2],
    is_negated: bool,
}

impl Comparison {
    fn random(random: &mut Random) -> Self {
        let mut operand = || match random.below(6) {
            0 => Err(None),
            1 => Err(Some(random.below(3) as i64)),
            _ => Ok((random.below(2) as usize, random.below(2) as usize)),
        };
        let operands = [operand(), operand()];
        Self { operator: random.below(6), operands, is_negated: random.flip() }
    }

    fn sql(&self, sides: &[[Expr<Option<i64>>; 2]; 2]) -> Expr<bool> {
        let [left, right] = self.operands.map(|operand| match operand {
            Ok((side, column)) => sides[side][column].clone(),
            Err(None) => sql::null(),
            Err(number) => sql::value(&number),
        });
        let compared = match self.operator {
            0 => sql::eq(left, right),
            1 => sql::ne(left, right),
            2 => sql::lt(left, right),
            3 => sql::le(left, right),
            4 => sql::gt(left, right),
            _ => sql::ge(left, right),
        };
        if self.is_negated { sql::not(compared) } else { compared }
    }

    /// Both numbers of a side that has no row are `None`.
    fn holds(&self, sides: &[[Option<i64>; 2]; 2]) -> bool {
        let [left, right] = self.operands.map(|operand| operand.map_or_else(|number| number, |(side, column)| sides[side][column]));
        let compared = match (self.operator, left.zip(right)) {
            (0, _) => left == right,
            (1, _) => left != right,
            (2, Some((left, right))) => left < right,
            (3, Some((left, right))) => left <= right,
            (4, Some((left, right))) => left > right,
            (5, Some((left, right))) => left >= right,
            _ => false,
        };
        compared != self.is_negated
    }
}

/// The rows of a join, where `None` stands for a side without a match.
type Pairs<A, B> = Vec<(Option<A>, Option<B>)>;

fn check_join<A: Row, B: Row>(connection: &Connection, random: &mut Random, left: Side<A>, right: Side<B>)
where
    for<'a> &'a Queryable<B::Source, B>: JoinOperand<B::Source, B>,
{
    let (kind, key) = (random.below(4), random.below(2) as usize);
    let (first, second, is_and) = (Comparison::random(random), Comparison::random(random), random.flip());
    let name = ["join", "left_join", "right_join", "select_many"][kind as usize];
    let log = format!("{}.{name}({}) on {}, {first:?} {} {second:?}", left.log, right.log, ["id", "size"][key], if is_and { "&&" } else { "||" });

    let numbers = |pair: &(Option<A>, Option<B>)| [pair.0.as_ref().map_or([None; 2], A::numbers), pair.1.as_ref().map_or([None; 2], B::numbers)];
    // A key that is missing matches nothing, as in Entity Framework.
    let matches = |a: &A, b: &B| kind == 3 || (a.numbers()[key].is_some() && a.numbers()[key] == b.numbers()[key]);
    let mut expected: Pairs<A, B> = Vec::new();
    for a in &left.rows {
        let before = expected.len();
        expected.extend(right.rows.iter().filter(|b| matches(a, b)).map(|b| (Some(a.clone()), Some(b.clone()))));
        if kind == 1 && expected.len() == before {
            expected.push((Some(a.clone()), None));
        }
    }
    if kind == 2 {
        expected.extend(right.rows.iter().filter(|b| !left.rows.iter().any(|a| matches(a, b))).map(|b| (None, Some(b.clone()))));
    }
    expected.retain(|pair| {
        let sides = numbers(pair);
        if is_and { first.holds(&sides) && second.holds(&sides) } else { first.holds(&sides) || second.holds(&sides) }
    });
    expected.sort_by_key(numbers);

    let (outer_key, inner_key) = (|a: &<A::Source as QuerySource>::Columns| A::columns(a)[key].clone(), |b: &<B::Source as QuerySource>::Columns| B::columns(b)[key].clone());
    macro_rules! check {
        (|$left:ident, $right:ident| $joined:expr, $sides:expr) => {{
            let queries: Queries<_, _> = std::array::from_fn(|index| {
                let ($left, $right) = (&left.queries[index], &right.queries[index]);
                $joined.where_(|(a, b)| {
                    let sides = [A::columns(a), B::columns(b)];
                    if is_and { sql::and(first.sql(&sides), second.sql(&sides)) } else { sql::or(first.sql(&sides), second.sql(&sides)) }
                })
            });
            let joined = &queries[0];
            let text = format!("{log}\n{}", joined.to_sql(&Sqlite).sql);
            let mut found: Pairs<A, B> = joined.to_list_on(connection).unwrap_or_else(|error| panic!("{error}\n{text}")).into_iter().map($sides).collect();
            found.sort_by_key(numbers);
            assert_eq!(found, expected, "{text}");
            assert_eq!(joined.count().execute_on(connection).unwrap(), expected.len(), "{text}");
            assert_filters_are_ignored(&queries, &text);

            let text = joined.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder);
            let mut statement = connection.prepare(&text).unwrap_or_else(|error| panic!("{error}\n{log}\n{text}"));
            // The columns of the inner side follow those of the outer one, each with its two numbers first.
            let sides = statement.query_map([], |row| Ok([[row.get(0)?, row.get(1)?], [row.get(A::WIDTH)?, row.get(A::WIDTH + 1)?]]));
            let mut found: Vec<[[Option<i64>; 2]; 2]> = sides.unwrap().map(Result::unwrap).collect();
            found.sort();
            assert_eq!(found, expected.iter().map(numbers).collect::<Vec<_>>(), "{log}\n{text}");
        }};
    }
    match kind {
        0 => check!(|outer, inner| outer.join(inner, outer_key, inner_key), |(a, b)| (Some(a), Some(b))),
        1 => check!(|outer, inner| outer.left_join(inner, outer_key, inner_key), |(a, b)| (Some(a), b)),
        2 => check!(|outer, inner| outer.right_join(inner, outer_key, inner_key), |(a, b)| (a, Some(b))),
        _ => check!(|outer, inner| outer.select_many(inner), |(a, b)| (Some(a), Some(b))),
    }
}

#[test]
fn joins_return_the_same_pairs() {
    let (connection, items) = items();
    let mut random = Random(0xD1B5_4A32_D192_ED03);
    for _ in 0..500 {
        let (left, right) = (Side::items(&mut random, &items), Side::items(&mut random, &items));
        check_join(&connection, &mut random, left, right);
        let (left, right) = (Side::items(&mut random, &items), Side::numbers(&mut random, &items));
        check_join(&connection, &mut random, left, right);
        let (left, right) = (Side::numbers(&mut random, &items), Side::items(&mut random, &items));
        check_join(&connection, &mut random, left, right);
        let (left, right) = (Side::numbers(&mut random, &items), Side::numbers(&mut random, &items));
        check_join(&connection, &mut random, left, right);
    }
}
