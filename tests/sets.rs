use linqrs::Linq;

#[test]
fn distinct_keeps_first_occurrence() {
    assert_eq!([3, 1, 3, 2, 1].into_iter().distinct().to_vec(), [3, 1, 2]);
    let by_length = ["aa", "b", "cc", "d"].into_iter().distinct_by(|word| word.len()).to_vec();
    assert_eq!(by_length, ["aa", "b"]);
}

#[test]
fn union_intersect_except() {
    assert_eq!([1, 2, 2].into_iter().union([2, 3, 1, 4]).to_vec(), [1, 2, 3, 4]);
    assert_eq!([1, 2, 2, 3, 4].into_iter().intersect([4, 2, 9]).to_vec(), [2, 4]);
    assert_eq!([1, 2, 2, 3, 4].into_iter().except([4, 9]).to_vec(), [1, 2, 3]);
}

#[test]
fn to_hash_set_collects_distinct_values() {
    let set = [1, 1, 2].into_iter().to_hash_set();
    assert_eq!(set.len(), 2);
}
