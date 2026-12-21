//! Mirror of the bwk-mitm JSON report (`bwk_mitm::metrics::Snapshot` at the
//! pinned bwk rev), plus the totals the bench compares across repeats.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct MethodStats {
    pub calls: u64,
    pub responses: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub ttfb: TtfbStats,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct TtfbStats {
    pub count: u64,
    pub min_secs: f64,
    pub max_secs: f64,
    pub sum_secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Client,
    Server,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloseInfo {
    pub closed_by: Side,
    pub clean: bool,
    pub error: Option<String>,
    pub idle_before_close: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ErrorBucket {
    pub method: String,
    pub code: i64,
    pub count: u64,
    pub sample: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct OrderStats {
    pub out_of_order: u64,
    pub max_displacement: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Phase {
    Discovery,
    TxFetch,
    Proofs,
    Headers,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnSnapshot {
    pub id: u64,
    pub opened_at: f64,
    pub closed_at: Option<f64>,
    pub close: Option<CloseInfo>,
    pub round_trips: u64,
    pub methods: BTreeMap<String, MethodStats>,
    pub unattributed: MethodStats,
    pub framing_bytes_up: u64,
    pub framing_bytes_down: u64,
    pub max_idle_gap_secs: f64,
    pub largest_request_line: u64,
    pub largest_response_line: u64,
    pub errors: BTreeMap<String, ErrorBucket>,
    pub order: OrderStats,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub methods: BTreeMap<String, MethodStats>,
    pub phases: BTreeMap<Phase, MethodStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub wall_secs: f64,
    pub connections: Vec<ConnSnapshot>,
    pub totals: Totals,
}

/// The wire totals of one run. Bytes count everything on the wire: every
/// method, the unattributed bucket and the framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wire {
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub calls: u64,
    pub round_trips: u64,
    pub connections: usize,
    pub unattributed: u64,
}

impl Snapshot {
    pub fn wire(&self) -> Wire {
        let mut wire = Wire {
            bytes_up: 0,
            bytes_down: 0,
            calls: 0,
            round_trips: 0,
            connections: self.connections.len(),
            unattributed: 0,
        };
        for conn in &self.connections {
            for stats in conn.methods.values().chain([&conn.unattributed]) {
                wire.bytes_up += stats.bytes_up;
                wire.bytes_down += stats.bytes_down;
                wire.calls += stats.calls;
            }
            wire.bytes_up += conn.framing_bytes_up;
            wire.bytes_down += conn.framing_bytes_down;
            wire.round_trips += conn.round_trips;
            wire.unattributed += conn.unattributed.calls + conn.unattributed.responses;
        }
        wire
    }
}
