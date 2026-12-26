//! Exact price arithmetic. Everything that decides an offer's terms is
//! integer maths; floats are used only to decide whether a change is large
//! enough to be worth republishing.

use crate::types::MAX_LOT_COMPONENT;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PriceError {
    /// A reference component or the lot size is zero.
    Zero,
    /// The spread is 100% or more.
    SpreadTooLarge,
    /// An intermediate product does not fit in 128 bits.
    Overflow,
    /// One lot is worth less than one LEZ unit after the spread, so no
    /// integer price exists. Use a larger lot.
    LotTooSmall,
    /// A component exceeds 2^63 - 1.
    TooLarge,
}

impl std::fmt::Display for PriceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PriceError::Zero => "zero_component",
            PriceError::SpreadTooLarge => "spread_too_large",
            PriceError::Overflow => "overflow",
            PriceError::LotTooSmall => "lot_too_small",
            PriceError::TooLarge => "component_too_large",
        })
    }
}

pub fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Turns a reference price and a spread into the reduced ratio the maker
/// expects: `(lez_units_per_lot, foreign_units_per_lot)`, coprime.
///
/// The reference says `reference_lez` LEZ units are worth `reference_foreign`
/// foreign units. `lot` is the foreign lot size the operator wants takers to
/// trade in multiples of.
///
/// The spread always moves the price in the maker's favour, and so does the
/// rounding:
/// - `TakerSellsForeign` (the maker pays out LEZ): fewer LEZ per lot, rounded down.
/// - `TakerSellsLez` (the maker receives LEZ): more LEZ per lot, rounded up.
pub fn quote(
    reference_lez: u64,
    reference_foreign: u64,
    lot: u64,
    spread_bps: u32,
    maker_pays_lez: bool,
) -> Result<(u64, u64), PriceError> {
    if reference_lez == 0 || reference_foreign == 0 || lot == 0 {
        return Err(PriceError::Zero);
    }
    if spread_bps >= 10_000 {
        return Err(PriceError::SpreadTooLarge);
    }
    let factor: u128 = if maker_pays_lez {
        10_000 - spread_bps as u128
    } else {
        10_000 + spread_bps as u128
    };
    let numerator = (reference_lez as u128)
        .checked_mul(lot as u128)
        .and_then(|v| v.checked_mul(factor))
        .ok_or(PriceError::Overflow)?;
    let denominator = (reference_foreign as u128)
        .checked_mul(10_000)
        .ok_or(PriceError::Overflow)?;
    let lez_per_lot = if maker_pays_lez {
        numerator / denominator
    } else {
        numerator.div_ceil(denominator)
    };
    if lez_per_lot == 0 {
        return Err(PriceError::LotTooSmall);
    }
    if lez_per_lot > MAX_LOT_COMPONENT as u128 || lot > MAX_LOT_COMPONENT {
        return Err(PriceError::TooLarge);
    }
    let lez_per_lot = lez_per_lot as u64;
    let g = gcd(lez_per_lot, lot);
    Ok((lez_per_lot / g, lot / g))
}

/// How far `new` is from `old`, in basis points of `old`. Used only as a
/// "worth republishing?" threshold, never to compute terms.
pub fn change_bps(old: (u64, u64), new: (u64, u64)) -> f64 {
    let o = old.0 as f64 / old.1 as f64;
    let n = new.0 as f64 / new.1 as f64;
    if o == 0.0 {
        return f64::INFINITY;
    }
    ((n - o) / o).abs() * 10_000.0
}

/// LEZ units the maker must hold to back one offer of `foreign_units` at this
/// price, rounded up.
pub fn lez_for(foreign_units: u64, lez_units_per_lot: u64, foreign_units_per_lot: u64) -> u128 {
    if foreign_units_per_lot == 0 {
        return 0;
    }
    (foreign_units as u128 * lez_units_per_lot as u128).div_ceil(foreign_units_per_lot as u128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_spread_reduces_to_the_reference() {
        // 1 LEZ unit per 1000 sat, lot of 1000 sat.
        assert_eq!(quote(1, 1000, 1000, 0, true), Ok((1, 1000)));
        // 3 LEZ units per 2 sat, lot of 1000 sat -> 1500 per 1000 -> 3/2.
        assert_eq!(quote(3, 2, 1000, 0, false), Ok((3, 2)));
    }

    #[test]
    fn spread_and_rounding_favour_the_maker() {
        // Reference: 100000 LEZ units per 1000 sat. 50 bps spread.
        // Maker pays LEZ: 100000 * 0.995 = 99500 per lot.
        assert_eq!(quote(100_000, 1000, 1000, 50, true), Ok((199, 2)));
        // Maker receives LEZ: 100000 * 1.005 = 100500 per lot.
        assert_eq!(quote(100_000, 1000, 1000, 50, false), Ok((201, 2)));
        // Rounding: 7 per 3, lot 1 -> 2.33; pays floor 2, receives ceil 3.
        assert_eq!(quote(7, 3, 1, 0, true), Ok((2, 1)));
        assert_eq!(quote(7, 3, 1, 0, false), Ok((3, 1)));
    }

    #[test]
    fn result_is_always_coprime() {
        for (l, f, lot, s) in [(123_456, 789, 10_000, 37), (5, 9, 600, 1), (1, 1, 1, 0)] {
            for pays in [true, false] {
                if let Ok((a, b)) = quote(l, f, lot, s, pays) {
                    assert_eq!(gcd(a, b), 1, "{l}/{f} lot {lot}");
                }
            }
        }
    }

    #[test]
    fn refuses_what_cannot_be_priced() {
        assert_eq!(quote(0, 1, 1, 0, true), Err(PriceError::Zero));
        assert_eq!(quote(1, 1, 1, 10_000, true), Err(PriceError::SpreadTooLarge));
        // One sat is worth far less than one LEZ unit.
        assert_eq!(quote(1, 1_000_000, 1, 0, true), Err(PriceError::LotTooSmall));
        assert_eq!(
            quote(u64::MAX, 1, u64::MAX, 0, true),
            Err(PriceError::Overflow)
        );
        assert_eq!(quote(u64::MAX, 1, 2, 0, true), Err(PriceError::TooLarge));
    }

    #[test]
    fn change_is_measured_in_bps() {
        assert!((change_bps((100, 1), (101, 1)) - 100.0).abs() < 1e-9);
        assert!(change_bps((199, 2), (199, 2)) < 1e-9);
    }

    #[test]
    fn inventory_need_rounds_up() {
        assert_eq!(lez_for(1_000_000, 1, 1000), 1000);
        assert_eq!(lez_for(1001, 1, 1000), 2);
        assert_eq!(lez_for(u64::MAX, u64::MAX, 1), u64::MAX as u128 * u64::MAX as u128);
    }
}
