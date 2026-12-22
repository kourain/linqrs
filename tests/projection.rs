use linqrs::Linq;

#[test]
fn where_select_chain_matches_crate_example() {
    let names = ["Ana", "bob", "Cid", "dan"];
    let upper: Vec<String> = names
        .iter()
        .where_(|name| name.chars().next().is_some_and(char::is_uppercase))
        .order_by_descending(|name| name.len())
        .then_by(|name| **name)
        .select(|name| name.to_uppercase())
        .to_vec();
    assert_eq!(upper, ["ANA", "CID"]);
}

#[test]
fn indexed_operators_receive_positions() {
    let even_positions: Vec<char> = "abcde".chars().where_indexed(|_, index| index % 2 == 0).to_vec();
    assert_eq!(even_positions, ['a', 'c', 'e']);

    let labelled: Vec<String> = ["x", "y"].into_iter().select_indexed(|item, index| format!("{index}:{item}")).to_vec();
    assert_eq!(labelled, ["0:x", "1:y"]);
}

#[test]
fn select_many_flattens() {
    let words = vec!["ab", "cd"];
    let letters: String = words.into_iter().select_many(str::chars).collect();
    assert_eq!(letters, "abcd");
}

#[test]
fn iterator_methods_stay_unambiguous() {
    let numbers = [3, 1, 2];
    assert_eq!(numbers.iter().count(), 3);
    assert_eq!(numbers.iter().last(), Some(&2));
    assert_eq!(numbers.iter().skip(1).take(1).to_vec(), [&1]);
    assert_eq!(numbers.iter().max(), Some(&3));
}

#[test]
fn operators_are_lazy() {
    let mut calls = 0;
    let query = (0..10).select(|value| {
        calls += 1;
        value
    });
    let first_two = query.take(2).to_vec();
    assert_eq!(first_two, [0, 1]);
    assert_eq!(calls, 2);
}

#[test]
fn select_many_with_combines_each_element_with_its_items() {
    let owners = [("Lan", vec!["cat", "dog"]), ("Binh", vec![]), ("Chi", vec!["fish"])];
    let pets = owners.iter().select_many_with(|owner| owner.1.clone(), |owner, pet| format!("{}:{pet}", owner.0)).to_vec();
    assert_eq!(pets, ["Lan:cat", "Lan:dog", "Chi:fish"]);
}

#[test]
fn zip3_stops_at_the_shortest() {
    let triples = [1, 2, 3].into_iter().zip3(["a", "b"], [true, false, true]).to_vec();
    assert_eq!(triples, [(1, "a", true), (2, "b", false)]);
}
