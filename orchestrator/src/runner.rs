//! Client runners and the contract they all follow:
//!
//! `<program> --descriptor <d> --server <host:port> --datadir <dir>
//! [--expect-balance <sat>] [--watch <secs>] <extra args>`
//!
//! A runner opens or creates its wallet in `datadir` and syncs. Once synced,
//! with the expected confirmed balance when one is given, it prints one JSON
//! line `{"balance", "tx_count", "elapsed_ms"}`, `balance` being the confirmed
//! balance and `tx_count` counting mempool txs too. Under `--watch` it then
//! prints a new line on every change of that state. It exits once its stdin
//! is closed, so the traffic after its done line is still counted.

use std::{
    fmt,
    fs::File,
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    str::FromStr,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{error::Error, fixture::Keys, scenario::Scenario, wait};

const STATE_TIMEOUT: Duration = Duration::from_secs(600);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound of a `--watch` run, the orchestrator closes it earlier.
const WATCH_SECS: u64 = 3600;
/// The median poll interval of the wallets built on bdk, see METHODOLOGY.md.
const BDK_POLL_SECS: u64 = 30;

/// A set of clients compared with each other, its results kept apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    /// Every client as it syncs by default, trusting the confirmations the
    /// server reports, and bwk with its header scanner next to it.
    Main,
    /// Clients syncing and validating the header chain.
    Headers,
}

impl Track {
    pub const ALL: [Track; 2] = [Track::Main, Track::Headers];

    pub fn name(self) -> &'static str {
        match self {
            Track::Main => "main",
            Track::Headers => "headers",
        }
    }
}

impl fmt::Display for Track {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Track {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Track::ALL
            .into_iter()
            .find(|t| t.name() == s)
            .ok_or_else(|| Error::Args(format!("unknown track: {s}")))
    }
}

/// Prepares a client's fresh datadir.
pub type Setup = fn(&Path) -> Result<(), Error>;

/// What a client does once it has reported its synced state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterSync {
    /// Stays connected, prints nothing more.
    Wait,
    /// `--watch`: prints every change of its state.
    Watch,
    /// Stays connected, kept synced as [`Runner::keep_open`] says.
    KeepOpen,
}

/// How a client is kept synced in `live-idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeepOpen {
    /// By the client itself.
    Own,
    /// `--sync-every <secs>`: by the runner, on a timer, for a client that
    /// leaves it to the app. Its open traffic follows the timer, not the
    /// blocks.
    SyncEvery(Duration),
}

/// A shortcut that makes the client watch fewer addresses than the others in
/// some scenarios: flagged on its row there, and left out of the standing.
pub struct Caveat {
    pub scenarios: &'static [Scenario],
    pub text: &'static str,
}

/// A scenario the client cannot run, reported as N/A with its reason.
pub struct Unsupported {
    pub scenario: Scenario,
    pub reason: &'static str,
}

pub struct Runner {
    pub name: &'static str,
    pub tracks: &'static [Track],
    pub program: &'static str,
    /// The fixture key form this client imports.
    pub descriptor: fn(&Keys) -> &str,
    pub extra_args: &'static [&'static str],
    pub keep_open: KeepOpen,
    /// Runs once on the fresh datadir, before the client first starts.
    pub setup: Option<Setup>,
    pub unsupported: &'static [Unsupported],
    /// What sets the client apart in the report, one or two sentences.
    pub note: &'static str,
    pub caveat: Option<Caveat>,
}

