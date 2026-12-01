use crate::{FloatMatchMode, Result, ScanMode, ScanQuery, ValueType, invalid};
use std::cmp::Ordering;

pub(crate) fn number(ty: ValueType, bytes: &[u8]) -> f64 {
    if ty == ValueType::F32 {
        f32::from_le_bytes(bytes.try_into().expect("validated width")) as f64
    } else {
        f64::from_le_bytes(bytes.try_into().expect("validated width"))
    }
}
fn integer(ty: ValueType, bytes: &[u8]) -> i128 {
    let mut raw = [0; 8];
    raw[..bytes.len()].copy_from_slice(bytes);
    let raw = u64::from_le_bytes(raw);
    if matches!(
        ty,
        ValueType::I8 | ValueType::I16 | ValueType::I32 | ValueType::I64
    ) {
        let shift = 64 - bytes.len() * 8;
        ((raw << shift) as i64 >> shift) as i128
    } else {
        raw as i128
    }
}
pub(crate) fn delta_matches(
    ty: ValueType,
    current: &[u8],
    previous: &[u8],
    delta: &[u8],
    decrease: bool,
    epsilon: f64,
) -> bool {
    if matches!(ty, ValueType::F32 | ValueType::F64) {
        let amount = number(ty, delta) * if decrease { -1.0 } else { 1.0 };
        let expected = number(ty, previous) + amount;
        let expected = if ty == ValueType::F32 {
            (expected as f32) as f64
        } else {
            expected
        };
        let actual = number(ty, current);
        expected.is_finite() && (actual == expected || (actual - expected).abs() <= epsilon)
    } else {
        let amount = integer(ty, delta) * if decrease { -1 } else { 1 };
        integer(ty, current) == integer(ty, previous) + amount
    }
}

pub(crate) struct FloatMatcher {
    factor: f64,
    step: f64,
}
impl FloatMatcher {
    pub(crate) fn new(ty: ValueType, query: &ScanQuery) -> Result<Option<Self>> {
        if query.rounding == FloatMatchMode::Native {
            return Ok(None);
        }
        if !matches!(ty, ValueType::F32 | ValueType::F64) || query.epsilon != 0.0 {
            return Err(invalid("float rounding requires f32/f64 and epsilon = 0"));
        }
        // CE treats scientific notation as zero decimal places.
        let places = if query.value.contains(['e', 'E']) {
            0
        } else {
            query
                .value
                .split_once('.')
                .map_or(0, |(_, tail)| tail.len())
        };
        if places > 308 {
            return Err(invalid("float precision exceeds 308 decimal places"));
        }
        let factor = 10_f64.powi(places as i32);
        Ok(Some(Self {
            factor,
            step: 1.0 / factor,
        }))
    }
    fn round(&self, v: f64) -> f64 {
        let scaled = v * self.factor;
        if scaled.is_finite() {
            scaled.round_ties_even() / self.factor
        } else {
            v
        }
    }
    pub(crate) fn matches(
        &self,
        ty: ValueType,
        q: &ScanQuery,
        current: &[u8],
        previous: &[u8],
        low: &[u8],
        high: &[u8],
    ) -> bool {
        let a = number(ty, current);
        let cast = |v: f64| {
            if ty == ValueType::F32 {
                (v as f32) as f64
            } else {
                v
            }
        };
        let low = if low.is_empty() {
            0.0
        } else {
            cast(if self.factor == 1.0 {
                number(ty, low)
            } else {
                self.round(number(ty, low))
            })
        };
        match q.mode {
            ScanMode::Exact => match q.rounding {
                FloatMatchMode::Rounded => cast(self.round(a)) == low,
                FloatMatchMode::ExtremeRounded => {
                    let min = cast(low - self.step);
                    let max = cast(low + self.step);
                    if ty == ValueType::F32 {
                        a >= min && a <= max
                    } else {
                        a > min && a < max
                    }
                }
                FloatMatchMode::Truncated => a >= low && a < cast(low + self.step),
                FloatMatchMode::Native => unreachable!(),
            },
            ScanMode::Range => {
                a >= low
                    && a <= cast(if self.factor == 1.0 {
                        number(ty, high)
                    } else {
                        self.round(number(ty, high))
                    })
            }
            ScanMode::GreaterThan => a > low,
            ScanMode::LessThan => a < low,
            ScanMode::Unknown => true,
            ScanMode::Changed => current != previous,
            ScanMode::Unchanged => current == previous,
            ScanMode::Increased => a.partial_cmp(&number(ty, previous)) == Some(Ordering::Greater),
            ScanMode::Decreased => a.partial_cmp(&number(ty, previous)) == Some(Ordering::Less),
            ScanMode::IncreasedBy | ScanMode::DecreasedBy => {
                let expected = number(ty, previous)
                    + low
                        * if q.mode == ScanMode::DecreasedBy {
                            -1.0
                        } else {
                            1.0
                        };
                current != previous && expected.is_finite() && self.round(a) == self.round(expected)
            }
        }
    }
}
