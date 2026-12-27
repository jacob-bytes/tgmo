//! Domain types shared by monitoring, storage, and delivery.

use std::{fmt, str::FromStr};

use chrono::{DateTime, Duration, Utc};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StockState {
    Unknown,
    InStock,
    OutOfStock,
}

impl StockState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::InStock => "in_stock",
            Self::OutOfStock => "out_of_stock",
        }
    }

    pub const fn is_explicit(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("invalid stock state: {0}")]
pub struct InvalidStockState(pub String);

impl FromStr for StockState {
    type Err = InvalidStockState;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "unknown" => Ok(Self::Unknown),
            "in_stock" => Ok(Self::InStock),
            "out_of_stock" => Ok(Self::OutOfStock),
            other => Err(InvalidStockState(other.to_owned())),
        }
    }
}

impl fmt::Display for StockState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubscriptionTarget {
    Merchant(i64),
    Source(i64),
    Offer(i64),
}

impl SubscriptionTarget {
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Merchant(_) => "merchant",
            Self::Source(_) => "source",
            Self::Offer(_) => "offer",
        }
    }

    pub const fn id(self) -> i64 {
        match self {
            Self::Merchant(id) | Self::Source(id) | Self::Offer(id) => id,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DetectionPolicy {
    pub confirmations_required: i16,
    pub restock_cooldown_seconds: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct StateSnapshot {
    pub stock_state: StockState,
    pub state_version: i64,
    pub pending_state: Option<StockState>,
    pub pending_count: i32,
    pub last_restock_event_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionDecision {
    /// Unknown observations never alter confirmed inventory state or pending
    /// confirmation counters.
    Ignored,
    /// The confirmed state stays the same. Pending confirmation may be reset or
    /// advanced; version and restock time are unchanged.
    NoTransition {
        pending_state: Option<StockState>,
        pending_count: i32,
    },
    /// A new confirmed state. Baseline transitions do not emit an event, and a
    /// cooldown-suppressed restock still advances the state/version.
    Transition {
        new_state: StockState,
        new_version: i64,
        emit_restock: bool,
    },
}

/// Apply one explicit observation to a previously confirmed state.
///
/// This is the pure state machine used inside the database transaction. It
/// deliberately has no knowledge of subscriptions, Telegram, or persistence.
pub fn decide_detection(
    snapshot: &StateSnapshot,
    observed: StockState,
    policy: &DetectionPolicy,
    now: DateTime<Utc>,
) -> DetectionDecision {
    if !observed.is_explicit() {
        return DetectionDecision::Ignored;
    }

    if observed == snapshot.stock_state {
        return DetectionDecision::NoTransition {
            pending_state: None,
            pending_count: 0,
        };
    }

    // First confirmed observation only establishes a baseline.
    if snapshot.stock_state == StockState::Unknown {
        return DetectionDecision::Transition {
            new_state: observed,
            new_version: snapshot.state_version + 1,
            emit_restock: false,
        };
    }

    let (pending_state, pending_count) = if snapshot.pending_state == Some(observed) {
        (Some(observed), snapshot.pending_count.saturating_add(1))
    } else {
        (Some(observed), 1)
    };

    let required = i32::from(policy.confirmations_required.max(1));
    if pending_count < required {
        return DetectionDecision::NoTransition {
            pending_state,
            pending_count,
        };
    }

    let is_restock =
        snapshot.stock_state == StockState::OutOfStock && observed == StockState::InStock;
    let cooldown = Duration::seconds(i64::from(policy.restock_cooldown_seconds.max(0)));
    let cooldown_elapsed = snapshot
        .last_restock_event_at
        .map(|last| now.signed_duration_since(last) >= cooldown)
        .unwrap_or(true);

    DetectionDecision::Transition {
        new_state: observed,
        new_version: snapshot.state_version + 1,
        emit_restock: is_restock && cooldown_elapsed,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn t(seconds: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(seconds, 0).single().unwrap()
    }

    fn snapshot(state: StockState) -> StateSnapshot {
        StateSnapshot {
            stock_state: state,
            state_version: 1,
            pending_state: None,
            pending_count: 0,
            last_restock_event_at: None,
        }
    }

    fn policy(confirmations_required: i16, cooldown: i32) -> DetectionPolicy {
        DetectionPolicy {
            confirmations_required,
            restock_cooldown_seconds: cooldown,
        }
    }

    #[test]
    fn unknown_observation_is_ignored() {
        let decision = decide_detection(
            &snapshot(StockState::OutOfStock),
            StockState::Unknown,
            &policy(1, 0),
            t(10),
        );
        assert_eq!(decision, DetectionDecision::Ignored);
    }

    #[test]
    fn first_valid_observation_is_only_a_baseline() {
        for state in [StockState::InStock, StockState::OutOfStock] {
            let input = StateSnapshot {
                state_version: 0,
                ..snapshot(StockState::Unknown)
            };
            assert_eq!(
                decide_detection(&input, state, &policy(1, 0), t(10)),
                DetectionDecision::Transition {
                    new_state: state,
                    new_version: 1,
                    emit_restock: false,
                }
            );
        }
    }

    #[test]
    fn restock_is_emitted_once_after_confirmed_outage() {
        let out = snapshot(StockState::OutOfStock);
        let first_in = decide_detection(&out, StockState::InStock, &policy(1, 0), t(10));
        assert_eq!(
            first_in,
            DetectionDecision::Transition {
                new_state: StockState::InStock,
                new_version: 2,
                emit_restock: true,
            }
        );

        let in_stock = snapshot(StockState::InStock);
        assert_eq!(
            decide_detection(&in_stock, StockState::InStock, &policy(1, 0), t(20)),
            DetectionDecision::NoTransition {
                pending_state: None,
                pending_count: 0,
            }
        );
    }

    #[test]
    fn going_out_of_stock_is_not_a_customer_event() {
        let decision = decide_detection(
            &snapshot(StockState::InStock),
            StockState::OutOfStock,
            &policy(1, 0),
            t(10),
        );
        assert_eq!(
            decision,
            DetectionDecision::Transition {
                new_state: StockState::OutOfStock,
                new_version: 2,
                emit_restock: false,
            }
        );
    }

    #[test]
    fn confirmation_is_required_before_transition() {
        let out = snapshot(StockState::OutOfStock);
        assert_eq!(
            decide_detection(&out, StockState::InStock, &policy(2, 0), t(10)),
            DetectionDecision::NoTransition {
                pending_state: Some(StockState::InStock),
                pending_count: 1,
            }
        );

        let pending = StateSnapshot {
            pending_state: Some(StockState::InStock),
            pending_count: 1,
            ..out
        };
        assert_eq!(
            decide_detection(&pending, StockState::InStock, &policy(2, 0), t(11)),
            DetectionDecision::Transition {
                new_state: StockState::InStock,
                new_version: 2,
                emit_restock: true,
            }
        );
    }

    #[test]
    fn returning_to_confirmed_state_resets_pending_confirmation() {
        let pending = StateSnapshot {
            pending_state: Some(StockState::InStock),
            pending_count: 1,
            ..snapshot(StockState::OutOfStock)
        };
        assert_eq!(
            decide_detection(&pending, StockState::OutOfStock, &policy(2, 0), t(11)),
            DetectionDecision::NoTransition {
                pending_state: None,
                pending_count: 0,
            }
        );
    }

    #[test]
    fn cooldown_suppresses_event_but_still_changes_state() {
        let out = StateSnapshot {
            last_restock_event_at: Some(t(100)),
            ..snapshot(StockState::OutOfStock)
        };
        assert_eq!(
            decide_detection(&out, StockState::InStock, &policy(1, 60), t(130)),
            DetectionDecision::Transition {
                new_state: StockState::InStock,
                new_version: 2,
                emit_restock: false,
            }
        );
        assert_eq!(
            decide_detection(&out, StockState::InStock, &policy(1, 60), t(160)),
            DetectionDecision::Transition {
                new_state: StockState::InStock,
                new_version: 2,
                emit_restock: true,
            }
        );
    }
}
