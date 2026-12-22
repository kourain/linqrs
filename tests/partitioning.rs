use linqrs::Linq;

#[test]
fn chunk_splits_with_short_tail() {
    assert_eq!((1..=5).chunk(2).to_vec(), [vec![1, 2], vec![3, 4], vec![5]]);
    assert!(linqrs::empty::<i32>().chunk(3).first().is_none());
}

#[test]
#[should_panic(expected = "chunk size must be greater than zero")]
fn chunk_rejects_zero_size() {
    let _ = (1..3).chunk(0);
}

#[test]
fn take_last_and_skip_last() {
    assert_eq!((1..=5).take_last(2).to_vec(), [4, 5]);
    assert_eq!((1..=2).take_last(5).to_vec(), [1, 2]);
    assert!((1..=5).take_last(0).to_vec().is_empty());

    assert_eq!((1..=5).skip_last(2).to_vec(), [1, 2, 3]);
    assert!((1..=2).skip_last(5).to_vec().is_empty());
    assert_eq!((1..=3).skip_last(0).to_vec(), [1, 2, 3]);
}

#[test]
fn concatenation_operators() {
    assert_eq!((1..=2).concat(5..=6).to_vec(), [1, 2, 5, 6]);
    assert_eq!((1..=2).append(3).prepend(0).to_vec(), [0, 1, 2, 3]);
    assert_eq!(linqrs::empty::<i32>().default_if_empty().to_vec(), [0]);
    assert_eq!(linqrs::empty::<i32>().default_if_empty_with(7).to_vec(), [7]);
    assert_eq!((1..=2).default_if_empty_with(7).to_vec(), [1, 2]);
}

#[test]
fn indexed_skip_and_take_while() {
    let values = [5, 4, 3, 10, 1];
    assert_eq!(values.iter().skip_while_indexed(|value, index| **value > index as i32 + 2).to_vec(), [&3, &10, &1]);
    assert_eq!(values.iter().take_while_indexed(|_, index| index < 2).to_vec(), [&5, &4]);
}

#[test]
fn take_range_accepts_every_range_form() {
    let values = || 0..10;
    assert_eq!(values().take_range(2..5).to_vec(), [2, 3, 4]);
    assert_eq!(values().take_range(2..=4).to_vec(), [2, 3, 4]);
    assert_eq!(values().take_range(8..).to_vec(), [8, 9]);
    assert_eq!(values().take_range(..2).to_vec(), [0, 1]);
    let (start, end) = (5, 2);
    assert!(values().take_range(start..end).to_vec().is_empty());
}
