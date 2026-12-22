use super::{Expr, Node};

/// The result shape of [`Queryable::select`](super::Queryable::select): one expression or a
/// tuple of up to eight.
pub trait Projection {
    /// The Rust type of one row: the expression's type, or a tuple of them.
    type Output;

    /// The expressions of the select list, in order.
    ///
    /// ```no_run
    /// use linqrs::query::{Column, IntoExpr, Projection};
    ///
    /// let pair = (Column::<i64>::new("id").into_expr(), Column::<String>::new("name").into_expr());
    /// assert_eq!(pair.into_nodes().len(), 2);
    /// ```
    fn into_nodes(self) -> Vec<Node>;
}

impl<T> Projection for Expr<T> {
    type Output = T;

    fn into_nodes(self) -> Vec<Node> {
        vec![self.into_node()]
    }
}

macro_rules! impl_tuple {
    ($($name:ident),+) => {
        impl<$($name),+> Projection for ($(Expr<$name>,)+) {
            type Output = ($($name,)+);

            #[allow(non_snake_case)]
            fn into_nodes(self) -> Vec<Node> {
                let ($($name,)+) = self;
                vec![$($name.into_node()),+]
            }
        }
    };
}

impl_tuple!(A);
impl_tuple!(A, B);
impl_tuple!(A, B, C);
impl_tuple!(A, B, C, D);
impl_tuple!(A, B, C, D, E);
impl_tuple!(A, B, C, D, E, F);
impl_tuple!(A, B, C, D, E, F, G);
impl_tuple!(A, B, C, D, E, F, G, H);
