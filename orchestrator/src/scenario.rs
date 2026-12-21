//! The scenarios a client is measured on, and one measured run of a cell.

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::Error,
    fixture::Keys,
    idle::{BLOCK_INTERVAL, Open},
    mitm::Mitm,
    node::{Bitcoind, Electrs},
    profile::{Chain, Expected, INCOMING_SAT, Incoming, Profile},
    report::Snapshot,
    runner::{AfterSync, Client, Reached, Runner, State},
};

/// Blocks mined while the client is closed in `restart-blocks`.
const RESTART_BLOCKS: u32 = 6;
/// A client that shows no payment while the proxy is idle this long has
/// missed it. Longer than the 32 s bdk waits between two syncs under
/// `--watch`.
const MISS_QUIET: Duration = Duration::from_secs(35);
/// A client that shows no payment this long has missed it, idle or not.
const MISS_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    InitialEmpty,
    InitialFunded,
    RestartIdle,
    RestartBlocks,
    RestartNewtx,
    RestartGap,
    LiveIncoming,
    LiveIdle,
}

impl Scenario {
    pub const ALL: [Scenario; 8] = [
        Scenario::InitialEmpty,
        Scenario::InitialFunded,
        Scenario::RestartIdle,
        Scenario::RestartBlocks,
        Scenario::RestartNewtx,
        Scenario::RestartGap,
        Scenario::LiveIncoming,
        Scenario::LiveIdle,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Scenario::InitialEmpty => "initial-empty",
            Scenario::InitialFunded => "initial-funded",
            Scenario::RestartIdle => "restart-idle",
            Scenario::RestartBlocks => "restart-blocks",
            Scenario::RestartNewtx => "restart-newtx",
            Scenario::RestartGap => "restart-gap",
            Scenario::LiveIncoming => "live-incoming",
            Scenario::LiveIdle => "live-idle",
        }
    }

    /// `initial-empty` is the first sync of a wallet with no history and
    /// `initial-funded` the first sync of one with some, so each runs on its
    /// kind of profile only. `live-idle` lasts real minutes, it runs on a
    /// small and a large wallet only.
    pub fn applies_to(self, profile: Profile) -> bool {
        match self {
            Scenario::InitialEmpty => profile == Profile::Empty,
            Scenario::InitialFunded => profile != Profile::Empty,
            Scenario::LiveIdle => matches!(profile, Profile::Small | Profile::Large),
            _ => true,
        }
    }

    /// What the client does once it has reported its synced state.
    fn after_sync(self) -> AfterSync {
        match self {
            Scenario::LiveIncoming => AfterSync::Watch,
            Scenario::LiveIdle => AfterSync::KeepOpen,
            _ => AfterSync::Wait,
        }
    }

    /// Where the scenario's incoming payment goes, if it has one.
    pub fn incoming(self) -> Option<Incoming> {
        match self {
            Scenario::LiveIncoming => Some(Incoming::NextUnused),
            _ => self.paid_while_closed(),
        }
    }

    /// Where the payment sent while the client is closed goes, if one is.
    fn paid_while_closed(self) -> Option<Incoming> {
        match self {
            Scenario::RestartNewtx => Some(Incoming::NextUnused),
            Scenario::RestartGap => Some(Incoming::InGap),
            _ => None,
        }
    }

    /// Whether the client has synced once, and was closed, before the
    /// measured run.
    pub fn reopens(self) -> bool {
        !matches!(self, Scenario::InitialEmpty | Scenario::InitialFunded)
    }
}

impl fmt::Display for Scenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Scenario {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Scenario::ALL
            .into_iter()
            .find(|sc| sc.name() == s)
            .ok_or_else(|| Error::Args(format!("unknown scenario: {s}")))
    }
}

/// A point of the measured run, in seconds on the proxy clock, so the trace
/// can be split there.
#[derive(Debug, Serialize, Deserialize)]
pub struct Mark {
    pub label: String,
    pub secs: f64,
}

/// Whether the client showed the scenario's incoming payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Payment {
    Seen,
    Missed,
}

