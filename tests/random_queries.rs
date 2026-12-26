//! Random queries find on SQLite what the same code finds in memory, through both translators.
//! The seeds are fixed, so a failure repeats.

use std::collections::HashSet;

use linqrs::query::macro_support::{self as sql, IterRows};
use linqrs::query::{Entity, Expr, FromRow, IntoExpr, JoinOperand, QuerySource, Queryable, SeaQuery, SqlRows, Sqlite};
use linqrs::sql;
use rusqlite::Connection;

/// The size of an item is also the id of its parent, which not every item has.
#[derive(Entity, Debug, Clone, PartialEq)]
#[entity(table = "items")]
struct Item {
    id: i64,
    #[entity(foreign_key = Item)]
    size: Option<i64>,
    count: i64,
    name: Option<String>,
    parent: Option<Box<Item>>,
    children: Vec<Item>,
}

impl Item {
    fn ancestor<'a>(&'a self, steps: u64, table: &'a [Item]) -> Option<&'a Item> {
        (0..steps).try_fold(self, |item, _| table.iter().find(|other| Some(other.id) == item.size))
    }
}

/// What `take` chooses of the ancestor that is so many steps from an item.
fn of_ancestor<R: sql::Through>(columns: &Columns, steps: u64, take: &dyn Fn(&Columns) -> R) -> R {
    if steps == 0 { take(columns) } else { sql::navigate(&columns.parent, |parent| of_ancestor(parent, steps - 1, take)) }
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
                items.push(Item { id, size, count, name: name.map(str::to_owned), parent: None, children: Vec::new() });
            }
        }
    }
    (connection, items)
}

/// One query with its query filters, without the filter "Size", and without any, which is what
/// `ignore_query_filters` has to make of the first.
type Queries<E, R> = [Queryable<E, R>; 3];

fn assert_filters_are_ignored<E: QuerySource, R>([query, without_size, without_any]: &Queries<E, R>, text: &str) {
    for (ignored, expected) in [(query.ignore_query_filters_named(["Size"]), without_size), (query.ignore_query_filters(), without_any), (without_any.ignore_query_filters(), without_any)] {
        if text.contains("Children") {
            // The query of a navigation has yet to receive its filters, and knows which ones to leave out.
            assert_eq!(ignored.to_sql(&Sqlite), expected.to_sql(&Sqlite), "{text}");
        } else {
            assert_eq!(ignored.model(), expected.model(), "{text}");
        }
    }
}

/// Which of the query filters "Size" and "Count" the tables have, in the order of [`Queries`].
const FILTERS: [[bool; 2]; 3] = [[true, true], [false, true], [false, false]];

/// The items, from their table or from SQL written by hand, and which of them the query filters show.
#[derive(Debug, Clone)]
struct Origin {
    size: Option<i64>,
    has_count: bool,
    is_table: bool,
}

impl Origin {
    fn random(random: &mut Random) -> Self {
        Self {
            size: random.flip().then(|| random.below(3) as i64),
            has_count: random.flip(),
            is_table: random.flip(),
        }
    }

    fn query(&self, [with_size, with_count]: [bool; 2]) -> Queryable<Item, Item> {
        let mut table = Item::query();
        if let Some(size) = self.size
            && with_size
        {
            table.has_query_filter("Size", |i| sql::ne(i.size.into_expr(), sql::value(&Some(size))));
        }
        if self.has_count && with_count {
            table.has_query_filter("Count", |i| sql::eq(i.count.into_expr(), sql::value(&1i64)));
        }
        if self.is_table { table } else { table.from_sql(sql!("SELECT name, id, count, size FROM items WHERE id > {}", 0)) }
    }

    fn shows(&self, item: &Item) -> bool {
        self.size.is_none_or(|size| item.size != Some(size)) && (!self.has_count || item.count == 1)
    }
}

/// The items of a random [`Origin`], and how the query was built.
fn source(random: &mut Random, items: &[Item]) -> (Queries<Item, Item>, Vec<Item>, String) {
    let origin = Origin::random(random);
    let log = format!("items(size != {:?}, count == 1: {}){}", origin.size, origin.has_count, if origin.is_table { "" } else { ".from_sql(...)" });
    (FILTERS.map(|filters| origin.query(filters)), items.iter().filter(|item| origin.shows(item)).cloned().collect(), log)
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

/// The columns that an expression uses: those of its own query, and of the queries around it.
struct Names<'a> {
    own: &'a Columns,
    outer: Option<&'a Names<'a>>,
    filters: [bool; 2],
}

impl<'a> Names<'a> {
    fn new(own: &'a Columns, filters: [bool; 2]) -> Self {
        Self { own, outer: None, filters }
    }

    fn inside(&'a self, own: &'a Columns) -> Self {
        Self { own, outer: Some(self), filters: self.filters }
    }
}

