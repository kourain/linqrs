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

#[test]
fn sequence_steps_to_the_inclusive_end() {
    assert_eq!(linqrs::sequence(1, 10, 3).to_vec(), [1, 4, 7, 10]);
    assert_eq!(linqrs::sequence(10, 1, -4).to_vec(), [10, 6, 2]);
    assert_eq!(linqrs::sequence(5, 5, 0).to_vec(), [5]);
    assert_eq!(linqrs::sequence(250u8, 255, 3).to_vec(), [250, 253]);
    assert_eq!(linqrs::sequence(0.0, 1.0, 0.5).to_vec(), [0.0, 0.5, 1.0]);
}

#[test]
#[should_panic(expected = "a positive sequence step needs start <= end_inclusive")]
fn sequence_rejects_a_step_away_from_the_end() {
    let _ = linqrs::sequence(5, 1, 1);
}

#[test]
fn infinite_sequence_stops_only_on_overflow() {
    assert_eq!(linqrs::infinite_sequence(2, 5).take(4).to_vec(), [2, 7, 12, 17]);
    assert_eq!(linqrs::infinite_sequence(i8::MAX - 2, 1).to_vec(), [125, 126, 127]);
}
