use linqrs::Linq;

#[test]
fn range_counts_from_start() {
    assert_eq!(linqrs::range(5, 3).to_vec(), [5, 6, 7]);
    assert!(linqrs::range(5, 0).to_vec().is_empty());
    assert_eq!(linqrs::range(i32::MAX, 1).to_vec(), [i32::MAX]);
    assert_eq!(linqrs::range(-2, 3).reverse().to_vec(), [0, -1, -2]);
}

#[test]
#[should_panic(expected = "overflows")]
fn range_rejects_overflow() {
    let _ = linqrs::range(i32::MAX, 2);
}

#[test]
#[should_panic(expected = "negative")]
fn range_rejects_negative_count() {
    let _ = linqrs::range(0, -1);
}

#[test]
fn repeat_and_empty() {
    assert_eq!(linqrs::repeat("x", 3).to_vec(), ["x", "x", "x"]);
    assert_eq!(linqrs::empty::<u8>().count(), 0);
}