pub const RUNNERS: &[Runner] = &[
    Runner {
        name: "bwk",
        tracks: &[Track::Main],
        program: "bench-bwk",
        descriptor: |keys| &keys.multipath,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "Header scanner off. Subscribes every derived script hash on each start, fetches history and tx bodies only where the status changed, and a block.header per confirmation height for the block time.",
        caveat: None,
    },
    Runner {
        name: "bwk-headers",
        tracks: &[Track::Main, Track::Headers],
        program: "bench-bwk",
        descriptor: |keys| &keys.multipath,
        extra_args: &["--header-scanner"],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "bwk with its header scanner: syncs and validates the header chain and checks a merkle proof per confirmed tx, over 3 connections.",
        caveat: None,
    },
    // Electrum always syncs and validates the header chain and the merkle
    // proofs, it cannot be turned off.
    Runner {
        name: "electrum",
        tracks: &[Track::Main, Track::Headers],
        program: "bench-electrum",
        descriptor: |keys| &keys.vpub,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "Syncs the header chain and checks a merkle proof per tx in both tracks, it cannot be turned off. Pads each write to at least 1024 bytes and pings at random times. Takes a shortcut: it extends its gap only past addresses whose txs have 3 or more confirmations, so right after activity it watches fewer than 20 unused addresses.",
        caveat: Some(Caveat {
            scenarios: &[
                Scenario::InitialFunded,
                Scenario::RestartIdle,
                Scenario::RestartNewtx,
                Scenario::RestartGap,
                Scenario::LiveIncoming,
                Scenario::LiveIdle,
            ],
            text: "shortcut: extends its gap only past addresses with 3+ confirmations, watches fewer than 20 unused right after activity",
        }),
    },
    Runner {
        name: "bdk",
        tracks: &[Track::Main],
        program: "bench-bdk",
        // Split by the runner into the receive and change descriptors.
        descriptor: |keys| &keys.multipath,
        extra_args: &[],
        // bdk has no behaviour of its own once synced, see METHODOLOGY.md.
        keep_open: KeepOpen::SyncEvery(Duration::from_secs(BDK_POLL_SECS)),
        setup: None,
        unsupported: &[],
        note: "Takes a shortcut that misses payments: a reopened wallet only syncs the spks bdk revealed itself, never the gap past them, so a payment past its last handed out address is not seen (restart-gap). Never subscribes: re-requests get_history for every revealed spk each sync, and a merkle proof for its confirmed txs on each start, as the bdk_wallet example keeps no anchor cache across restarts.",
        caveat: Some(Caveat {
            scenarios: &[
                Scenario::RestartIdle,
                Scenario::RestartBlocks,
                Scenario::RestartNewtx,
                Scenario::RestartGap,
                Scenario::LiveIncoming,
                Scenario::LiveIdle,
            ],
            text: "shortcut: syncs only the addresses it handed out, misses payments past them, see restart-gap",
        }),
    },
    Runner {
        name: "gdk",
        tracks: &[Track::Main],
        program: "bench-gdk",
        descriptor: |keys| &keys.multipath,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "SPV off. Subscribes 40 script hashes per keychain on an empty wallet, and opens 3 connections: the wallet, fees at login, one server.ping.",
        caveat: None,
    },
    Runner {
        name: "sparrow",
        tracks: &[Track::Main],
        program: "sparrow-runner",
        descriptor: |keys| &keys.multipath,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "verifyTransactions off. Account discovery adds get_history on receive 0 to 19 on creation. No sync-done signal: sync ms includes the runner's 2 s quiet window.",
        caveat: None,
    },
    Runner {
        name: "bluewallet",
        tracks: &[Track::Main],
        program: "bench-bluewallet",
        descriptor: |keys| &keys.vpub,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[Unsupported {
            scenario: Scenario::LiveIncoming,
            reason: "no live detection: the app only syncs on launch, pull-to-refresh or its own push notifications",
        }],
        note: "BlueWallet's own classes under Node, not the app. No subscriptions: get_balance and get_history per address on each refresh, and txs under 7 confirmations are fetched again.",
        caveat: None,
    },
    Runner {
        name: "nunchuk",
        tracks: &[Track::Main],
        program: "bench-nunchuk",
        descriptor: |keys| &keys.multipath,
        extra_args: &[],
        keep_open: KeepOpen::Own,
        setup: None,
        unsupported: &[],
        note: "libnunchuk with nix/nunchuk.patch. No header or proof checks, a block.header per confirmation height for the block time. Batches its requests to electrs. Takes a shortcut: it does not widen its watch window when a payment lands in it, so past that payment it watches fewer than 20 unused addresses until a rescan.",
        caveat: Some(Caveat {
            scenarios: &[Scenario::RestartGap],
            text: "shortcut: does not extend its window past a payment it sees, watches fewer than 20 unused after it",
        }),
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub balance: u64,
    pub tx_count: usize,
    pub elapsed_ms: u64,
}

/// A state line and when the orchestrator read it.
pub struct Reached {
    pub state: State,
    pub at: Instant,
}

/// A running client, see the module doc for its contract.
pub struct Client {
    name: &'static str,
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<(Instant, String)>,
    log: PathBuf,
    pub states: Vec<State>,
}

impl Runner {
    pub fn find(name: &str) -> Result<&'static Runner, Error> {
        RUNNERS
            .iter()
            .find(|r| r.name == name)
            .ok_or_else(|| Error::Args(format!("unknown client: {name}")))
    }

    /// The client's caveat, if it applies to `scenario`.
    pub fn caveat_in(&self, scenario: Scenario) -> Option<&'static str> {
        self.caveat
            .as_ref()
            .filter(|c| c.scenarios.contains(&scenario))
            .map(|c| c.text)
    }

    /// Why the client cannot run `scenario`, if it cannot.
    pub fn unsupported_reason(&self, scenario: Scenario) -> Option<&'static str> {
        self.unsupported
            .iter()
            .find(|u| u.scenario == scenario)
            .map(|u| u.reason)
    }

    /// Starts the client against `server`, its stderr in `log`.
    pub fn start(
        &self,
        keys: &Keys,
        server: &str,
        datadir: &Path,
        expect_balance: Option<u64>,
        after_sync: AfterSync,
        log: PathBuf,
    ) -> Result<Client, Error> {
        let mut command = Command::new(self.program);
        command
            .args(["--descriptor", (self.descriptor)(keys), "--server", server])
            .arg("--datadir")
            .arg(datadir);
        if let Some(sat) = expect_balance {
            command.args(["--expect-balance".to_string(), sat.to_string()]);
        }
        match after_sync {
            AfterSync::Wait => {}
            AfterSync::Watch => {
                command.args(["--watch".to_string(), WATCH_SECS.to_string()]);
            }
            AfterSync::KeepOpen => match self.keep_open {
                KeepOpen::Own => {}
                KeepOpen::SyncEvery(interval) => {
                    command.args(["--sync-every".to_string(), interval.as_secs().to_string()]);
                }
            },
        }
        command.args(self.extra_args);
        let stderr = File::create(&log).map_err(Error::io(&log))?;
        // A group of its own, so a kill reaches the daemons it starts too.
        let mut child = command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .map_err(|source| Error::Spawn {
                program: self.program.to_string(),
                source,
            })?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send((Instant::now(), line)).is_err() {
                    return;
                }
            }
        });
        Ok(Client {
            name: self.name,
            stdin: child.stdin.take(),
            child,
            lines,
            log,
            states: Vec::new(),
        })
    }
}