/// The row that an expression is about, those of the queries around it, and all rows of the table.
struct Place<'a> {
    own: &'a Item,
    outer: Option<&'a Place<'a>>,
    table: &'a [Item],
}

impl<'a> Place<'a> {
    fn new(own: &'a Item, table: &'a [Item]) -> Self {
        Self { own, outer: None, table }
    }

    fn inside(&'a self, own: &'a Item) -> Self {
        Self { own, outer: Some(self), table: self.table }
    }
}

/// How large a random expression gets: the operators in each other, and the subqueries in each other,
/// of which `around` are around it already.
#[derive(Clone, Copy)]
struct Limits {
    depth: u32,
    around: u32,
    inside: u32,
}

impl Limits {
    fn operators(depth: u32) -> Self {
        Self { depth, around: 0, inside: 0 }
    }

    fn operand(self) -> Self {
        Self { depth: self.depth.saturating_sub(1), ..self }
    }

    fn subquery(self) -> Self {
        Self {
            depth: self.depth.saturating_sub(1),
            around: self.around + 1,
            inside: self.inside - 1,
        }
    }
}

/// A step of a subquery after its source.
#[derive(Debug, Clone)]
enum Step {
    Where(Condition),
    /// A page in the order of the ids: whether it is the reverse one, and what it skips and takes.
    Page(bool, u64, u64),
    Distinct,
    /// One of the four set operators with another query.
    Combine(u64, Inner),
}

/// Where a query in an expression starts.
#[derive(Debug, Clone)]
enum Start {
    Items(Origin),
    /// The children of an ancestor of the item that one of the queries around is about.
    Children { level: usize, steps: u64 },
}

impl Start {
    fn random(random: &mut Random, around: u32) -> Self {
        if random.below(3) == 0 {
            Start::Children { level: random.below(around.into()) as usize, steps: random.below(2) }
        } else {
            Start::Items(Origin::random(random))
        }
    }
}

/// A query of the items in an expression of another one.
#[derive(Debug, Clone)]
struct Inner {
    start: Start,
    steps: Vec<Step>,
}

impl Inner {
    /// `limits` are those of its own expressions.
    fn random(random: &mut Random, limits: Limits, may_combine: bool) -> Box<Self> {
        let start = Start::random(random, limits.around);
        let mut steps = vec![Step::Where(Condition::random(random, limits))];
        for _ in 0..random.below(3) {
            steps.push(match random.below(6) {
                0 | 1 => Step::Where(Condition::random(random, limits.operand())),
                2 | 3 => Step::Page(random.flip(), random.below(3), random.below(9)),
                4 if may_combine => Step::Combine(random.below(4), *Inner::random(random, limits.operand(), false)),
                _ => Step::Distinct,
            });
        }
        Box::new(Self { start, steps })
    }

    fn query(&self, around: &Names<'_>) -> Queryable<Item, Item> {
        let query = match &self.start {
            Start::Items(origin) => origin.query(around.filters),
            Start::Children { level, steps } => {
                let owner = (0..*level).fold(around, |names, _| names.outer.unwrap());
                sql::related_rows(of_ancestor(owner.own, *steps, &|item| sql::related(&item.children)), *level)
            }
        };
        self.steps.iter().fold(query, |query, step| match step {
            Step::Where(condition) => query.where_(|i| condition.sql(&around.inside(i))),
            Step::Page(reverse, skip, take) => {
                let sorted = query.order_by(|i| i.id.into_expr());
                if *reverse { sorted.reverse() } else { sorted }.skip(*skip).take(*take)
            }
            Step::Distinct => query.distinct(),
            Step::Combine(operator, other) => {
                let other = other.query(around);
                match operator {
                    0 => query.union(other),
                    1 => query.concat(other),
                    2 => query.intersect(other),
                    _ => query.except(other),
                }
            }
        })
    }

    fn rows<'a>(&self, around: &Place<'a>) -> Vec<&'a Item> {
        let distinct = |rows: Vec<&'a Item>| {
            let mut ids = HashSet::new();
            rows.into_iter().filter(|item| ids.insert(item.id)).collect::<Vec<_>>()
        };
        let rows = match &self.start {
            Start::Items(origin) => around.table.iter().filter(|item| origin.shows(item)).collect(),
            Start::Children { level, steps } => {
                let owner = (0..*level).fold(around, |place, _| place.outer.unwrap());
                let owner = owner.own.ancestor(*steps, around.table).map(|owner| owner.id);
                around.table.iter().filter(|item| owner.is_some() && item.size == owner).collect()
            }
        };
        self.steps.iter().fold(rows, |mut rows: Vec<&'a Item>, step| match step {
            Step::Where(condition) => {
                rows.retain(|item| condition.holds(&around.inside(item)));
                rows
            }
            Step::Page(reverse, skip, take) => {
                rows.sort_by_key(|item| item.id);
                if *reverse {
                    rows.reverse();
                }
                rows.into_iter().skip(*skip as usize).take(*take as usize).collect()
            }
            Step::Distinct => distinct(rows),
            Step::Combine(operator, other) => {
                let other = other.rows(around);
                match operator {
                    0 => distinct([rows, other].concat()),
                    1 => [rows, other].concat(),
                    2 => distinct(rows).into_iter().filter(|item| other.contains(item)).collect(),
                    _ => distinct(rows).into_iter().filter(|item| !other.contains(item)).collect(),
                }
            }
        })
    }
}

