//! Sets of flags as columns, stored as their number, as Entity Framework stores an enum with
//! `[Flags]`.

use enumflags2::{BitFlag, BitFlags};

use super::expr::{BinaryOp, Node};
use super::macro_support::{Bits, Contains, PartOf, value};
use super::{Expr, FromValue, SqlValue, Value};

/// Stored as its number, an integer. A set of `u128` has none that a column holds, and a flag of
/// the highest bit of a `u64` panics when it is written, as a `u64` does.
impl<F: BitFlag> SqlValue<BitFlags<F>> for BitFlags<F>
where
    F::Numeric: SqlValue<F::Numeric>,
{
    fn to_value(&self) -> Value {
        self.bits().to_value()
    }
}

/// Reads the numbers of the flags that the enum has. An enum in .NET takes any number.
impl<F: BitFlag> FromValue for BitFlags<F>
where
    F::Numeric: FromValue + SqlValue<F::Numeric>,
{
    const SQL_TYPE: &'static str = F::Numeric::SQL_TYPE;

    const STORE: super::StoreType = F::Numeric::STORE;

    const SQL_ZERO: Option<&'static str> = F::Numeric::SQL_ZERO;

    fn from_value(value: Value) -> Result<Self, Value> {
        let bits = F::Numeric::from_value(value)?;
        BitFlags::from_bits(bits).map_err(|_| bits.to_value())
    }
}

impl<F: BitFlag> Bits for BitFlags<F> {}

/// `contains` as `HasFlag`: `(set & flags) = flags`.
impl<F: BitFlag> Contains for BitFlags<F> {
    fn contains(set: Node, flags: Node) -> Node {
        binary(BinaryOp::Eq, binary(BinaryOp::BitAnd, set, flags.clone()), flags)
    }

    fn empty() -> Value {
        Value::Int(0)
    }
}

/// One flag, or a set of them.
impl<F: BitFlag, V: Into<BitFlags<F>> + Copy> PartOf<BitFlags<F>> for V
where
    BitFlags<F>: SqlValue<BitFlags<F>>,
{
    fn part(&self) -> Expr<BitFlags<F>> {
        let flags: BitFlags<F> = (*self).into();
        value(&flags)
    }
}

/// `set.intersects(flags)`: `(set & flags) > 0`, which is false for a set that is missing, where
/// `<> 0` would hold.
pub fn intersects<F: BitFlag>(set: Expr<BitFlags<F>>, flags: Expr<BitFlags<F>>) -> Expr<bool> {
    let common = binary(BinaryOp::BitAnd, set.into_node(), flags.into_node());
    Expr::new(binary(BinaryOp::Gt, common, Node::Value(Value::Int(0))))
}

fn binary(op: BinaryOp, left: Node, right: Node) -> Node {
    Node::Binary(op, Box::new(left), Box::new(right))
}
