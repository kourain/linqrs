//! The navigations without `Option`, such as `blog: Blog`: every query that returns the entity joins
//! their rows, like a navigation with `AutoInclude()` in Entity Framework.

use super::entity::EntityValues;
use super::joins::Hop;
use super::navigation::Link;
use super::Value;
#[cfg(feature = "sql")]
use super::{Node, joins::column};

/// A navigation without `Option`, for [`Entity::REQUIRED`](super::Entity::REQUIRED).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Required {
    pub(crate) hop: Hop,
    /// The navigations without `Option` of the related entity.
    pub(crate) required: &'static [Required],
}

impl Required {
    /// The navigation to `T` in `E`, by the foreign key with `field`.
    pub const fn new<E: EntityValues, T: EntityValues>(field: Option<&str>) -> Self {
        Required {
            hop: Hop::new::<E, T>(Link::to_required::<E, T>(field), false),
            required: T::REQUIRED,
        }
    }

    /// How many columns its rows add to those of the entity.
    fn width(&self) -> usize {
        self.hop.columns.len() + self.required.iter().map(Required::width).sum::<usize>()
    }
}

/// Where the columns of the navigation at `index` of `required` begin in a row, which has the `own`
/// columns of the entity first.
pub(crate) fn offset(own: usize, required: &[Required], index: usize) -> usize {
    own + required[..index].iter().map(Required::width).sum::<usize>()
}

/// Whether `row`, of an outer join, has no entity with `own` columns, or not every row that the entity
/// requires.
pub(crate) fn is_missing(row: &[Value], own: usize, required: &[Required]) -> bool {
    let is_null = |columns: &[Value]| columns.iter().all(|value| *value == Value::Null);
    row.get(..own).is_some_and(is_null)
        || (0..required.len()).any(|index| {
            let row = row.get(offset(own, required, index)..).unwrap_or_default();
            is_missing(row, required[index].hop.columns.len(), required[index].required)
        })
}

/// The columns that a query of one table returns after [`QueryModel::with_required`]: the `own` ones
/// of the entity and those of the rows it requires, in the order in which they are joined.
///
/// [`QueryModel::with_required`]: super::QueryModel::with_required
#[cfg(feature = "sql")]
pub(crate) fn columns_of(own: &'static [&'static str], required: &'static [Required]) -> Vec<Node> {
    fn collect(required: &'static [Required], tables: &mut Vec<&'static [&'static str]>) {
        for navigation in required {
            tables.push(navigation.hop.columns);
            collect(navigation.required, tables);
        }
    }

    let mut tables = vec![own];
    collect(required, &mut tables);
    let is_alone = tables.len() == 1;
    let positions = (0u8..).map(|position| (!is_alone).then_some(position));
    tables.iter().zip(positions).flat_map(|(columns, table)| columns.iter().map(move |name| column(name, table))).collect()
}