impl Client {
    /// Waits up to `timeout` for the next state line on the way to `what`,
    /// `None` when none came.
    pub fn next_state(&mut self, what: &str, timeout: Duration) -> Result<Option<Reached>, Error> {
        let (at, line) = match self.lines.recv_timeout(timeout) {
            Ok(received) => received,
            Err(RecvTimeoutError::Timeout) => return Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(Error::RunnerGone {
                    runner: self.name.to_string(),
                    what: what.to_string(),
                    log: self.log.clone(),
                });
            }
        };
        let state: State = serde_json::from_str(&line).map_err(|source| Error::RunnerLine {
            runner: self.name.to_string(),
            line: line.clone(),
            source,
        })?;
        self.states.push(state);
        Ok(Some(Reached { state, at }))
    }

    /// Waits for a state line matching `reached`, described by `what`.
    pub fn wait_state(
        &mut self,
        what: &str,
        reached: impl Fn(&State) -> bool,
    ) -> Result<Reached, Error> {
        let start = Instant::now();
        loop {
            let left = STATE_TIMEOUT.saturating_sub(start.elapsed());
            match self.next_state(what, left)? {
                Some(line) if reached(&line.state) => return Ok(line),
                Some(_) => {}
                None => {
                    return Err(Error::Timeout {
                        what: format!("{} to reach {what}", self.name),
                        secs: STATE_TIMEOUT.as_secs(),
                    });
                }
            }
        }
    }

    /// Closes the client's stdin and waits for it to exit cleanly.
    pub fn stop(mut self) -> Result<Vec<State>, Error> {
        drop(self.stdin.take());
        let log = self.log.clone();
        let status = wait::until(&format!("{} to exit", self.name), STOP_TIMEOUT, || {
            self.child.try_wait().map_err(Error::io(&log))
        })?;
        if !status.success() {
            return Err(Error::Exited {
                program: self.name.to_string(),
                status,
                log,
            });
        }
        Ok(std::mem::take(&mut self.states))
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let group = libc::pid_t::try_from(self.child.id()).expect("pid fits a pid_t");
        // SAFETY: plain kill(2) on the process group of our own child, which
        // has not been reaped.
        unsafe { libc::kill(-group, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}
