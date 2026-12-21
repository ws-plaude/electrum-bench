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
    profile::{Chain, Expected, INCOMING_SAT, Incoming, Profile, copy_dir},
    report::{Snapshot, Wire},
    runner::{AfterSync, Client, Runner, State},
    trace::{self, Follower, QUIET, SyncSpan},
};

/// Calls that are not part of scanning a wallet: fees and server
/// information, and keepalive pings. Left out of every number but
/// `live-idle`'s pings, see [`Scenario::counts`].
const NON_SCAN: [&str; 8] = [
    "blockchain.estimatefee",
    "blockchain.relayfee",
    "mempool.get_fee_histogram",
    "server.banner",
    "server.donation_address",
    "server.features",
    "server.peers.subscribe",
    PING,
];
pub const PING: &str = "server.ping";

/// Blocks mined while the client is closed in `restart-blocks`.
const RESTART_BLOCKS: u32 = 6;
/// A client whose state does not hold the expected balance, with no sync
/// element and no state line for this long, has missed it. Longer than the
/// 32 s bdk waits between two syncs under `--watch`.
const MISS_QUIET: Duration = Duration::from_secs(35);
/// A client that shows no payment this long has missed it, idle or not.
const MISS_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a client may take to sync and go quiet.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(600);
const POLL: Duration = Duration::from_millis(100);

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

    /// Whether the scenario's numbers count `method`. `live-idle` measures
    /// what staying open costs, and keeping a connection open is part of it:
    /// it counts the pings.
    pub fn counts(self, method: &str) -> bool {
        !NON_SCAN.contains(&method) || (self == Scenario::LiveIdle && method == PING)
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

    fn of(seen: bool) -> Self {
        if seen { Payment::Seen } else { Payment::Missed }
    }
}

/// One measured run, as written to `run-N.json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    pub expected: Expected,
    /// From the client's first element sent to the last element of its sync
    /// traffic before it went quiet, on the proxy's clock: the same span for
    /// every client, whatever its runner counts in `elapsed_ms`, see
    /// [`SyncSpan`]. `None` when the client sent nothing.
    pub sync_ms: Option<u64>,
    /// `None` when the scenario has no incoming payment.
    pub payment: Option<Payment>,
    pub states: Vec<State>,
    pub marks: Vec<Mark>,
    /// `live-idle` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<Open>,
    /// The counted numbers, from `report` and the trace.
    pub wire: Wire,
    pub report: Snapshot,
}

pub struct Cell<'a> {
    pub keys: &'a Keys,
    pub runner: &'a Runner,
    pub scenario: Scenario,
    pub chain: &'a Chain,
    /// How long `live-idle` keeps the wallet open after its sync.
    pub open_for: Duration,
    /// The synced datadir a scenario that reopens the wallet starts from a
    /// copy of, see [`sync_snapshot`]. `None` syncs one on each run.
    pub snapshot: Option<&'a Path>,
}

/// The server stack of one run, started on a fresh copy of the chain.
struct Server {
    bitcoind: Bitcoind,
    electrs: Electrs,
}

impl Server {
    fn start(chain: &Chain, dir: &Path) -> Result<Self, Error> {
        let (bitcoind, electrs) = chain.start(dir)?;
        Ok(Self { bitcoind, electrs })
    }

    fn mine(&mut self, chain: &Chain, blocks: u32) -> Result<(), Error> {
        chain.mine(&self.bitcoind, blocks)?;
        self.electrs.wait_synced(&self.bitcoind)
    }
}

/// Where a sync ended: the client's last state, and its last sync element
/// before its sync traffic went quiet, in seconds on the proxy clock.
struct Settled {
    state: State,
    synced_secs: f64,
}