impl Payment {
    pub fn name(self) -> &'static str {
        match self {
            Payment::Seen => "seen",
            Payment::Missed => "missed",
        }
    }

    fn of(reached: &Option<Reached>) -> Self {
        match reached {
            Some(_) => Payment::Seen,
            None => Payment::Missed,
        }
    }
}

/// One measured run, as written to `run-N.json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    pub expected: Expected,
    /// From the client's first connection to the proxy to its state line with
    /// the expected balance, on the orchestrator's clock: the same span for
    /// every client, whatever its runner counts in `elapsed_ms`. `None` when
    /// the client missed the payment that balance holds.
    pub sync_ms: Option<u64>,
    /// `None` when the scenario has no incoming payment.
    pub payment: Option<Payment>,
    pub states: Vec<State>,
    pub marks: Vec<Mark>,
    /// `live-idle` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<Open>,
    pub report: Snapshot,
}

pub struct Cell<'a> {
    pub keys: &'a Keys,
    pub runner: &'a Runner,
    pub scenario: Scenario,
    pub chain: &'a Chain,
    /// How long `live-idle` keeps the wallet open after its sync.
    pub open_for: Duration,
}

/// The server stack of one run, started on a fresh copy of the chain.
struct Server {
    bitcoind: Bitcoind,
    electrs: Electrs,
}

impl Server {
    fn start(chain: &Chain, dir: &Path) -> Result<Self, Error> {
        let bitcoind = chain.start(&dir.join("bitcoind"))?;
        let mut electrs = Electrs::start(&dir.join("electrs"), &bitcoind)?;
        electrs.wait_synced(&bitcoind)?;
        Ok(Self { bitcoind, electrs })
    }

    fn mine(&mut self, chain: &Chain, blocks: u32) -> Result<(), Error> {
        chain.mine(&self.bitcoind, blocks)?;
        self.electrs.wait_synced(&self.bitcoind)
    }
}

