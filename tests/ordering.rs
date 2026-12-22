use linqrs::Linq;

#[derive(Debug, Clone, PartialEq)]
struct Person {
    name: &'static str,
    age: u32,
}

fn people() -> Vec<Person> {
    vec![
        Person { name: "Lan", age: 30 },
        Person { name: "Binh", age: 25 },
        Person { name: "An", age: 30 },
        Person { name: "Chi", age: 25 },
    ]
}

#[test]
fn order_by_is_stable() {
    let names = people().into_iter().order_by(|person| person.age).select(|person| person.name).to_vec();
    assert_eq!(names, ["Binh", "Chi", "Lan", "An"]);
}

#[test]
fn then_by_breaks_ties() {
    let names = people()
        .into_iter()
        .order_by_descending(|person| person.age)
        .then_by(|person| person.name)
        .select(|person| person.name)
        .to_vec();
    assert_eq!(names, ["An", "Lan", "Binh", "Chi"]);

    let names = people()
        .into_iter()
        .order_by(|person| person.age)
        .then_by_descending(|person| person.name)
        .select(|person| person.name)
        .to_vec();
    assert_eq!(names, ["Chi", "Binh", "Lan", "An"]);
}

#[test]
fn then_by_after_partial_iteration_sorts_the_rest() {
    let mut ordered = people().into_iter().order_by(|person| person.age);
    assert_eq!(ordered.next().map(|person| person.name), Some("Binh"));
    let rest = ordered.then_by(|person| person.name).select(|person| person.name).to_vec();
    assert_eq!(rest, ["Chi", "An", "Lan"]);
}

#[test]
fn order_with_comparer_and_natural_order() {
    assert_eq!([3, 1, 2].into_iter().order().to_vec(), [1, 2, 3]);
    assert_eq!([3, 1, 2].into_iter().order_descending().to_vec(), [3, 2, 1]);
    let by_length = ["ccc", "a", "bb"].into_iter().order_with(|a, b| a.len().cmp(&b.len())).to_vec();
    assert_eq!(by_length, ["a", "bb", "ccc"]);
}

#[test]
fn sorting_is_deferred_until_first_element() {
    let mut calls = 0;
    let ordered = (0..3)
        .select(|value| {
            calls += 1;
            value
        })
        .order_descending();
    let size = ordered.size_hint();
    assert_eq!(size, (3, Some(3)));
    assert_eq!(ordered.to_vec(), [2, 1, 0]);
    assert_eq!(calls, 3);
}

#[test]
fn reverse_works_on_forward_only_iterators() {
    let forward_only = std::iter::successors(Some(1), |value| (*value < 4).then_some(value + 1));
    assert_eq!(forward_only.reverse().to_vec(), [4, 3, 2, 1]);
}

#[test]
fn shuffle_returns_a_permutation() {
    let shuffled = (0..100).shuffle().to_vec();
    assert_eq!(shuffled.len(), 100);
    assert_eq!(shuffled.iter().copied().order().to_vec(), (0..100).to_vec());
    let orders: std::collections::HashSet<Vec<i32>> = (0..20).map(|_| (0..10).shuffle().to_vec()).collect();
    assert!(orders.len() > 1, "twenty shuffles of ten elements were all equal");
    assert!(linqrs::empty::<i32>().shuffle().to_vec().is_empty());
}
