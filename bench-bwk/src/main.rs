//! Bench runner for bwk: syncs one watch-only `Account` against an Electrum
//! server and prints its state as JSON lines, following the runner contract of
//! the orchestrator.

use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
    str::FromStr,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use bwk::{
    account::Account,
    bwk_descriptor::descriptor::ScriptType,
    bwk_electrum::{
        notification::{Notification, TxListenerNotif},
        tx_store::Inclusion,
    },
    config::Config,
    miniscript::{Descriptor, DescriptorPublicKey, bitcoin::Network},
    persist::PersistenceKind,
};
use serde::Serialize;

const ACCOUNT: &str = "bench";
const DIR_NAME: &str = "bwk";

#[derive(Debug)]
struct Args {
    descriptor: Descriptor<DescriptorPublicKey>,
    host: String,
    port: u16,
    datadir: PathBuf,
    expect_balance: Option<u64>,
    watch: Option<Duration>,
    header_scanner: bool,
}

fn usage() -> &'static str {
    "bench-bwk - sync a bwk account and report its state

USAGE:
    bench-bwk --descriptor <d> --server <host:port> --datadir <dir> [OPTIONS]

OPTIONS:
    --expect-balance <sat>   wait for this confirmed balance before reporting
    --watch <secs>           keep reporting every state change for this long
    --header-scanner         validate headers and merkle proofs (off by default)
"
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut descriptor = None;
    let mut server = None;
    let mut datadir = None;
    let mut expect_balance = None;
    let mut watch = None;
    let mut header_scanner = false;

    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} requires a value"));
        match arg.as_str() {
            "--descriptor" => {
                let v = value()?;
                descriptor = Some(
                    Descriptor::from_str(&v).map_err(|e| format!("invalid --descriptor: {e}"))?,
                );
            }
            "--server" => server = Some(value()?),
            "--datadir" => datadir = Some(PathBuf::from(value()?)),
            "--expect-balance" => {
                let v = value()?;
                expect_balance = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --expect-balance: {v}"))?,
                );
            }
            "--watch" => {
                let v = value()?;
                let secs = v.parse().map_err(|_| format!("invalid --watch: {v}"))?;
                watch = Some(Duration::from_secs(secs));
            }
            "--header-scanner" => header_scanner = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let server = server.ok_or("--server is required")?;
    let (host, port) = server
        .rsplit_once(':')
        .ok_or(format!("invalid --server: {server}"))?;
    let port = port
        .parse()
        .map_err(|_| format!("invalid --server: {server}"))?;

    Ok(Args {
        descriptor: descriptor.ok_or("--descriptor is required")?,
        host: host.to_string(),
        port,
        datadir: datadir.ok_or("--datadir is required")?,
        expect_balance,
        watch,
        header_scanner,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    balance: u64,
    tx_count: usize,
}

#[derive(Serialize)]
struct Line {
    balance: u64,
    tx_count: usize,
    elapsed_ms: u128,
}

enum Event {
    Bwk(Notification),
    Scanned,
    StdinClosed,
    WatchOver,
}

/// The account state once nothing it holds is still waiting on a proof: with
/// a header scanner, every confirmed tx must be `Verified` first.
fn settled_state(account: &Account, header_scanner: bool) -> Result<Option<State>, String> {
    let txs = account.scanner().tx_history();
    for tx in &txs {
        match tx.inclusion() {
            Inclusion::VerifyFailed { height, .. } => {
                return Err(format!("{} failed its proof at {height}", tx.txid()));
            }
            Inclusion::ConfirmedUnverified { .. } if header_scanner => return Ok(None),
            _ => {}
        }
    }
    Ok(Some(State {
        balance: account.scanner().spendable_coins().confirmed_balance,
        tx_count: txs.len(),
    }))
}

fn forward<T: Send + 'static>(
    receiver: mpsc::Receiver<T>,
    events: mpsc::Sender<Event>,
    wrap: fn(T) -> Event,
) {
    thread::spawn(move || {
        for item in receiver {
            if events.send(wrap(item)).is_err() {
                return;
            }
        }
    });
}

fn open_account(args: &Args) -> Result<Account, String> {
    let mut config = Config::new(
        None,
        ACCOUNT.to_string(),
        Network::Regtest,
        ScriptType::Descriptor(Box::new(args.descriptor.clone())),
        args.datadir.clone(),
        DIR_NAME.to_string(),
        Some(PersistenceKind::Sqlite),
    )
    .ok_or("a descriptor account needs no mnemonic")?;
    config
        .scanner
        .set_electrum(Some(args.host.clone()), Some(args.port));
    // Off unless asked: the other clients trust the confirmations the server
    // reports, with no header chain and no merkle proof.
    config.scanner.header_scanner = args.header_scanner;
    // Opened offline so the scan listener below is registered before the
    // first response can land.
    config.scanner.set_stay_offline(true);
    Account::try_new(config).map_err(|e| format!("cannot open the account: {e}"))
}

fn run(args: Args) -> Result<(), String> {
    let start = Instant::now();
    let mut account = open_account(&args)?;
    let (events, events_rx) = mpsc::channel();

    let notifications = account.receiver().ok_or("receiver already taken")?;
    forward(notifications, events.clone(), Event::Bwk);
    forward(
        account.scanner().scan_listeners().register(),
        events.clone(),
        |()| Event::Scanned,
    );
    let events_cloned = events.clone();
    thread::spawn(move || {
        let _ = io::stdin().read_to_end(&mut Vec::new());
        let _ = events_cloned.send(Event::StdinClosed);
    });

    account.start_electrum();

    let mut scanned = false;
    let mut reported: Option<State> = None;
    for event in events_rx {
        match event {
            // Once reported, the orchestrator drops the connection itself.
            Event::Bwk(Notification::Electrum(TxListenerNotif::Disconnected))
                if reported.is_none() =>
            {
                return Err("the Electrum connection dropped".to_string());
            }
            Event::Bwk(Notification::Electrum(TxListenerNotif::Error(e))) => {
                eprintln!("bench-bwk: listener error: {e}");
            }
            Event::Bwk(_) => {}
            Event::Scanned => scanned = true,
            Event::StdinClosed | Event::WatchOver => break,
        }
        // Before the first response the state is the one read from disk.
        if !scanned {
            continue;
        }
        let Some(state) = settled_state(&account, args.header_scanner)? else {
            continue;
        };
        let report = match reported {
            None => args.expect_balance.is_none_or(|b| b == state.balance),
            Some(last) => args.watch.is_some() && last != state,
        };
        if !report {
            continue;
        }
        if reported.is_none()
            && let Some(watch) = args.watch
        {
            let events_cloned = events.clone();
            thread::spawn(move || {
                thread::sleep(watch);
                let _ = events_cloned.send(Event::WatchOver);
            });
        }
        reported = Some(state);
        let line = Line {
            balance: state.balance,
            tx_count: state.tx_count,
            elapsed_ms: start.elapsed().as_millis(),
        };
        println!(
            "{}",
            serde_json::to_string(&line).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let result = parse_args(args.into_iter()).and_then(run);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bench-bwk: {e}");
            ExitCode::FAILURE
        }
    }
}