impl Cell<'_> {
    /// Runs the cell once in `dir`. Returns the run and the path of its
    /// trace.
    pub fn run(&self, dir: &Path) -> Result<(Run, PathBuf), Error> {
        let mut server = Server::start(self.chain, dir)?;
        let datadir = dir.join("client");
        fs::create_dir_all(&datadir).map_err(Error::io(&datadir))?;
        if let Some(setup) = self.runner.setup {
            setup(&datadir)?;
        }
        let balance = self.chain.expected.balance;
        if self.scenario.reopens() {
            self.sync_unmeasured(&server.electrs.addr(), &datadir, &dir.join("setup"))?;
        }
        if self.scenario == Scenario::RestartBlocks {
            server.mine(self.chain, RESTART_BLOCKS)?;
        }
        let live = self.scenario == Scenario::LiveIncoming;
        let idle = self.scenario == Scenario::LiveIdle;
        let paid_closed = self.scenario.paid_while_closed();
        if let Some(to) = paid_closed {
            self.chain.send_incoming(&server.bitcoind, to)?;
            server.mine(self.chain, 1)?;
        }

        let measured = dir.join("measured");
        let mitm = Mitm::start(&server.electrs.addr(), &measured)?;
        let expected = balance + paid_closed.map_or(0, |_| INCOMING_SAT);
        let mut client = self.runner.start(
            self.keys,
            mitm.addr(),
            &datadir,
            Some(expected),
            self.scenario.after_sync(),
            measured.join("client.log"),
        )?;
        let synced = match paid_closed {
            Some(_) => wait_payment(&mut client, &mitm, "the incoming tx", |s| {
                s.balance == expected
            })?,
            None => Some(client.wait_state("the expected balance", |s| s.balance == expected)?),
        };
        let synced_secs = synced.as_ref().map(|r| mitm.secs_at(r.at));
        let mut payment = paid_closed.map(|_| Payment::of(&synced));
        let mut marks = Vec::new();
        if live {
            let synced = synced.as_ref().expect("waited for with wait_state");
            mitm.wait_quiet()?;
            marks.push(Mark {
                label: "incoming-sent".to_string(),
                secs: mitm.elapsed_secs(),
            });
            self.chain
                .send_incoming(&server.bitcoind, Incoming::NextUnused)?;
            wait_payment(&mut client, &mitm, "the incoming tx in its mempool", |s| {
                s.tx_count == synced.state.tx_count + 1
            })?;
            marks.push(Mark {
                label: "incoming-mined".to_string(),
                secs: mitm.elapsed_secs(),
            });
            server.mine(self.chain, 1)?;
            let confirmed = wait_payment(&mut client, &mitm, "the incoming tx confirmed", |s| {
                s.balance == balance + INCOMING_SAT
            })?;
            payment = Some(Payment::of(&confirmed));
        }
        let blocks = match &synced {
            Some(synced) if idle => Some(self.keep_open(&mut server, synced.at)?),
            _ => None,
        };
        // A client kept open may never go quiet: the run ends after
        // `open_for` instead.
        if !idle {
            mitm.wait_quiet()?;
        }
        let report = mitm.stop()?;
        let states = client.stop()?;
        let trace = measured.join("trace.jsonl");
        let open = match (blocks, synced_secs) {
            (Some(blocks), Some(synced_secs)) => {
                Some(Open::read(&trace, synced_secs, self.open_for, blocks)?)
            }
            _ => None,
        };
        let run = Run {
            expected: self.chain.expected,
            sync_ms: synced_secs
                .map(|secs| self.sync_ms(&report, secs))
                .transpose()?,
            payment,
            states,
            marks,
            open,
            report,
        };
        Ok((run, trace))
    }

    /// Keeps the client open for [`Cell::open_for`] after `synced`, mining
    /// one empty block every [`BLOCK_INTERVAL`]. Returns when each block was
    /// mined, in seconds after `synced`.
    fn keep_open(&self, server: &mut Server, synced: Instant) -> Result<Vec<f64>, Error> {
        let mut blocks = Vec::new();
        let mut next = BLOCK_INTERVAL;
        while next < self.open_for {
            thread::sleep((synced + next).saturating_duration_since(Instant::now()));
            blocks.push(synced.elapsed().as_secs_f64());
            server.mine(self.chain, 1)?;
            next += BLOCK_INTERVAL;
        }
        thread::sleep((synced + self.open_for).saturating_duration_since(Instant::now()));
        Ok(blocks)
    }

    /// Milliseconds from the first connection the proxy accepted to
    /// `synced_secs`.
    fn sync_ms(&self, report: &Snapshot, synced_secs: f64) -> Result<u64, Error> {
        let first_open = report
            .connections
            .iter()
            .map(|c| c.opened_at)
            .min_by(f64::total_cmp)
            .filter(|opened| *opened <= synced_secs)
            .ok_or_else(|| Error::SyncedOffline {
                runner: self.runner.name.to_string(),
            })?;
        Ok(((synced_secs - first_open) * 1000.0).round() as u64)
    }

    /// Syncs the client once through a proxy whose report is dropped, and
    /// closes it, leaving its wallet in `datadir`.
    fn sync_unmeasured(&self, upstream: &str, datadir: &Path, dir: &Path) -> Result<(), Error> {
        let balance = self.chain.expected.balance;
        let mitm = Mitm::start(upstream, dir)?;
        let mut client = self.runner.start(
            self.keys,
            mitm.addr(),
            datadir,
            Some(balance),
            AfterSync::Wait,
            dir.join("client.log"),
        )?;
        client.wait_state("the funded balance", |s| s.balance == balance)?;
        mitm.wait_quiet()?;
        mitm.stop()?;
        client.stop()?;
        Ok(())
    }
}

/// Waits for a state matching `reached` after an incoming payment, `None`
/// once the client has missed it: the proxy idle for [`MISS_QUIET`] since the
/// later of now and the client's last state line, or [`MISS_TIMEOUT`] passed.
fn wait_payment(
    client: &mut Client,
    mitm: &Mitm,
    what: &str,
    reached: impl Fn(&State) -> bool,
) -> Result<Option<Reached>, Error> {
    let start = Instant::now();
    let mut activity = mitm.activity()?;
    while activity.idle()? < MISS_QUIET && start.elapsed() < MISS_TIMEOUT {
        match client.next_state(what, POLL)? {
            Some(line) if reached(&line.state) => return Ok(Some(line)),
            Some(_) => activity.reset(),
            None => {}
        }
    }
    Ok(None)
}