impl Cell<'_> {
    /// Runs the cell once in `dir`. Returns the run and the path of its
    /// trace.
    pub fn run(&self, dir: &Path) -> Result<(Run, PathBuf), Error> {
        let mut server = Server::start(self.chain, dir)?;
        let datadir = dir.join("client");
        match self.snapshot {
            Some(snapshot) => copy_dir(snapshot, &datadir)?,
            None => {
                new_datadir(self.runner, &datadir)?;
                if self.scenario.reopens() {
                    let upstream = server.electrs.addr();
                    sync_unmeasured(self.keys, self.runner, self.chain, &upstream, &datadir, dir)?;
                }
            }
        }
        let balance = self.chain.expected.balance;
        if self.scenario == Scenario::RestartBlocks {
            server.mine(self.chain, RESTART_BLOCKS)?;
        }
        let paid_closed = self.scenario.paid_while_closed();
        if let Some(to) = paid_closed {
            self.chain.send_incoming(&server.bitcoind, to)?;
            server.mine(self.chain, 1)?;
        }

        let measured = dir.join("measured");
        let mitm = Mitm::start(&server.electrs.addr(), &measured)?;
        let mut follower = mitm.follow()?;
        let expected = balance + paid_closed.map_or(0, |_| INCOMING_SAT);
        let mut client = self.runner.start(
            self.keys,
            mitm.addr(),
            &datadir,
            self.scenario.after_sync(),
            measured.join("client.log"),
        )?;
        let settled = settle(&mut client, &mut follower, |s| s.balance == expected)?;
        let seen = settled.state.balance == expected;
        if paid_closed.is_none() && !seen {
            return Err(self.wrong_state(settled.state, expected));
        }
        let mut payment = paid_closed.map(|_| Payment::of(seen));
        let mut marks = Vec::new();
        let mut open = None;
        match self.scenario {
            Scenario::LiveIncoming => {
                payment = Some(self.incoming(
                    &mut server,
                    &mitm,
                    &mut client,
                    &mut follower,
                    settled.state,
                    &mut marks,
                )?);
            }
            Scenario::LiveIdle => {
                let synced = mitm.instant_at(settled.synced_secs);
                open = Some(self.keep_open(&mut server, synced)?);
            }
            _ => {}
        }
        let report = mitm.stop()?;
        let states = client.stop()?;
        let trace = measured.join("trace.jsonl");
        let elements = trace::read(&trace)?;
        let open =
            open.map(|blocks| Open::read(&elements, settled.synced_secs, self.open_for, blocks));
        let run = Run {
            expected: self.chain.expected,
            sync_ms: SyncSpan::of(&elements, settled.synced_secs).map(|span| span.ms()),
            payment,
            states,
            marks,
            open,
            wire: Wire::count(&report, &elements, |method| self.scenario.counts(method)),
            report,
        };
        Ok((run, trace))
    }

    fn wrong_state(&self, state: State, expected: u64) -> Error {
        wrong_state(self.runner, state, expected)
    }

    /// `live-incoming`: sends the payment once the sync is quiet, then mines
    /// it, and waits for the client to show each. Returns whether it showed
    /// the confirmed payment.
    fn incoming(
        &self,
        server: &mut Server,
        mitm: &Mitm,
        client: &mut Client,
        follower: &mut Follower,
        synced: State,
        marks: &mut Vec<Mark>,
    ) -> Result<Payment, Error> {
        marks.push(Mark {
            label: "incoming-sent".to_string(),
            secs: mitm.elapsed_secs(),
        });
        self.chain
            .send_incoming(&server.bitcoind, Incoming::NextUnused)?;
        wait_payment(client, follower, "the incoming tx in its mempool", |s| {
            s.tx_count == synced.tx_count + 1
        })?;
        marks.push(Mark {
            label: "incoming-mined".to_string(),
            secs: mitm.elapsed_secs(),
        });
        server.mine(self.chain, 1)?;
        let confirmed = wait_payment(client, follower, "the incoming tx confirmed", |s| {
            s.balance == synced.balance + INCOMING_SAT
        })?;
        follower.wait_quiet()?;
        Ok(Payment::of(confirmed.is_some()))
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
}

fn wrong_state(runner: &Runner, state: State, expected: u64) -> Error {
    Error::WrongBalance {
        runner: runner.name.to_string(),
        balance: state.balance,
        expected,
    }
}

