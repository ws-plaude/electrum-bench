//! `live-idle`: what a client moves while its wallet is kept open, per second
//! of the proxy's trace, and the costs derived from it.

use std::{collections::HashSet, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    runner::KeepOpen,
    trace::{Dir, Element},
};

/// One empty block is mined this often while the wallet is open.
pub const BLOCK_INTERVAL: Duration = Duration::from_secs(60);
/// The seconds from the one a block is mined in on are its window.
pub const BLOCK_WINDOW_SECS: usize = 40;
/// Blocks per hour on mainnet, for the extrapolation.
pub const MAINNET_BLOCKS_PER_HOUR: f64 = 6.0;
const SECS_PER_HOUR: f64 = 3600.0;
const HOURS_PER_DAY: f64 = 24.0;

/// Sent on a timer by every client here, never because of a block.
const PINGS_AND_FEES: [&str; 4] = [
    "server.ping",
    "blockchain.estimatefee",
    "blockchain.relayfee",
    "mempool.get_fee_histogram",
];

/// What the client moved from the end of its sync on, as written to
/// `run-N.json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Open {
    /// Bytes of the reopen sync: every element up to its end, and the
    /// responses to its requests.
    pub sync_up: u64,
    pub sync_down: u64,
    /// Seconds after the end of the sync each block was mined.
    pub blocks: Vec<f64>,
    /// Bytes per second after the end of the sync, `up[i]` and `down[i]` for second
    /// `i`, one entry per second the wallet was kept open.
    pub up: Vec<u64>,
    pub down: Vec<u64>,
    /// The part of `up` and `down` that is [`PINGS_AND_FEES`], per second.
    pub pings_fees: Vec<u64>,
}

impl Open {
    /// Splits the trace at `synced_secs`, the last element of the sync on the
    /// proxy clock, and counts what came after it in `open_for` one-second
    /// buckets. Elements past `open_for` are left out. A response to a
    /// request sent up to `synced_secs` is the sync's even when it lands
    /// after it.
    pub fn read(
        elements: &[Element],
        synced_secs: f64,
        open_for: Duration,
        blocks: Vec<f64>,
    ) -> Self {
        let secs = usize::try_from(open_for.as_secs()).expect("a duration in seconds fits a usize");
        let mut open = Open {
            sync_up: 0,
            sync_down: 0,
            blocks,
            up: vec![0; secs],
            down: vec![0; secs],
            pings_fees: vec![0; secs],
        };
        let mut sync_requests = HashSet::new();
        for element in elements {
            let request = element.request();
            if element.elapsed_secs <= synced_secs {
                if element.dir == Dir::Up {
                    sync_requests.extend(request);
                }
                open.add_sync(element);
            } else if element.dir == Dir::Down && request.is_some_and(|r| sync_requests.remove(&r))
            {
                open.add_sync(element);
            } else {
                open.add(element, element.elapsed_secs - synced_secs);
            }
        }
        open
    }

    fn add_sync(&mut self, element: &Element) {
        match element.dir {
            Dir::Up => self.sync_up += element.bytes,
            Dir::Down => self.sync_down += element.bytes,
        }
    }

    /// Counts `element`, `after` seconds after the end of the sync.
    fn add(&mut self, element: &Element, after: f64) {
        let second = after as usize;
        if second >= self.up.len() {
            return;
        }
        match element.dir {
            Dir::Up => self.up[second] += element.bytes,
            Dir::Down => self.down[second] += element.bytes,
        }
        if PINGS_AND_FEES.contains(&element.method()) {
            self.pings_fees[second] += element.bytes;
        }
    }

    pub fn up_total(&self) -> u64 {
        self.up.iter().sum()
    }

    pub fn down_total(&self) -> u64 {
        self.down.iter().sum()
    }

    /// Bytes up and down moved by the end of each second.
    pub fn cumulative(&self) -> Vec<u64> {
        self.up
            .iter()
            .zip(&self.down)
            .scan(0, |total, (up, down)| {
                *total += up + down;
                Some(*total)
            })
            .collect()
    }

    /// Whether each second falls in the window of a block.
    fn in_block_window(&self) -> Vec<bool> {
        let mut in_window = vec![false; self.up.len()];
        for &block in &self.blocks {
            let first = block as usize;
            for flag in in_window.iter_mut().skip(first).take(BLOCK_WINDOW_SECS) {
                *flag = true;
            }
        }
        in_window
    }

    /// The idle rate and the cost of a block, see [`Cost`].
    pub fn cost(&self, keep_open: KeepOpen) -> Cost {
        match keep_open {
            KeepOpen::Own => self.cost_per_block(),
            KeepOpen::SyncEvery(_) => Cost {
                idle_per_hour: (self.up_total() + self.down_total()) as f64 / self.up.len() as f64
                    * SECS_PER_HOUR,
                per_block: None,
            },
        }
    }

    fn cost_per_block(&self) -> Cost {
        let in_window = self.in_block_window();
        let (mut other_idle, mut idle_secs, mut other_window, mut window_secs) = (0, 0, 0, 0);
        for (second, in_window) in in_window.into_iter().enumerate() {
            let other = self.up[second] + self.down[second] - self.pings_fees[second];
            if in_window {
                other_window += other;
                window_secs += 1;
            } else {
                other_idle += other;
                idle_secs += 1;
            }
        }
        let pings_fees: u64 = self.pings_fees.iter().sum();
        let other_idle_per_sec = other_idle as f64 / idle_secs as f64;
        let idle_per_sec = pings_fees as f64 / self.up.len() as f64 + other_idle_per_sec;
        let per_block = (other_window as f64 - other_idle_per_sec * window_secs as f64)
            / self.blocks.len() as f64;
        Cost {
            idle_per_hour: idle_per_sec * SECS_PER_HOUR,
            per_block: Some(per_block),
        }
    }
}

/// What being open costs, in bytes up and down together. For a client that
/// follows the chain on its own, pings and fee requests are idle wherever
/// they fall; any other element is the block's when it falls in a block
/// window, idle otherwise. For one synced on a timer, every element is idle.
#[derive(Debug, Clone, Copy)]
pub struct Cost {
    /// Pings and fees over the whole time open, plus the other elements of
    /// the seconds outside every block window, per hour. Every element for a
    /// client synced on a timer.
    pub idle_per_hour: f64,
    /// The other elements of the block windows less what their rate outside
    /// the windows gives for the same seconds, per block. `None` for a client
    /// synced on a timer.
    pub per_block: Option<f64>,
}

impl Cost {
    /// Bytes per hour at mainnet pace.
    pub fn per_hour(&self) -> f64 {
        self.idle_per_hour + MAINNET_BLOCKS_PER_HOUR * self.per_block.unwrap_or_default()
    }

    pub fn per_day(&self) -> f64 {
        self.per_hour() * HOURS_PER_DAY
    }
}
