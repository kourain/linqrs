//! Finds out which of some things are which of others, so that as little as possible is different.

/// How much is different. The first of these counts more than any number of the next one, and so on.
pub(crate) type Cost = [i64; 3];

/// More than all costs together, for two that are no pair.
const NONE: Cost = [1 << 40, 0, 0];
const MOST: Cost = [i64::MAX; 3];

fn sum(one: Cost, other: Cost) -> Cost {
    std::array::from_fn(|index| one[index] + other[index])
}

fn less(one: Cost, other: Cost) -> Cost {
    std::array::from_fn(|index| one[index] - other[index])
}

/// Pairs the ones with the others, each with one at most and as many as there are, so that the sum of the
/// costs is the least. Two that have no cost are no pair.
pub(crate) fn closest_pairs(ones: usize, others: usize, cost: impl Fn(usize, usize) -> Option<Cost>) -> Vec<(usize, usize)> {
    let order = |row: usize, column: usize| if ones <= others { (row, column) } else { (column, row) };
    let (rows, columns) = order(ones, others);
    let cost_of = |row: usize, column: usize| {
        let (one, other) = order(row, column);
        cost(one, other).unwrap_or(NONE)
    };
    let costs: Vec<Vec<Cost>> = (0..rows).map(|row| (0..columns).map(|column| cost_of(row, column)).collect()).collect();
    let pairs = columns_of(&costs, columns).into_iter().enumerate();
    pairs.filter(|&(row, column)| costs[row][column] != NONE).map(|(row, column)| order(row, column)).collect()
}

/// Gives each row of `costs` a column of its own, so that the sum is the least. There are not more rows than
/// `columns`. This is the Hungarian algorithm: it adds one row after the other, and lets those before it move
/// to other columns where that costs the least.
fn columns_of(costs: &[Vec<Cost>], columns: usize) -> Vec<usize> {
    // The rows and the columns are counted from 1. The row in the column 0 is the one that comes in. No cost is
    // less than what its row and its column have here together, and it is just that where a row has its column.
    let (mut of_rows, mut of_columns) = (vec![Cost::default(); costs.len() + 1], vec![Cost::default(); columns + 1]);
    let mut row_in = vec![0; columns + 1];
    for new in 1..=costs.len() {
        row_in[0] = new;
        let (mut least, mut before, mut is_seen) = (vec![MOST; columns + 1], vec![0; columns + 1], vec![false; columns + 1]);
        let mut column = 0;
        while row_in[column] != 0 {
            is_seen[column] = true;
            let row = row_in[column];
            let (mut next, mut step) = (0, MOST);
            for other in (1..=columns).filter(|&other| !is_seen[other]) {
                let more = less(costs[row - 1][other - 1], sum(of_rows[row], of_columns[other]));
                if more < least[other] {
                    (least[other], before[other]) = (more, column);
                }
                if least[other] < step {
                    (next, step) = (other, least[other]);
                }
            }
            for other in 0..=columns {
                if is_seen[other] {
                    of_rows[row_in[other]] = sum(of_rows[row_in[other]], step);
                    of_columns[other] = less(of_columns[other], step);
                } else {
                    least[other] = less(least[other], step);
                }
            }
            column = next;
        }
        while column != 0 {
            row_in[column] = row_in[before[column]];
            column = before[column];
        }
    }
    let mut found = vec![0; costs.len()];
    for (column, row) in row_in.into_iter().enumerate().skip(1).filter(|(_, row)| *row != 0) {
        found[row - 1] = column - 1;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The least sum of the costs of all the ways to pair as many as there are, after the number of these.
    fn least(costs: &[Vec<Option<Cost>>], columns: &mut Vec<bool>, row: usize) -> (i64, Cost) {
        if row == costs.len() {
            return (0, Cost::default());
        }
        let mut found = least(costs, columns, row + 1);
        for column in 0..columns.len() {
            if let Some(cost) = costs[row][column].filter(|_| !columns[column]) {
                columns[column] = true;
                let (pairs, rest) = least(costs, columns, row + 1);
                columns[column] = false;
                found = found.min((pairs - 1, sum(cost, rest)));
            }
        }
        found
    }

    #[test]
    fn the_closest_pairs_cost_the_least() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |end: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % end
        };
        for _ in 0..2000 {
            let (ones, others) = (below(6) as usize, below(6) as usize);
            let costs: Vec<Vec<Option<Cost>>> = (0..ones).map(|_| (0..others).map(|_| (below(5) != 0).then(|| std::array::from_fn(|_| below(4) as i64 - 1))).collect()).collect();
            let pairs = closest_pairs(ones, others, |one, other| costs[one][other]);
            for (index, (one, other)) in pairs.iter().enumerate() {
                assert!(pairs[..index].iter().all(|pair| pair.0 != *one && pair.1 != *other), "{pairs:?}");
            }
            let all = pairs.iter().map(|&(one, other)| costs[one][other].unwrap()).fold(Cost::default(), sum);
            assert_eq!((-(pairs.len() as i64), all), least(&costs, &mut vec![false; others], 0), "{costs:?}");
        }
    }
}
