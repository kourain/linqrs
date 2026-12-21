use super::Queryable;

/// A struct mapped to a table. Implement it with `#[derive(Entity)]`.
pub trait Entity: Sized {
    /// The column handles that query closures receive.
    type Columns;

    const TABLE: &'static str;
    const COLUMNS: &'static [&'static str];

    fn columns() -> Self::Columns;

    /// Starts a query over the entity's table.
    fn query() -> Queryable<Self> {
        Queryable::new()
    }
}
