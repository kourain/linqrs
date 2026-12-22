/// Numbers that [`Linq::average`](crate::Linq::average) can average.
pub trait Average {
    /// The number as an `f64`, which may round a large integer.
    ///
    /// ```no_run
    /// use linqrs::Average;
    ///
    /// assert_eq!(3u8.to_f64(), 3.0);
    /// ```
    fn to_f64(self) -> f64;
}

macro_rules! impl_average {
    ($($ty:ty),*) => {
        $(
            impl Average for $ty {
                fn to_f64(self) -> f64 {
                    self as f64
                }
            }

            impl Average for &$ty {
                fn to_f64(self) -> f64 {
                    *self as f64
                }
            }
        )*
    };
}

impl_average!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64);

/// Numbers that [`sequence`](crate::sequence) and
/// [`infinite_sequence`](crate::infinite_sequence) can step through, like `INumber<T>`.
pub trait Number: Copy + PartialOrd {
    const ZERO: Self;

    /// `self + step`, or `None` if it overflows.
    ///
    /// ```no_run
    /// use linqrs::Number;
    ///
    /// assert_eq!(250u8.checked_step(5), Some(255));
    /// assert_eq!(250u8.checked_step(6), None);
    /// ```
    fn checked_step(self, step: Self) -> Option<Self>;
}

macro_rules! impl_int_number {
    ($($ty:ty),*) => {
        $(
            impl Number for $ty {
                const ZERO: Self = 0;

                fn checked_step(self, step: Self) -> Option<Self> {
                    self.checked_add(step)
                }
            }
        )*
    };
}

impl_int_number!(i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize);

macro_rules! impl_float_number {
    ($($ty:ty),*) => {
        $(
            impl Number for $ty {
                const ZERO: Self = 0.0;

                fn checked_step(self, step: Self) -> Option<Self> {
                    let next = self + step;
                    next.is_finite().then_some(next)
                }
            }
        )*
    };
}

impl_float_number!(f32, f64);