/// A fresh datadir for `runner` in `datadir`.
fn new_datadir(runner: &Runner, datadir: &Path) -> Result<(), Error> {
    fs::create_dir_all(datadir).map_err(Error::io(datadir))?;
    if let Some(setup) = runner.setup {
        setup(datadir)?;
    }
    Ok(())
}

/// Syncs `runner` once through a proxy whose report is dropped, and closes
/// it, leaving its wallet in `datadir`. The proxy works in `dir/setup`.
fn sync_unmeasured(
    keys: &Keys,
    runner: &Runner,
    chain: &Chain,
    upstream: &str,
    datadir: &Path,
    dir: &Path,
) -> Result<(), Error> {
    let balance = chain.expected.balance;
    let setup = dir.join("setup");
    let mitm = Mitm::start(upstream, &setup)?;
    let mut follower = mitm.follow()?;
    let mut client = runner.start(
        keys,
        mitm.addr(),
        datadir,
        AfterSync::Wait,
        setup.join("client.log"),
    )?;
    let settled = settle(&mut client, &mut follower, |s| s.balance == balance)?;
    if settled.state.balance != balance {
        return Err(wrong_state(runner, settled.state, balance));
    }
    mitm.stop()?;
    client.stop()?;
    Ok(())
}

/// Syncs `runner` once on a copy of `chain` in `dir`, leaving the wallet
/// every run of the scenarios that reopen it starts from a copy of, and
/// nothing else. Returns its datadir.
pub fn sync_snapshot(
    keys: &Keys,
    runner: &Runner,
    chain: &Chain,
    dir: &Path,
) -> Result<PathBuf, Error> {
    let server_dir = dir.join("server");
    let server = Server::start(chain, &server_dir)?;
    let datadir = dir.join("client");
    new_datadir(runner, &datadir)?;
    sync_unmeasured(keys, runner, chain, &server.electrs.addr(), &datadir, dir)?;
    drop(server);
    for done in [server_dir, dir.join("setup")] {
        fs::remove_dir_all(&done).map_err(Error::io(&done))?;
    }
    Ok(datadir)
}

/// Waits until the client has printed a state matching `reached` and its
/// sync traffic has been quiet for [`QUIET`]. A state that does not match is
/// final only once neither a sync element nor a state line came for
/// [`MISS_QUIET`]: a client that pauses inside its scan, as nunchuk does for
/// seconds on `large`, is not cut short, and one that missed a payment is.
fn settle(
    client: &mut Client,
    follower: &mut Follower,
    reached: impl Fn(&State) -> bool,
) -> Result<Settled, Error> {
    let start = Instant::now();
    let mut last: Option<(State, Instant)> = None;
    while start.elapsed() < SETTLE_TIMEOUT {
        if let Some(state) = client.next_state("its synced state", POLL)? {
            last = Some((state, Instant::now()));
        }
        let Some((state, printed)) = last else {
            continue;
        };
        let idle = follower.sync_idle()?.unwrap_or_default();
        let settled = if reached(&state) {
            idle >= QUIET
        } else {
            idle >= MISS_QUIET && printed.elapsed() >= MISS_QUIET
        };
        if settled {
            let synced_secs = follower.last_sync_secs.expect("quiet after a sync element");
            return Ok(Settled { state, synced_secs });
        }
    }
    Err(Error::Timeout {
        what: "the sync to go quiet".to_string(),
        secs: SETTLE_TIMEOUT.as_secs(),
    })
}

/// Waits for a state matching `reached` after an incoming payment, `None`
/// once the client has missed it: no sync element for [`MISS_QUIET`] since
/// the later of now and the client's last state line, or [`MISS_TIMEOUT`]
/// passed.
fn wait_payment(
    client: &mut Client,
    follower: &mut Follower,
    what: &str,
    reached: impl Fn(&State) -> bool,
) -> Result<Option<State>, Error> {
    let start = Instant::now();
    follower.reset();
    while follower.sync_idle()?.is_some_and(|idle| idle < MISS_QUIET)
        && start.elapsed() < MISS_TIMEOUT
    {
        match client.next_state(what, POLL)? {
            Some(state) if reached(&state) => return Ok(Some(state)),
            Some(_) => follower.reset(),
            None => {}
        }
    }
    Ok(None)
}
