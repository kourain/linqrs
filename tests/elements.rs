use linqrs::{Linq, LinqError, LinqResult};

#[test]
fn first_and_last() {
    assert_eq!((1..4).first(), Ok(1));
    assert_eq!(linqrs::empty::<i32>().first(), Err(LinqError::NoElements));
    assert_eq!(linqrs::empty::<i32>().first_or_default(), 0);
    assert_eq!((1..4).last_or_default(), 3);
    assert_eq!(linqrs::empty::<String>().last_or_default(), "");
    assert_eq!((1..10).where_(|value| value % 4 == 0).first(), Ok(4));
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
    assert_eq!((10..13).element_at(1), Ok(11));
    assert_eq!((10..13).element_at(3), Err(LinqError::IndexOutOfRange));
    assert_eq!((10..13).element_at_or_default(3), 0);
    assert_eq!(LinqError::IndexOutOfRange.to_string(), "index was out of range of the sequence");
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
    assert_eq!([1, 2, 4].iter().average(), Ok(7.0 / 3.0));
    assert_eq!([1.5f32, 2.5].into_iter().average(), Ok(2.0));
    assert_eq!(linqrs::empty::<u64>().average(), Err(LinqError::NoElements));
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
    assert_eq!(values.into_iter().element_at_from_end(1), Ok(30));
    assert_eq!(values.into_iter().element_at_from_end(3), Ok(10));
    assert_eq!(values.into_iter().element_at_from_end(4), Err(LinqError::IndexOutOfRange));
    assert_eq!(values.into_iter().element_at_from_end(0), Err(LinqError::IndexOutOfRange));
    assert_eq!(linqrs::empty::<i32>().element_at_from_end(1), Err(LinqError::IndexOutOfRange));
    assert_eq!(values.into_iter().element_at_from_end(usize::MAX), Err(LinqError::IndexOutOfRange));
}

#[test]
fn smallest_and_largest() {
    assert_eq!([2, 1, 3].into_iter().min_(), Ok(1));
    assert_eq!([2, 3, 1].iter().max_(), Ok(&3));
    assert_eq!(linqrs::empty::<i32>().min_(), Err(LinqError::NoElements));
    assert_eq!(linqrs::empty::<i32>().max_(), Err(LinqError::NoElements));
    // Those of `Iterator` are still there beside them.
    assert_eq!(([2, 1, 3].into_iter().min(), [2, 1, 3].into_iter().max()), (Some(1), Some(3)));
}

#[test]
fn last_fails_without_elements() {
    assert_eq!((1..4).last_(), Ok(3));
    assert_eq!(linqrs::empty::<i32>().last_(), Err(LinqError::NoElements));
}

#[test]
fn smallest_and_largest_by_a_key() {
    let words = ["bb", "a", "cc", "d"];
    assert_eq!(words.into_iter().min_by_(|word| word.len()), Ok("a"));
    // The first of several, as in .NET, where `max_by_key` returns the last.
    assert_eq!(words.into_iter().max_by_(|word| word.len()), Ok("bb"));
    assert_eq!(words.into_iter().max_by_key(|word| word.len()), Some("cc"));
    assert_eq!(linqrs::empty::<&str>().min_by_(|word| word.len()), Err(LinqError::NoElements));
    assert_eq!(linqrs::empty::<&str>().max_by_(|word| word.len()), Err(LinqError::NoElements));
}

#[test]
fn largest_is_the_first_of_equal_ones() {
    let (one, other) = (String::from("a"), String::from("a"));
    assert!(std::ptr::eq([&one, &other].into_iter().max_().unwrap(), &one));
    assert!(std::ptr::eq([&one, &other].into_iter().min_().unwrap(), &one));
}

#[test]
fn reduce_fails_without_elements() {
    assert_eq!([10, 3, 2].into_iter().reduce_(|difference, value| difference - value), Ok(5));
    assert_eq!([7].into_iter().reduce_(|_, _| unreachable!()), Ok(7));
    assert_eq!(linqrs::empty::<i32>().reduce_(|sum, value| sum + value), Err(LinqError::NoElements));
}

#[test]
fn errors_go_through_the_question_mark() {
    fn spread(values: &[i32]) -> LinqResult<i32> {
        Ok(values.iter().max_()? - values.iter().min_()? + values.iter().first()? - values.iter().element_at(1)?)
    }
    assert_eq!(spread(&[5, 2, 9]), Ok(10));
    assert_eq!(spread(&[5]), Err(LinqError::IndexOutOfRange));
    assert_eq!(spread(&[]), Err(LinqError::NoElements));
}

#[test]
fn has_any_and_aggregate_with() {
    assert!([1].into_iter().has_any());
    assert!(!linqrs::empty::<i32>().has_any());
    let text = [1, 2, 3].into_iter().aggregate_with(0, |sum, value| sum + value, |sum| format!("sum={sum}"));
    assert_eq!(text, "sum=6");
}
