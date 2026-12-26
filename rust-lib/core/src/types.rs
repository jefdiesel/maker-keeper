//! Wire shapes of the maker's owner API (Gateway `lez-atomic-swaps`, as
//! documented in `docs/api/README.md` at v0.4.3).
//!
//! Enum-like fields are kept as strings on purpose: the API adds states over
//! time and asks clients to tolerate ones they do not know. Unknown response
//! fields are ignored.

use serde::{Deserialize, Serialize};
use std::fmt;

pub const PAIRS: [&str; 3] = ["Bitcoin", "Zcash", "Monero"];
pub const TAKER_SELLS_FOREIGN: &str = "TakerSellsForeign";
pub const TAKER_SELLS_LEZ: &str = "TakerSellsLez";
/// Price components may not exceed 2^63 - 1.
pub const MAX_LOT_COMPONENT: u64 = i64::MAX as u64;

/// Pair plus direction: the key of everything a maker quotes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Route {
    pub pair: String,
    pub direction: String,
}

impl Route {
    pub fn new(pair: &str, direction: &str) -> Self {
        Self {
            pair: pair.to_string(),
            direction: direction.to_string(),
        }
    }

    /// `Bitcoin/TakerSellsForeign`
    pub fn key(&self) -> String {
        format!("{}/{}", self.pair, self.direction)
    }

    /// The taker pays the foreign coin and receives LEZ, so the maker funds LEZ.
    pub fn maker_funds_lez(&self) -> bool {
        self.direction == TAKER_SELLS_FOREIGN
    }

    /// The asset the maker has to hold to back an offer on this route.
    pub fn funding_asset(&self) -> &str {
        if self.maker_funds_lez() {
            "LEZ"
        } else {
            &self.pair
        }
    }
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.pair, self.direction)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairConfiguration {
    pub route: Route,
    pub enabled: bool,
    /// `local` or `logos_c_api`.
    pub price_source: String,
    pub minimum_foreign_units: u64,
    pub maximum_foreign_units: u64,
    pub offer_ttl_seconds: u64,
}

/// `lez_units = foreign_units * lez_units_per_lot / foreign_units_per_lot`.
/// The orientation does not flip with the route direction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalPrice {
    pub route: Route,
    pub lez_units_per_lot: u64,
    pub foreign_units_per_lot: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versioned<T> {
    pub revision: u64,
    pub value: T,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub id: String,
    pub pair_configuration: PairConfiguration,
    pub price: LocalPrice,
    pub pair_configuration_revision: u64,
    pub price_source_revision: u64,
    #[serde(default)]
    pub price_observed_at_unix_seconds: u64,
    #[serde(default)]
    pub created_at_unix_seconds: u64,
    pub expires_at_unix_seconds: u64,
}

/// `active`, `expired`, `reserved`, `consumed`, `withdrawn`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferRecord {
    pub revision: u64,
    pub status: String,
    pub offer: Offer,
    #[serde(default)]
    pub swap_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteHealth {
    pub route: Option<Route>,
    #[serde(default)]
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LezChain {
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub finalized_block_id: Option<u64>,
    #[serde(default)]
    pub tip_block_id: Option<u64>,
    #[serde(default)]
    pub finalized_flat_seconds: Option<u64>,
}

/// Dependency states are `disabled`, `available`, `unavailable`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub degraded: bool,
    #[serde(default)]
    pub delivery: String,
    #[serde(default)]
    pub chat: String,
    #[serde(default)]
    pub routes: Vec<RouteHealth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lez_chain: Option<LezChain>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitcoinBalance {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub trusted_sat: u64,
    #[serde(default)]
    pub untrusted_pending_sat: u64,
    #[serde(default)]
    pub immature_sat: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LezBalance {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub balance_atomic_units: u128,
    #[serde(default)]
    pub owner_account_base58: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZcashOutput {
    #[serde(default)]
    pub value_zatoshis: u64,
    #[serde(default)]
    pub confirmations: u64,
    #[serde(default)]
    pub mature: bool,
    #[serde(default)]
    pub committed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZcashBalance {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub outputs: Vec<ZcashOutput>,
}

/// The maker API reports no Monero balance, so there is no field for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Balances {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitcoin: Option<BitcoinBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lez: Option<LezBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zcash: Option<ZcashBalance>,
}

/// One row of `swap_history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapSummary {
    pub id: String,
    #[serde(default)]
    pub pair: String,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub requires_attention: bool,
    #[serde(default)]
    pub pending_alerts: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Effect {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub chain: String,
    #[serde(default)]
    pub transaction_id: Option<String>,
    #[serde(default)]
    pub pending: bool,
}

/// The part of `maker_actor_monitor_v1` the keeper records.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorMonitor {
    #[serde(default)]
    pub schedule_state: Option<String>,
    #[serde(default)]
    pub last_failure_class: Option<String>,
    #[serde(default)]
    pub attention_reason: Option<String>,
    #[serde(default)]
    pub effects: Vec<Effect>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteCommit {
    pub pair_revision: u64,
    pub price_revision: u64,
    #[serde(default)]
    pub was_replay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferCommit {
    pub revision: u64,
    #[serde(default)]
    pub was_replay: bool,
}

/// Compares phase or state names without caring about case or underscores,
/// because the API uses `Completed` in one view and `completed` in another.
pub fn same_name(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| *c != '_')
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_a_real_shaped_offer_list() {
        let raw = r#"[{"revision":1,"status":"active","reservation_id":null,"swap_id":null,
          "offer":{"id":"example-offer-001",
            "pair_configuration":{"route":{"pair":"Bitcoin","direction":"TakerSellsForeign"},
              "enabled":true,"price_source":"local","minimum_foreign_units":1000,
              "maximum_foreign_units":1000000,"offer_ttl_seconds":300},
            "price":{"route":{"pair":"Bitcoin","direction":"TakerSellsForeign"},
              "lez_units_per_lot":1,"foreign_units_per_lot":1000},
            "pair_configuration_revision":1,"price_source_revision":1,
            "price_observed_at_unix_seconds":10,"created_at_unix_seconds":10,
            "expires_at_unix_seconds":310,"some_future_field":{"x":1}}}]"#;
        let offers: Vec<OfferRecord> = serde_json::from_str(raw).unwrap();
        assert_eq!(offers[0].offer.id, "example-offer-001");
        assert_eq!(offers[0].offer.pair_configuration.route.key(), "Bitcoin/TakerSellsForeign");
    }

    #[test]
    fn lez_balance_keeps_128_bits() {
        let raw = r#"{"lez":{"state":"available","balance_atomic_units":340282366920938463463374607431768211455}}"#;
        let b: Balances = serde_json::from_str(raw).unwrap();
        assert_eq!(b.lez.unwrap().balance_atomic_units, u128::MAX);
    }

    #[test]
    fn phase_names_compare_loosely() {
        assert!(same_name("Completed", "completed"));
        assert!(same_name("TakerLockConfirmed", "taker_lock_confirmed"));
        assert!(!same_name("Completed", "Refunded"));
    }
}