/// How a subquery becomes one value.
#[derive(Debug, Clone, Copy)]
enum End {
    Count,
    Sum,
    Min,
    Max,
    First,
    DistinctCount,
}

/// A nullable number, as an expression of a query and as a function.
#[derive(Debug, Clone)]
enum Number {
    /// One of the query around this one.
    Outer(Box<Number>),
    /// One value of a subquery, from a number of each of its rows.
    Of(End, Box<Inner>, Box<Number>),
    /// How many pairs of rows of two subqueries have the same count, where one of the conditions holds.
    Pairs(Box<[Inner; 2]>, Box<[Condition; 2]>),
    Size,
    Count,
    /// The size or else the count of an ancestor.
    Ancestor(u64, bool),
    Literal(Option<i64>),
    Add(Box<Number>, Box<Number>),
    OrZero(Box<Number>),
    If(Box<Condition>, Box<Number>, Box<Number>),
}

/// A text, in letters of one case, since `LIKE` takes both for the same on SQLite.
#[derive(Debug, Clone)]
enum Text {
    Name,
    /// The name of an ancestor.
    Ancestor(u64),
    Literal(Option<&'static str>),
    Join(Box<Text>, Box<Text>),
    If(Box<Condition>, Box<Text>, Box<Text>),
}

impl Text {
    fn random(random: &mut Random, limits: Limits) -> Self {
        let inner = |random: &mut Random| Box::new(Text::random(random, limits.operand()));
        match random.below(if limits.depth == 0 { 5 } else { 8 }) {
            0 | 1 => Text::Name,
            2 => Text::Literal([None, Some("")][random.below(2) as usize]),
            3 => Text::Literal(["x", "y", "xy", "%", "_", "\\"].map(Some)[random.below(6) as usize]),
            4 => Text::Ancestor(1 + random.below(2)),
            5 | 6 => Text::Join(inner(random), inner(random)),
            _ => Text::If(Box::new(Condition::random(random, limits.operand())), inner(random), inner(random)),
        }
    }

    fn sql(&self, i: &Names<'_>) -> Expr<Option<String>> {
        match self {
            Text::Name => i.own.name.into_expr(),
            Text::Ancestor(steps) => of_ancestor(i.own, *steps, &|item| item.name.into_expr()),
            Text::Literal(None) => sql::null(),
            Text::Literal(text) => sql::value(text),
            Text::Join(left, right) => sql::add(left.sql(i), right.sql(i)),
            Text::If(condition, then, otherwise) => sql::case(condition.sql(i), then.sql(i), otherwise.sql(i)),
        }
    }

    fn of(&self, item: &Place<'_>) -> Option<String> {
        match self {
            Text::Name => item.own.name.clone(),
            Text::Ancestor(steps) => item.own.ancestor(*steps, item.table)?.name.clone(),
            Text::Literal(text) => text.map(str::to_owned),
            // As in C#, where `null` is an empty text for `+`.
            Text::Join(left, right) => Some(left.of(item).unwrap_or_default() + &right.of(item).unwrap_or_default()),
            Text::If(condition, then, otherwise) => if condition.holds(item) { then.of(item) } else { otherwise.of(item) },
        }
    }
}

#[derive(Debug, Clone)]
enum Condition {
    /// Whether two texts are equal, or are not.
    Same(bool, Text, Text),
    /// Whether the second text, or `x`, is in the first one, or `y`.
    Within(Text, Text),
    /// Whether the first text, or `y`, starts or else ends with the second one, or `x`.
    AtEnd(bool, Text, Text),
    Any(Box<Inner>),
    All(Box<Inner>, Box<Condition>),
    /// Whether a number is one of those of a subquery.
    Among(Number, Box<Inner>, Number),
    Compare(u64, Number, Number),
    Named(Option<&'static str>),
    OneOf(Number, Vec<Option<i64>>),
    IsNone(Number),
    IsSome(Number),
    /// Whether there is a parent of the item, or of its parent, or there is none.
    HasParent(u64, bool),
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Not(Box<Condition>),
    If(Box<Condition>, Box<Condition>, Box<Condition>),
}

impl Number {
    fn random(random: &mut Random, limits: Limits) -> Self {
        if limits.around > 0 && random.below(3) == 0 {
            let around = Limits { depth: limits.depth.min(1), around: limits.around - 1, inside: 0 };
            return Number::Outer(Box::new(Number::random(random, around)));
        }
        if limits.inside > 0 && random.below(3) == 0 {
            let limits = limits.subquery();
            let rows = Inner::random(random, limits, true);
            if random.below(8) == 0 {
                let conditions = [Condition::random(random, limits), Condition::random(random, limits)];
                return Number::Pairs(Box::new([*rows, *Inner::random(random, limits, false)]), Box::new(conditions));
            }
            let end = [End::Count, End::Sum, End::Min, End::Max, End::First, End::DistinctCount][random.below(6) as usize];
            // An aggregate needs a column of its own rows.
            let number = Number::Add(Box::new(Number::random(random, limits)), Box::new(Number::Count));
            return Number::Of(end, rows, Box::new(number));
        }
        let inner = |random: &mut Random| Box::new(Number::random(random, limits.operand()));
        match random.below(if limits.depth == 0 { 6 } else { 9 }) {
            0 | 1 => Number::Size,
            2 => Number::Count,
            3 => Number::Literal(Some(random.below(3) as i64)),
            4 => Number::Literal(None),
            5 => Number::Ancestor(1 + random.below(2), random.flip()),
            6 => Number::Add(inner(random), inner(random)),
            7 => Number::OrZero(inner(random)),
            _ => Number::If(Box::new(Condition::random(random, limits.operand())), inner(random), inner(random)),
        }
    }

