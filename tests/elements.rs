use linqrs::{Linq, LinqError};

#[test]
fn first_and_last() {
    assert_eq!((1..4).first(), Some(1));
    assert_eq!(linqrs::empty::<i32>().first(), None);
    assert_eq!(linqrs::empty::<i32>().first_or_default(), 0);
    assert_eq!((1..4).last_or_default(), 3);
    assert_eq!(linqrs::empty::<String>().last_or_default(), "");
    assert_eq!((1..10).where_(|value| value % 4 == 0).first(), Some(4));
}

#[test]
fn single_reports_empty_and_multiple() {
    assert_eq!([5].into_iter().single(), Ok(5));
    assert_eq!(linqrs::empty::<i32>().single(), Err(LinqError::NoElements));
    assert_eq!((1..3).single(), Err(LinqError::MoreThanOneElement));
    assert_eq!(linqrs::empty::<i32>().single_or_default(), Ok(0));
    assert_eq!((1..3).single_or_default(), Err(LinqError::MoreThanOneElement));
    assert_eq!(LinqError::MoreThanOneElement.to_string(), "sequence contains more than one element");
}

#[test]
fn element_at() {
    assert_eq!((10..13).element_at(1), Some(11));
    assert_eq!((10..13).element_at(3), None);
    assert_eq!((10..13).element_at_or_default(3), 0);
}

#[test]
fn contains_accepts_borrowed_values() {
    let numbers = [1, 2, 3];
    assert!(numbers.iter().contains(&2));
    assert!(!numbers.iter().contains(&4));
    let words = ["a".to_string(), "b".to_string()];
    assert!(words.into_iter().contains("b"));
}

#[test]
fn aggregation() {
    assert_eq!((1..=4).aggregate(String::new(), |text, value| text + &value.to_string()), "1234");
    assert_eq!([1, 2, 4].iter().average(), Some(7.0 / 3.0));
    assert_eq!([1.5f32, 2.5].into_iter().average(), Some(2.0));
    assert_eq!(linqrs::empty::<u64>().average(), None);
    assert!([1, 2].iter().sequence_equal(&[1, 2]));
    assert!(![1, 2].iter().sequence_equal(&[1]));
}

#[test]
fn conversions() {
    assert_eq!((1..4).to_array().as_ref(), [1, 2, 3]);
}

#[test]
fn to_list_is_an_alias_of_to_vec() {
    assert_eq!((1..4).to_list(), (1..4).to_vec());
}

#[test]
fn defaults_given_explicitly() {
    assert_eq!(linqrs::empty::<i32>().first_or_default_with(7), 7);
    assert_eq!([1, 2].into_iter().first_or_default_with(7), 1);
    assert_eq!(linqrs::empty::<i32>().last_or_default_with(7), 7);
    assert_eq!([1, 2].into_iter().last_or_default_with(7), 2);
    assert_eq!(linqrs::empty::<i32>().single_or_default_with(7), Ok(7));
    assert_eq!([1, 2].into_iter().single_or_default_with(7), Err(LinqError::MoreThanOneElement));
}

#[test]
fn element_at_from_end_counts_like_a_hat_index() {
    let values = [10, 20, 30];
    assert_eq!(values.into_iter().element_at_from_end(1), Some(30));
    assert_eq!(values.into_iter().element_at_from_end(3), Some(10));
    assert_eq!(values.into_iter().element_at_from_end(4), None);
    assert_eq!(values.into_iter().element_at_from_end(0), None);
}

#[test]
fn has_any_and_aggregate_with() {
    assert!([1].into_iter().has_any());
    assert!(!linqrs::empty::<i32>().has_any());
    let text = [1, 2, 3].into_iter().aggregate_with(0, |sum, value| sum + value, |sum| format!("sum={sum}"));
    assert_eq!(text, "sum=6");
}
