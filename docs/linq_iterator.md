# LINQ on iterators

The trait `Linq` gives every Rust `Iterator` the operators of `System.Linq.Enumerable` in .NET 10. This page sets each .NET operator beside its Rust form, and says where the two differ and why. For queries that run in a database, see [Entity Framework style data access](ef.md).

```rust
use linqrs::Linq;

struct Person {
    id: i32,
    name: String,
    age: u32,
    city: String,
    tags: Vec<String>,
}

// people.Where(p => p.Age >= 18).OrderByDescending(p => p.Age).ThenBy(p => p.Name).Select(p => p.Name).ToList()
let names: Vec<&String> = people
    .iter()
    .where_(|p| p.age >= 18)
    .order_by_descending(|p| p.age)
    .then_by(|p| &p.name)
    .select(|p| &p.name)
    .to_vec();
```

The iterator operators are always there and need no Cargo feature. As in .NET, an operator that returns a sequence does nothing until the sequence is read. Those that need all elements, such as `order_by`, `group_by`, `reverse` and `take_last`, then read the whole source at once.

- [What is different everywhere](#what-is-different-everywhere)
- [Filtering and projection](#filtering-and-projection)
- [Partitioning](#partitioning)
- [Ordering](#ordering)
- [Grouping](#grouping)
- [Joining](#joining)
- [Sets](#sets)
- [Adding elements](#adding-elements)
- [One element](#one-element)
- [Counting and aggregation](#counting-and-aggregation)
- [Conversion](#conversion)
- [Generation](#generation)
- [What has no counterpart](#what-has-no-counterpart)

## What is different everywhere

| .NET | Rust | Reason |
| --- | --- | --- |
| An `IEnumerable<T>` can be read many times. | An iterator is read once, and each operator takes it over. Start again from the collection, with `people.iter()`. | An iterator holds its position. The collection hands out a new one each time. |
| A lambda gets the element. | `where_` and the closures that choose a key get a reference to it, and `select` gets the element itself. Numbers from `iter()` need `**`, as in `numbers.iter().where_(\|n\| **n > 3)`. | The operator still needs the element after it has asked for the key. |
| `First`, `Last`, `Single`, `ElementAt`, `Min`, `Max`, `MinBy`, `MaxBy`, `Average`, `Aggregate` without a start value, and `ToDictionary` throw. | They return a `LinqResult<T>`, which is a `Result<T, LinqError>`. The error is `NoElements`, `MoreThanOneElement`, `IndexOutOfRange` or `DuplicateKey`. | Rust has no exceptions. The caller sees what was wrong, passes it on with `?`, or turns it into an `Option` with `.ok()`. |
| `Last`, `Min`, `Max`, `MinBy`, `MaxBy`, `Aggregate(func)` | `last_`, `min_`, `max_`, `min_by_`, `max_by_`, `reduce_`, with an underscore. | `Iterator` has `last`, `min`, `max`, `min_by`, `max_by` and `reduce` already, which return an `Option`, and Rust does not let another trait replace them. |
| `default(T)` is `null` for a class or a `string`. | The `_or_default` operators return `T::default()`, which is `""` for a `String`. | Rust has no `null`. Use `first()` to tell a missing element from an empty one. |
| Overloads share one name. | They get a suffix: `_indexed` for a closure that also gets the index, `_with` for a given value or one more closure. | Rust has no overloads. |
| `First(p => ...)`, `Count(p => ...)` and others take a condition. | Put `where_` in front: `people.where_(\|p\| p.age > 30).first()`. | The same. |
| `IComparer<T>` | A closure that compares two elements, for `order_with` and `then_with`. | A closure needs no class. |
| `IEqualityComparer<T>` | A key that is equal where the elements count as equal, such as `p.name.to_lowercase()`, and the `_by` operators. | In Rust, equality belongs to the type, through `Eq` and `Hash`. |
| A key without a comparer fails when the query runs. | It does not compile: a key implements `Ord` to sort, and `Eq` and `Hash` to group, join or compare. | `f64` has neither, because of `NaN`: sort floats with `order_with(f64::total_cmp)`. |
| Strings sort by the rules of the current culture. | They sort by their bytes, so `"Zoe"` comes before `"adam"`. | Rust's standard library knows no cultures. `order_by(\|p\| p.name.to_lowercase())` ignores case. |

An array or a `Vec` has methods of its own named `first`, `contains`, `concat` and `join`. Call `iter()` first to get those of LINQ.

## Filtering and projection

In the tables, `people` and `orders` stand for `people.iter()` and `orders.iter()`, `numbers` for an iterator over `i32`, and `words` for one over `&str`. An `Order` has the fields `id`, `person_id` and `total`.

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.Where(p => p.Age >= 18)` | `people.where_(\|p\| p.age >= 18)` | `where` is a keyword in Rust. |
| `people.Where((_, i) => i % 2 == 0)` | `people.where_indexed(\|_, i\| i % 2 == 0)` | A name of its own instead of an overload. |
| `people.Select(p => p.Name)` | `people.select(\|p\| &p.name)` | The same. `&` borrows the name instead of copying it. |
| `people.Select((p, i) => $"{i}: {p.Name}")` | `people.select_indexed(\|p, i\| format!("{i}: {}", p.name))` | A name of its own. |
| `people.SelectMany(p => p.Tags)` | `people.select_many(\|p\| &p.tags)` | The same. |
| `people.SelectMany(p => p.Tags, (p, tag) => (p.Name, tag))` | `people.select_many_with(\|p\| &p.tags, \|p, tag\| (&p.name, tag))` | A name of its own. |
| `people.Index()` | `people.enumerate()` | `Iterator` has it already, under the Rust name. |
| `numbers.Zip(words)` | `numbers.zip(words)` | Part of `Iterator`. |
| `numbers.Zip(words, (n, w) => $"{n}{w}")` | `numbers.zip(words).select(\|(n, w)\| format!("{n}{w}"))` | `select` does the second step. |
| `numbers.Zip(words, people)` | `numbers.zip3(words, people)` | A name of its own. |

## Partitioning

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `numbers.Skip(2)`, `numbers.Take(2)` | `numbers.skip(2)`, `numbers.take(2)` | Part of `Iterator`. A count cannot be negative. |
| `numbers.SkipWhile(n => n < 3)`, `numbers.TakeWhile(n => n < 3)` | `numbers.skip_while(\|n\| *n < 3)`, `numbers.take_while(\|n\| *n < 3)` | Part of `Iterator`. |
| `numbers.SkipWhile((n, i) => n > i)`, `numbers.TakeWhile((n, i) => n > i)` | `numbers.skip_while_indexed(\|n, i\| *n > i as i32)`, `numbers.take_while_indexed(\|n, i\| *n > i as i32)` | Names of their own. The index is a `usize`, which Rust does not compare with an `i32` by itself. |
| `numbers.Take(2..5)` | `numbers.take_range(2..5)` | Ranges count from the start only, as those of Rust do. |
| `numbers.Take(^2..)`, `numbers.TakeLast(2)` | `numbers.take_last(2)` | The same. It reads the source to its end. |
| `numbers.Take(..^2)`, `numbers.SkipLast(2)` | `numbers.skip_last(2)` | The same. |
| `numbers.Chunk(3)` | `numbers.chunk(3)` | Each chunk is a `Vec`. A size of 0 panics, where .NET throws. |

## Ordering

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.OrderBy(p => p.Age)`, `people.OrderByDescending(p => p.Age)` | `people.order_by(\|p\| p.age)`, `people.order_by_descending(\|p\| p.age)` | The same. Elements with equal keys keep their order, as in .NET. |
| `people.OrderBy(p => p.City).ThenBy(p => p.Name)` | `people.order_by(\|p\| &p.city).then_by(\|p\| &p.name)` | The same. |
| `people.OrderBy(p => p.City).ThenByDescending(p => p.Age)` | `people.order_by(\|p\| &p.city).then_by_descending(\|p\| p.age)` | The same. |
| `numbers.Order()`, `numbers.OrderDescending()` | `numbers.order()`, `numbers.order_descending()` | The same. |
| `people.OrderBy(p => p, comparer)` | `people.order_with(\|a, b\| a.age.cmp(&b.age))` | The closure compares two elements. |
| `people.OrderBy(p => p.City).ThenBy(p => p, comparer)` | `people.order_by(\|p\| &p.city).then_with(\|a, b\| b.age.cmp(&a.age))` | The closure compares two elements. |
| `people.Reverse()` | `people.reverse()` | The same. `rev()` of the standard library needs no buffer, where the iterator has an end to start from. |
| `people.Shuffle()` | `people.shuffle()` | The same. It is not meant for cryptography. |

A key can borrow from the element when the iterator yields references, as `people.iter()` does. When it yields the elements themselves, as `people.into_iter()` does, the key must be a copy, such as `p.name.clone()`: the elements move while they are sorted, and Rust allows no reference to them.

## Grouping

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.GroupBy(p => p.City)` | `people.group_by(\|p\| &p.city)` | The groups come in the order of their first element, as in .NET. |
| `people.GroupBy(p => p.City, p => p.Name)` | `people.group_by_with(\|p\| &p.city, \|p\| &p.name)` | A name of its own. |
| `people.GroupBy(p => p.City, (city, g) => (city, g.Count()))` | `people.group_by(\|p\| &p.city).select(\|g\| (*g.key(), g.len()))` | `select` does the second step. |
| `people.GroupBy(p => p.City, StringComparer.OrdinalIgnoreCase)` | `people.group_by(\|p\| p.city.to_lowercase())` | The key says what counts as equal. |
| `people.CountBy(p => p.City)` | `people.count_by(\|p\| &p.city)` | Tuples instead of `KeyValuePair`. |
| `people.AggregateBy(p => p.City, 0u, (sum, p) => sum + p.Age)` | `people.aggregate_by(\|p\| &p.city, 0, \|sum, p\| sum + p.age)` | Tuples instead of `KeyValuePair`. The overload that makes the seed from the key is left out: use `group_by`. |

A group is a `Grouping<K, T>`, like `IGrouping<K, T>`: `key()` returns the key, `elements()` a slice of the elements and `len()` their number. A `for` loop reads the elements, and `into_parts()` takes the group apart into the key and a `Vec`.

## Joining

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.Join(orders, p => p.Id, o => o.PersonId, (p, o) => (p.Name, o.Total))` | `people.join(orders, \|p\| p.id, \|o\| o.person_id, \|p, o\| (&p.name, o.total))` | The last closure gets references, since one element can have several matches. |
| `people.LeftJoin(orders, p => p.Id, o => o.PersonId, (p, o) => (p.Name, o?.Total))` | `people.left_join(orders, \|p\| p.id, \|o\| o.person_id, \|p, o\| (&p.name, o.map(\|o\| o.total)))` | An element without a match gets `None` instead of `null`. |
| `people.RightJoin(orders, p => p.Id, o => o.PersonId, (p, o) => (p?.Name, o.Total))` | `people.right_join(orders, \|p\| p.id, \|o\| o.person_id, \|p, o\| (p.map(\|p\| &p.name), o.total))` | The same. |
| `people.GroupJoin(orders, p => p.Id, o => o.PersonId, (p, os) => (p.Name, os.Count()))` | `people.group_join(orders, \|p\| p.id, \|o\| o.person_id, \|p, os\| (&p.name, os.len()))` | The matches come as a slice. |

A key of the type `Option` that is `None` matches another `None`. In .NET, `null` keys match nothing. In Rust, `None == None` is true, and a join takes equality from the type. Leave such elements out first, with `where_(|p| p.boss_id.is_some())`.

## Sets

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `numbers.Distinct()` | `numbers.distinct()` | The elements implement `Clone`: the operator remembers a copy of each one, where .NET keeps a reference. For an iterator over references, a copy costs next to nothing. |
| `people.DistinctBy(p => p.City)` | `people.distinct_by(\|p\| &p.city)` | The same. |
| `numbers.Union([3, 4])` | `numbers.union([3, 4])` | The elements implement `Clone`. |
| `people.UnionBy(others, p => p.Id)` | `people.union_by(others, \|p\| p.id)` | The same. |
| `numbers.Intersect([3, 4])` | `numbers.intersect([3, 4])` | The same. |
| `people.IntersectBy([1, 2], p => p.Id)` | `people.intersect_by([1, 2], \|p\| p.id)` | The same: the second sequence holds keys. |
| `numbers.Except([3, 4])` | `numbers.except([3, 4])` | The elements implement `Clone`. |
| `people.ExceptBy([1, 2], p => p.Id)` | `people.except_by([1, 2], \|p\| p.id)` | The same: the second sequence holds keys. |

## Adding elements

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `numbers.Concat([3, 4])` | `numbers.concat([3, 4])` | The same as `chain` of the standard library. |
| `numbers.Append(5)`, `numbers.Prepend(0)` | `numbers.append(5)`, `numbers.prepend(0)` | The same. |
| `numbers.DefaultIfEmpty()` | `numbers.default_if_empty()` | The elements implement `Default`. |
| `numbers.DefaultIfEmpty(-1)` | `numbers.default_if_empty_with(-1)` | A name of its own. |

## One element

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.First()` | `people.first()` | `Err(NoElements)` instead of an exception. |
| `people.First(p => p.Age > 30)` | `people.where_(\|p\| p.age > 30).first()` | `where_` takes the condition. |
| `people.FirstOrDefault()` | `people.first().ok()` | `None` instead of `null`. |
| `numbers.FirstOrDefault()` | `numbers.first_or_default()` | `0` for a number, as in .NET. |
| `numbers.FirstOrDefault(-1)` | `numbers.first_or_default_with(-1)` | A name of its own. |
| `numbers.Last()` | `numbers.last_()` | `Err(NoElements)` instead of an exception. `last` of `Iterator` returns an `Option`. |
| `numbers.LastOrDefault()`, `numbers.LastOrDefault(-1)` | `numbers.last_or_default()`, `numbers.last_or_default_with(-1)` | A name of its own for the second one. |
| `numbers.Single()` | `numbers.single()` | `Err(NoElements)` or `Err(MoreThanOneElement)` instead of an exception. |
| `numbers.SingleOrDefault()`, `numbers.SingleOrDefault(-1)` | `numbers.single_or_default()`, `numbers.single_or_default_with(-1)` | A `LinqResult`, since a second element is still `Err(MoreThanOneElement)`. |
| `numbers.ElementAt(2)` | `numbers.element_at(2)` | `Err(IndexOutOfRange)` instead of an exception. |
| `numbers.ElementAt(^2)` | `numbers.element_at_from_end(2)` | Rust has no index from the end. `Err(IndexOutOfRange)` instead of an exception. |
| `numbers.ElementAtOrDefault(2)` | `numbers.element_at_or_default(2)` | The same. |

## Counting and aggregation

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `people.Any()` | `people.has_any()` | `any` of `Iterator` takes a condition, and Rust has no overload without one. |
| `people.Any(p => p.Age > 60)`, `people.All(p => p.Age > 17)` | `people.any(\|p\| p.age > 60)`, `people.all(\|p\| p.age > 17)` | Part of `Iterator`. |
| `people.Count()`, `people.LongCount()` | `people.count()` | Part of `Iterator`. It returns a `usize`, which has 64 bits on a 64-bit system, so one operator is enough. |
| `people.Count(p => p.Age > 60)` | `people.where_(\|p\| p.age > 60).count()` | `where_` takes the condition. |
| `numbers.Contains(3)` | `numbers.contains(&3)` | It takes a reference, as `contains` of a `Vec` does. |
| `numbers.SequenceEqual([1, 2])` | `numbers.sequence_equal([1, 2])` | The same. |
| `numbers.Sum()` | `numbers.sum::<i32>()` | Part of `Iterator`, which needs the type of the result. When it does not fit, .NET throws. Rust panics in a debug build and wraps around in a release build. |
| `people.Sum(p => p.Age)` | `people.select(\|p\| p.age).sum::<u32>()` | `select` chooses the value. |
| `numbers.Min()`, `numbers.Max()` | `numbers.min_()`, `numbers.max_()` | `Err(NoElements)` instead of an exception. `min` and `max` of `Iterator` return an `Option`. For floats, which have no `Ord`, use `reduce(f64::min)`. |
| `people.MinBy(p => p.Age)` | `people.min_by_(\|p\| p.age)` | `Err(NoElements)` instead of an exception, or of `null` for a class. `min_by_key` of `Iterator` returns an `Option`. |
| `people.MaxBy(p => p.Age)` | `people.max_by_(\|p\| p.age)` | The same as for `min_by_`. Of several largest elements, it returns the first, as in .NET, and `max_by_key` of `Iterator` the last. |
| `numbers.Average()` | `numbers.average()` | A `LinqResult<f64>` for every integer and float type, with `Err(NoElements)` instead of an exception. For another number type, such as a decimal, implement `linqrs::Average`. |
| `people.Average(p => p.Age)` | `people.select(\|p\| p.age).average()` | `select` chooses the value. |
| `numbers.Aggregate((a, b) => a * b)` | `numbers.reduce_(\|a, b\| a * b)` | `Err(NoElements)` instead of an exception. `reduce` of `Iterator` returns an `Option`. |
| `numbers.Aggregate(1, (a, b) => a * b)` | `numbers.aggregate(1, \|a, b\| a * b)` | The same as `fold`. |
| `numbers.Aggregate(0, (a, b) => a + b, sum => $"{sum}")` | `numbers.aggregate_with(0, \|a, b\| a + b, \|sum\| format!("{sum}"))` | A name of its own. |

## Conversion

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `numbers.ToList()` | `numbers.to_vec()`, `numbers.to_list()` | Two names for one operator, which returns a `Vec`. |
| `numbers.ToArray()` | `numbers.to_array()` | A `Box<[T]>`: the length of a Rust array is part of its type, and is not known here. |
| `numbers.ToHashSet()` | `numbers.to_hash_set()` | The same. |
| `people.ToDictionary(p => p.Id)` | `people.to_dictionary(\|p\| p.id, \|p\| p)` | Always two closures. A `HashMap`, or `DuplicateKey` instead of an exception. |
| `people.ToDictionary(p => p.Id, p => p.Name)` | `people.to_dictionary(\|p\| p.id, \|p\| &p.name)` | The same. |
| `people.ToLookup(p => p.City)` | `people.to_lookup(\|p\| &p.city)` | A `HashMap` of `Vec`s. Read it with `get(key)`: `lookup[key]` panics for a missing key, where a lookup in .NET returns an empty sequence. |

A `HashMap` has no order, and a different one on each run. For another collection, such as a `BTreeMap`, use `collect` of the standard library.

## Generation

| .NET | Rust | Difference and reason |
| --- | --- | --- |
| `Enumerable.Range(5, 3)` | `linqrs::range(5, 3)` | The same: three numbers from 5. The Rust range `5..8` does it too. |
| `Enumerable.Repeat("x", 3)` | `linqrs::repeat("x", 3)` | The value implements `Clone`. |
| `Enumerable.Empty<int>()` | `linqrs::empty::<i32>()` | The same. |
| `Enumerable.Sequence(1, 10, 3)` | `linqrs::sequence(1, 10, 3)` | The same: 1, 4, 7 and 10. |
| `Enumerable.InfiniteSequence(0, 5)` | `linqrs::infinite_sequence(0, 5)` | It ends before a number that its type cannot hold. |

`range` and `sequence` panic for the arguments for which .NET throws `ArgumentOutOfRangeException`, such as a negative count.

## What has no counterpart

| .NET | Instead | Reason |
| --- | --- | --- |
| `Cast<T>()`, `OfType<T>()` | `map`, or `filter_map` to leave out the variants of an enum that you do not want | The elements of a Rust iterator all have one type, which the compiler knows. |
| `AsEnumerable()` | Nothing: a [query](ef.md) returns a `Vec`, and `Linq` applies to its iterator | In C#, it ends the part of a query that runs in the database. Here, running the query does that. |
| `TryGetNonEnumeratedCount()` | `len()` of the collection, or `size_hint()` of the iterator | Rust has both already. |
| `AsParallel()` of PLINQ | `par_iter()` of the crate `rayon` | It is not part of `Enumerable`. |
| LINQ on `IAsyncEnumerable<T>` | `StreamExt` of the crate `futures`, also for the [streams of a query](ef.md#queries) | It is not part of `Enumerable`. |