    fn sql(&self, i: &Names<'_>) -> Expr<Option<i64>> {
        match self {
            Number::Outer(number) => sql::outer(number.sql(i.outer.unwrap())),
            Number::Of(end, rows, number) => {
                let (rows, number) = (rows.query(i), |j: &Columns| number.sql(&i.inside(j)));
                match end {
                    End::Count => sql::some(sql::value(&rows.long_count())),
                    End::Sum => sql::some(sql::value(&rows.sum(|j| sql::unwrap_or(number(j), sql::value(&0i64))))),
                    End::Min => sql::value(&rows.min(number)),
                    End::Max => sql::value(&rows.max(number)),
                    End::First => sql::value(&rows.order_by(|j| j.id.into_expr()).select(number).first_or_default()),
                    End::DistinctCount => sql::some(sql::value(&rows.select(number).distinct().long_count())),
                }
            }
            Number::Pairs(rows, conditions) => {
                let [left, right] = [&rows[0], &rows[1]].map(|rows| rows.query(i));
                let pairs = left.join(right, |a| a.count.into_expr(), |b| b.count.into_expr());
                let pairs = pairs.where_(|(a, b)| sql::or(conditions[0].sql(&i.inside(a)), conditions[1].sql(&i.inside(b))));
                sql::some(sql::value(&pairs.long_count()))
            }
            Number::Size => i.own.size.into_expr(),
            Number::Count => sql::some(i.own.count.into_expr()),
            Number::Ancestor(steps, true) => of_ancestor(i.own, *steps, &|item| item.size.into_expr()),
            Number::Ancestor(steps, false) => sql::some(of_ancestor(i.own, *steps, &|item| item.count.into_expr())),
            Number::Literal(None) => sql::null(),
            Number::Literal(number) => sql::value(number),
            Number::Add(left, right) => sql::add(left.sql(i), right.sql(i)),
            Number::OrZero(number) => sql::some(sql::unwrap_or(number.sql(i), sql::value(&0i64))),
            Number::If(condition, then, otherwise) => sql::case(condition.sql(i), then.sql(i), otherwise.sql(i)),
        }
    }

