//! Mirror of the bwk-mitm JSON report (`bwk_mitm::metrics::Snapshot` at the
//! pinned bwk rev), and the numbers the bench counts from it and the trace.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::trace::{Dir, Element};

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

/// The numbers of one run, counted from the report and the trace: every
/// element of a method the scenario counts (see
/// [`Scenario::counts`](crate::scenario::Scenario::counts)), the unattributed
/// bucket, and a share of the framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wire {
    pub bytes_up: u64,
    pub bytes_down: u64,
    pub calls: u64,
    pub round_trips: u64,
    /// Connections carrying at least one counted element.
    pub connections: usize,
    pub unattributed: u64,
    pub framing_up: u64,
    pub framing_down: u64,
}

/// Elements of one connection in one direction: all of them, and the
/// counted ones.
#[derive(Default)]
struct Share {
    all: u64,
    counted: u64,
}

impl Share {
    /// The counted share of `bytes`, rounded.
    fn of(&self, bytes: u64) -> u64 {
        match self.all {
            0 => 0,
            all => (bytes * self.counted + all / 2) / all,
        }
    }
}

/// What the trace says of one connection.
#[derive(Default)]
struct ConnTrace {
    up: Share,
    down: Share,
    /// Round-trips holding at least one counted request.
    round_trips: u64,
    last_up: bool,
    counted_in_burst: bool,
}

impl ConnTrace {
    /// A request after anything but a request starts a round-trip, as
    /// bwk-mitm counts them.
    fn add(&mut self, dir: Dir, counted: bool) {
        let share = match dir {
            Dir::Up => &mut self.up,
            Dir::Down => &mut self.down,
        };
        share.all += 1;
        share.counted += u64::from(counted);
        let up = dir == Dir::Up;
        if up && !self.last_up {
            self.counted_in_burst = false;
        }
        if up && counted && !self.counted_in_burst {
            self.counted_in_burst = true;
            self.round_trips += 1;
        }
        self.last_up = up;
    }
}

impl Wire {
    /// The framing of a connection, which belongs to no element, is split
    /// in proportion to its counted elements, per direction.
    pub fn count(report: &Snapshot, elements: &[Element], counts: impl Fn(&str) -> bool) -> Self {
        let mut traces: HashMap<u64, ConnTrace> = HashMap::new();
        for element in elements {
            let counted = element.method.as_deref().is_none_or(&counts);
            traces
                .entry(element.conn)
                .or_default()
                .add(element.dir, counted);
        }
        let mut wire = Wire {
            bytes_up: 0,
            bytes_down: 0,
            calls: 0,
            round_trips: 0,
            connections: 0,
            unattributed: 0,
            framing_up: 0,
            framing_down: 0,
        };
        for conn in &report.connections {
            let trace = traces.remove(&conn.id).unwrap_or_default();
            if trace.up.counted + trace.down.counted == 0 {
                continue;
            }
            let counted = conn
                .methods
                .iter()
                .filter(|(method, _)| counts(method))
                .map(|(_, stats)| stats);
            for stats in counted.chain([&conn.unattributed]) {
                wire.bytes_up += stats.bytes_up;
                wire.bytes_down += stats.bytes_down;
                wire.calls += stats.calls;
            }
            wire.framing_up += trace.up.of(conn.framing_bytes_up);
            wire.framing_down += trace.down.of(conn.framing_bytes_down);
            wire.round_trips += trace.round_trips;
            wire.connections += 1;
            wire.unattributed += conn.unattributed.calls + conn.unattributed.responses;
        }
        wire.bytes_up += wire.framing_up;
        wire.bytes_down += wire.framing_down;
        wire
    }
}
