use linqrs::Linq;

#[test]
fn group_by_keeps_first_appearance_order() {
    let groups = ["apple", "avocado", "banana", "blueberry", "cherry", "apricot"]
        .into_iter()
        .group_by(|fruit| fruit.chars().next().unwrap())
        .to_vec();
    let summary: Vec<(char, Vec<&str>)> = groups.into_iter().map(|group| (*group.key(), group.elements().to_vec())).collect();
    assert_eq!(summary, [('a', vec!["apple", "avocado", "apricot"]), ('b', vec!["banana", "blueberry"]), ('c', vec!["cherry"]),]);
}

#[test]
fn grouping_can_be_consumed() {
    let group = (1..=4).group_by(|value| value % 2).first().unwrap();
    assert_eq!(group.len(), 2);
    let (key, elements) = group.into_parts();
    assert_eq!((key, elements), (1, vec![1, 3]));
}

#[test]
fn join_pairs_matching_keys_in_order() {
    let customers = [(1, "Lan"), (2, "Binh"), (3, "Chi")];
    let orders = [(10, 1), (11, 3), (12, 1)];
    let joined = customers
        .iter()
        .join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.1, order.0))
        .to_vec();
    assert_eq!(joined, [("Lan", 10), ("Lan", 12), ("Chi", 11)]);
}

#[test]
fn group_join_keeps_unmatched_outer_elements() {
    let customers = [(1, "Lan"), (2, "Binh")];
    let orders = [(10, 1), (12, 1)];
    let joined = customers
        .into_iter()
        .group_join(orders, |customer| customer.0, |order| order.1, |customer, orders| (customer.1, orders.len()))
        .to_vec();
    assert_eq!(joined, [("Lan", 2), ("Binh", 0)]);
}

#[test]
fn to_lookup_and_to_dictionary() {
    let lookup = (1..=5).to_lookup(|value| value % 2 == 0);
    assert_eq!(lookup[&true], [2, 4]);
    assert_eq!(lookup[&false], [1, 3, 5]);

    let dictionary = ["a", "bb"].into_iter().to_dictionary(|word| word.len(), str::to_uppercase).unwrap();
    assert_eq!(dictionary[&2], "BB");

    let duplicate = ["a", "b"].into_iter().to_dictionary(|word| word.len(), |word| word);
    assert_eq!(duplicate, Err(linqrs::LinqError::DuplicateKey));
}

#[test]
fn group_by_with_projects_elements() {
    let people = [("Lan", 30), ("Binh", 25), ("Chi", 30)];
    let groups: Vec<(i32, Vec<&str>)> = people
        .iter()
        .group_by_with(|person| person.1, |person| person.0)
        .map(|group| {
            let (key, names) = group.into_parts();
            (key, names)
        })
        .to_vec();
    assert_eq!(groups, [(30, vec!["Lan", "Chi"]), (25, vec!["Binh"])]);
}

#[test]
fn count_by_and_aggregate_by_keep_first_appearance_order() {
    let words = ["apple", "bean", "avocado", "corn", "banana"];
    let counts = words.iter().count_by(|word| word.chars().next().unwrap()).to_vec();
    assert_eq!(counts, [('a', 2), ('b', 2), ('c', 1)]);

    let lengths = words.iter().aggregate_by(|word| word.chars().next().unwrap(), 0, |total, word| total + word.len()).to_vec();
    assert_eq!(lengths, [('a', 12), ('b', 10), ('c', 4)]);
}

#[test]
fn left_and_right_join_keep_unmatched_elements() {
    let customers = [(1, "Lan"), (2, "Binh"), (3, "Chi")];
    let orders = [(10, 1), (11, 3), (12, 1), (13, 9)];

    let left = customers
        .iter()
        .left_join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.1, order.map(|order| order.0)))
        .to_vec();
    assert_eq!(left, [("Lan", Some(10)), ("Lan", Some(12)), ("Binh", None), ("Chi", Some(11))]);

    let right = customers
        .iter()
        .right_join(orders.iter(), |customer| customer.0, |order| order.1, |customer, order| (customer.map(|customer| customer.1), order.0))
        .to_vec();
    assert_eq!(right, [(Some("Lan"), 10), (Some("Chi"), 11), (Some("Lan"), 12), (None, 13)]);
}