    fn of(&self, item: &Place<'_>) -> Option<i64> {
        match self {
            Number::Outer(number) => number.of(item.outer.unwrap()),
            Number::Of(end, rows, number) => {
                let mut rows = rows.rows(item);
                rows.sort_by_key(|item| item.id);
                let mut numbers = rows.iter().map(|inner| number.of(&item.inside(inner)));
                match end {
                    End::Count => Some(rows.len() as i64),
                    End::Sum => Some(numbers.map(Option::unwrap_or_default).sum()),
                    End::Min => numbers.flatten().min(),
                    End::Max => numbers.flatten().max(),
                    End::First => numbers.next().flatten(),
                    End::DistinctCount => Some(numbers.collect::<HashSet<_>>().len() as i64),
                }
            }
            Number::Pairs(rows, conditions) => {
                let [left, right] = [&rows[0], &rows[1]].map(|rows| rows.rows(item));
                let [on_left, on_right] = [(&left, &conditions[0]), (&right, &conditions[1])].map(|(rows, condition)| rows.iter().map(|inner| condition.holds(&item.inside(inner))).collect::<Vec<_>>());
                let pairs = left.iter().zip(on_left).map(|(a, holds)| right.iter().zip(&on_right).filter(|(b, or)| a.count == b.count && (holds || **or)).count());
                Some(pairs.sum::<usize>() as i64)
            }
            Number::Size => item.own.size,
            Number::Count => Some(item.own.count),
            Number::Ancestor(steps, true) => item.own.ancestor(*steps, item.table)?.size,
            Number::Ancestor(steps, false) => Some(item.own.ancestor(*steps, item.table)?.count),
            Number::Literal(number) => *number,
            Number::Add(left, right) => Some(left.of(item)? + right.of(item)?),
            Number::OrZero(number) => Some(number.of(item).unwrap_or(0)),
            Number::If(condition, then, otherwise) => if condition.holds(item) { then.of(item) } else { otherwise.of(item) },
        }
    }
}

impl Condition {
    fn random(random: &mut Random, limits: Limits) -> Self {
        if limits.inside > 0 && random.below(3) == 0 {
            let (own, limits) = (limits, limits.subquery());
            let rows = Inner::random(random, limits, true);
            return match random.below(3) {
                0 => Condition::Any(rows),
                1 => Condition::All(rows, Box::new(Condition::random(random, limits))),
                _ => Condition::Among(Number::random(random, own.operand()), rows, Number::random(random, limits)),
            };
        }
        let number = |random: &mut Random| Number::random(random, limits.operand());
        let inner = |random: &mut Random| Box::new(Condition::random(random, limits.operand()));
        if random.below(5) == 0 {
            let [left, right] = [Text::random(random, limits.operand()), Text::random(random, limits.operand())];
            return match random.below(4) {
                0 => Condition::Within(left, right),
                1 | 2 => Condition::AtEnd(random.flip(), left, right),
                _ => Condition::Same(random.flip(), left, right),
            };
        }
        match random.below(if limits.depth == 0 { 8 } else { 14 }) {
            0..=2 => Condition::Compare(random.below(6), number(random), number(random)),
            3 => Condition::Named([None, Some("x"), Some("z")][random.below(3) as usize]),
            4 => {
                let candidates = (0..random.below(4)).map(|_| if random.below(4) == 0 { None } else { Some(random.below(3) as i64) }).collect();
                Condition::OneOf(number(random), candidates)
            }
            5 => Condition::IsNone(number(random)),
            6 => Condition::IsSome(number(random)),
            7 => Condition::HasParent(random.below(2), random.flip()),
            8 | 9 => Condition::And(inner(random), inner(random)),
            10 | 11 => Condition::Or(inner(random), inner(random)),
            12 => Condition::Not(inner(random)),
            _ => Condition::If(inner(random), inner(random), inner(random)),
        }
    }

    fn sql(&self, i: &Names<'_>) -> Expr<bool> {
        match self {
            Condition::Same(true, left, right) => sql::eq(left.sql(i), right.sql(i)),
            Condition::Same(false, left, right) => sql::ne(left.sql(i), right.sql(i)),
            Condition::Within(text, part) => sql::contains(sql::unwrap_or(text.sql(i), sql::value("y")), sql::unwrap_or(part.sql(i), sql::value("x"))),
            Condition::AtEnd(is_start, text, part) => {
                let is_at_end = if *is_start { sql::starts_with } else { sql::ends_with };
                is_at_end(sql::unwrap_or(text.sql(i), sql::value("y")), sql::unwrap_or(part.sql(i), sql::value("x")))
            }
            Condition::Any(rows) => sql::value(&rows.query(i).any()),
            Condition::All(rows, condition) => sql::value(&rows.query(i).all(|j| condition.sql(&i.inside(j)))),
            Condition::Among(target, rows, number) => sql::is_in(target.sql(i), rows.query(i).select(|j| number.sql(&i.inside(j))).iter()),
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
            Condition::Named(name) => sql::ne(i.own.name.into_expr(), sql::value(name)),
            Condition::OneOf(number, candidates) => sql::is_in(number.sql(i), candidates),
            Condition::IsNone(number) => sql::is_none(number.sql(i)),
            Condition::IsSome(number) => sql::is_some(number.sql(i)),
            Condition::And(left, right) => sql::and(left.sql(i), right.sql(i)),
            Condition::HasParent(steps, true) => sql::is_some(of_ancestor(i.own, *steps, &|item| item.parent.into_expr())),
            Condition::HasParent(steps, false) => sql::eq(of_ancestor(i.own, *steps, &|item| item.parent.into_expr()), sql::null()),
            Condition::Or(left, right) => sql::or(left.sql(i), right.sql(i)),
            Condition::Not(condition) => sql::not(condition.sql(i)),
            Condition::If(condition, then, otherwise) => sql::case(condition.sql(i), then.sql(i), otherwise.sql(i)),
        }
    }

