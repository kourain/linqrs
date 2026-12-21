/// Numbers that [`Linq::average`](crate::Linq::average) can average.
pub trait Average {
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
