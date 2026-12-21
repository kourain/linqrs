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