    fn holds(&self, item: &Place<'_>) -> bool {
        match self {
            Condition::Same(is_same, left, right) => (left.of(item) == right.of(item)) == *is_same,
            Condition::Within(text, part) => text.of(item).as_deref().unwrap_or("y").contains(part.of(item).as_deref().unwrap_or("x")),
            Condition::AtEnd(is_start, text, part) => {
                let (text, part) = (text.of(item).unwrap_or("y".into()), part.of(item).unwrap_or("x".into()));
                if *is_start { text.starts_with(&part) } else { text.ends_with(&part) }
            }
            Condition::Any(rows) => !rows.rows(item).is_empty(),
            Condition::All(rows, condition) => rows.rows(item).iter().all(|inner| condition.holds(&item.inside(inner))),
            Condition::Among(target, rows, number) => {
                let target = target.of(item);
                rows.rows(item).iter().any(|inner| number.of(&item.inside(inner)) == target)
            }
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
            Condition::Named(name) => item.own.name.as_deref() != *name,
            Condition::OneOf(number, candidates) => candidates.contains(&number.of(item)),
            Condition::IsNone(number) => number.of(item).is_none(),
            Condition::IsSome(number) => number.of(item).is_some(),
            Condition::And(left, right) => left.holds(item) && right.holds(item),
            Condition::HasParent(steps, has) => item.own.ancestor(steps + 1, item.table).is_some() == *has,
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
        let limits = Limits::operators(1 + random.below(3) as u32);
        let condition = Condition::random(&mut random, limits);
        let ([query, ..], shown, _) = source(&mut random, &items);
        let holds: Vec<bool> = shown.iter().map(|item| condition.holds(&Place::new(item, &items))).collect();
        let ids: Vec<i64> = shown.iter().zip(&holds).filter(|(_, holds)| **holds).map(|(item, _)| item.id).collect();
        let sql = |i: &Columns| condition.sql(&Names::new(i, FILTERS[0]));

        let found = query.where_(sql).order_by(|i| i.id.into_expr()).select(|i| i.id.into_expr());
        assert_eq!(found.to_list_on(&connection).unwrap(), ids, "{condition:?}\n{}", found.to_sql(&Sqlite).sql);
        let text = found.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder);
        let by_sea_query: Vec<i64> = connection.prepare(&text).unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(by_sea_query, ids, "{condition:?}\n{text}");

        let read = query.order_by(|i| i.id.into_expr()).select(sql);
        assert_eq!(read.to_list_on(&connection).unwrap(), holds, "{condition:?}\n{}", read.to_sql(&Sqlite).sql);
        let all = query.all(sql);
        assert_eq!(all.execute_on(&connection).unwrap(), !holds.contains(&false), "{condition:?}\n{}", all.to_sql(&Sqlite).sql);
    }
}

type Pair = (i64, Option<i64>);

/// The ids and numbers that both translators find.
fn pairs(connection: &Connection, query: &Queryable<Item, Pair>, log: &str) -> Vec<Pair> {
    let text = query.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder);
    let mut statement = connection.prepare(&text).unwrap_or_else(|error| panic!("{error}\n{log}\n{text}"));
    let by_sea_query: Vec<Pair> = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
    let found = query.to_list_on(connection).unwrap_or_else(|error| panic!("{error}\n{log}\n{}", query.to_sql(&Sqlite).sql));
    assert_eq!(found, by_sea_query, "{log}\n{}\n{text}", query.to_sql(&Sqlite).sql);
    found
}

#[test]
fn subqueries_find_the_same_values() {
    let (connection, mut items) = items();
    items.sort_by_key(|item| item.id);
    let mut random = Random(0x6A09_E667_F3BC_C909);
    for _ in 0..800 {
        let limits = Limits { depth: random.below(3) as u32, around: 0, inside: 1 + random.below(2) as u32 };
        let (origin, condition, number) = (Origin::random(&mut random), Condition::random(&mut random, limits), Number::random(&mut random, limits));
        let log = format!("{origin:?}\nwhere {condition:?}\nselect {number:?}");
        let values: Vec<Option<i64>> = items.iter().map(|item| number.of(&Place::new(item, &items))).collect();
        let holds: Vec<bool> = items.iter().map(|item| origin.shows(item) && condition.holds(&Place::new(item, &items))).collect();

        // As a condition, as a value and as a key to sort by, where 0 keeps a number from being the position of a column.
        let queries: Queries<Item, Pair> = FILTERS.map(|filters| {
            let number = |i: &Columns| number.sql(&Names::new(i, filters));
            let sorted = origin.query(filters).where_(|i| condition.sql(&Names::new(i, filters))).order_by(|i| sql::add(number(i), sql::value(&Some(0i64))));
            sorted.then_by(|i| i.id.into_expr()).select(|i| (i.id.into_expr(), number(i))).where_(|_| sql::value(&true))
        });
        let mut expected: Vec<Pair> = items.iter().zip(&values).zip(&holds).filter(|(_, holds)| **holds).map(|((item, value), _)| (item.id, *value)).collect();
        expected.sort_by_key(|(id, value)| (*value, *id));
        assert_eq!(pairs(&connection, &queries[0], &log), expected, "{log}\n{}", queries[0].to_sql(&Sqlite).sql);
        assert_filters_are_ignored(&queries, &log);

        // In a change, which reads the rows as they were before it.
        let rows = origin.query(FILTERS[0]).where_(|i| condition.sql(&Names::new(i, FILTERS[0])));
        connection.execute_batch("SAVEPOINT change").unwrap();
        let update = rows.to_update_sql(&Sqlite, |i| i.size.set(number.sql(&Names::new(i, FILTERS[0]))));
        let changed = rows.execute_update_on(&connection, |i| i.size.set(number.sql(&Names::new(i, FILTERS[0]))));
        assert_eq!(changed.unwrap_or_else(|error| panic!("{error}\n{log}\n{}", update.sql)), expected.len(), "{log}\n{}", update.sql);
        let sizes = Item::query().order_by(|i| i.id.into_expr()).select(|i| i.size.into_expr()).to_list_on(&connection).unwrap();
        let expected: Vec<Option<i64>> = items.iter().zip(&values).zip(&holds).map(|((item, value), holds)| if *holds { *value } else { item.size }).collect();
        assert_eq!(sizes, expected, "{log}\n{}", update.sql);
        connection.execute_batch("ROLLBACK TO change").unwrap();
        rows.execute_delete_on(&connection).unwrap();
        let ids = Item::query().order_by(|i| i.id.into_expr()).select(|i| i.id.into_expr()).to_list_on(&connection).unwrap();
        let expected: Vec<i64> = items.iter().zip(&holds).filter(|(_, holds)| !**holds).map(|(item, _)| item.id).collect();
        assert_eq!(ids, expected, "{log}\n{}", rows.to_delete_sql(&Sqlite).sql);
        connection.execute_batch("ROLLBACK TO change; RELEASE change").unwrap();
    }
}

#[test]
fn subqueries_of_joins_find_the_same_pairs() {
    let (connection, items) = items();
    let mut random = Random(0xBB67_AE85_84CA_A73B);
    for _ in 0..300 {
        let limits = Limits { depth: random.below(3) as u32, around: 0, inside: 1 };
        let [left, right] = [(); 2].map(|()| (Origin::random(&mut random), Condition::random(&mut random, limits)));
        let is_left_join = random.flip();
        let log = format!("{left:?}\nleft join: {is_left_join} {right:?}");
        let rows = |origin: &Origin| items.iter().filter(|item| origin.shows(item)).collect::<Vec<_>>();
        let holds = |(_, condition): &(Origin, Condition), item: &Item| condition.holds(&Place::new(item, &items));
        let mut expected = Vec::new();
        for a in rows(&left.0) {
            let matches: Vec<&Item> = rows(&right.0).into_iter().filter(|b| b.size.is_some() && b.size == a.size).collect();
            // Of a row without a match, only the condition on its own side is asked.
            expected.extend(matches.iter().filter(|b| holds(&left, a) || holds(&right, b)).map(|b| (a.id, Some(b.id))));
            if is_left_join && matches.is_empty() && holds(&left, a) {
                expected.push((a.id, None));
            }
        }
        expected.sort();

        let queries: [Vec<Pair>; 2] = std::array::from_fn(|by_sea_query| {
            let (outer, inner) = (left.0.query(FILTERS[0]), right.0.query(FILTERS[0]));
            let [on_left, on_right] = [&left.1, &right.1].map(|condition| move |i: &Columns| condition.sql(&Names::new(i, FILTERS[0])));
            macro_rules! ids {
                ($joined:expr, $id:expr) => {{
                    let found = $joined.where_(|(a, b)| sql::or(on_left(a), sql::and(sql::is_some(sql::some(b.id.into_expr())), on_right(b)))).select(|(a, b)| (a.id.into_expr(), $id(b.id.into_expr())));
                    if by_sea_query == 0 {
                        found.to_list_on(&connection).unwrap_or_else(|error| panic!("{error}\n{log}\n{}", found.to_sql(&Sqlite).sql))
                    } else {
                        let text = found.translate(&SeaQuery).to_string(sea_query::SqliteQueryBuilder);
                        let mut statement = connection.prepare(&text).unwrap_or_else(|error| panic!("{error}\n{log}\n{text}"));
                        statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
                    }
                }};
            }
            if is_left_join {
                ids!(outer.left_join(inner, |a| a.size.into_expr(), |b| b.size.into_expr()), sql::some)
            } else {
                ids!(outer.join(inner, |a| a.size.into_expr(), |b| b.size.into_expr()), sql::some)
            }
        });
        for mut found in queries {
            found.sort();
            assert_eq!(found, expected, "{log}");
        }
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
        match random.below(7) {
            // The parent of an item that a `select`, a page or a set operator let through is still known.
            6 => {
                let count = random.below(2) as i64;
                self.log += &format!(".where_(parent.count != {count})");
                self.queries = self.queries.map(|query| query.where_(|i| sql::ne(of_ancestor(i, 1, &|item| item.count.into_expr()), sql::value(&count))));
                let (_, items) = items();
                self.rows.retain(|item| item.ancestor(1, &items).is_none_or(|parent| parent.count != count));
            }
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

    /// The id and the size.
    fn numbers(&self) -> [Option<i64>; 2];

    /// The size of the parent, or for a row without one, a number after its size.
    fn parent(&self, items: &[Item]) -> Option<i64>;

    /// The same three numbers as expressions.
    fn columns(columns: &<Self::Source as QuerySource>::Columns) -> [Expr<Option<i64>>; 3];
}

impl Row for Item {
    type Source = Item;

    fn numbers(&self) -> [Option<i64>; 2] {
        [Some(self.id), self.size]
    }

    fn parent(&self, items: &[Item]) -> Option<i64> {
        self.ancestor(1, items)?.size
    }

    fn columns(i: &Columns) -> [Expr<Option<i64>>; 3] {
        [sql::some(i.id.into_expr()), i.size.into_expr(), of_ancestor(i, 1, &|item| item.size.into_expr())]
    }
}

type Numbers = (i64, Option<i64>);

impl Row for Numbers {
    type Source = SqlRows<Numbers>;

    fn numbers(&self) -> [Option<i64>; 2] {
        [Some(self.0), self.1]
    }

    fn parent(&self, _: &[Item]) -> Option<i64> {
        Some(self.1? + 1)
    }

    fn columns((id, size): &<SqlRows<Numbers> as QuerySource>::Columns) -> [Expr<Option<i64>>; 3] {
        [sql::some(id.into_expr()), size.into_expr(), sql::add(size.into_expr(), sql::value(&Some(1i64)))]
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
            _ => Ok((random.below(2) as usize, random.below(3) as usize)),
        };
        let operands = [operand(), operand()];
        Self { operator: random.below(6), operands, is_negated: random.flip() }
    }

    fn sql(&self, sides: &[[Expr<Option<i64>>; 3]; 2]) -> Expr<bool> {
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

    /// The numbers of a side that has no row are `None`.
    fn holds(&self, sides: &[[Option<i64>; 3]; 2]) -> bool {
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

fn check_join<A: Row, B: Row>((connection, items): &(Connection, Vec<Item>), random: &mut Random, left: Side<A>, right: Side<B>)
where
    for<'a> &'a Queryable<B::Source, B>: JoinOperand<B::Source, B>,
{
    let (kind, key) = (random.below(4), random.below(3) as usize);
    let (first, second, is_and) = (Comparison::random(random), Comparison::random(random), random.flip());
    let name = ["join", "left_join", "right_join", "select_many"][kind as usize];
    let log = format!("{}.{name}({}) on {}, {first:?} {} {second:?}", left.log, right.log, ["id", "size", "parent.size"][key], if is_and { "&&" } else { "||" });

    let numbers = |pair: &(Option<A>, Option<B>)| [pair.0.as_ref().map_or([None; 2], A::numbers), pair.1.as_ref().map_or([None; 2], B::numbers)];
    fn all<R: Row>(row: &R, items: &[Item]) -> [Option<i64>; 3] {
        let [id, size] = row.numbers();
        [id, size, row.parent(items)]
    }
    // A key that is missing matches nothing, as in Entity Framework.
    let matches = |a: &A, b: &B| kind == 3 || (all(a, items)[key].is_some() && all(a, items)[key] == all(b, items)[key]);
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
        let sides = [pair.0.as_ref().map_or([None; 3], |row| all(row, items)), pair.1.as_ref().map_or([None; 3], |row| all(row, items))];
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
    let table = items();
    let (mut random, items) = (Random(0xD1B5_4A32_D192_ED03), &table.1);
    for _ in 0..500 {
        let (left, right) = (Side::items(&mut random, items), Side::items(&mut random, items));
        check_join(&table, &mut random, left, right);
        let (left, right) = (Side::items(&mut random, items), Side::numbers(&mut random, items));
        check_join(&table, &mut random, left, right);
        let (left, right) = (Side::numbers(&mut random, items), Side::items(&mut random, items));
        check_join(&table, &mut random, left, right);
        let (left, right) = (Side::numbers(&mut random, items), Side::numbers(&mut random, items));
        check_join(&table, &mut random, left, right);
    }
}
