//! Bench runner for bdk: syncs one watch-only `bdk_wallet` against an Electrum
//! server through `bdk_electrum`, the way the bdk_wallet `electrum` example
//! does, and prints its state as JSON lines, following the runner contract of
//! the orchestrator.

use std::{
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
    str::FromStr,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use bdk_electrum::{
    BdkElectrumClient,
    electrum_client::{self, ElectrumApi},
};
use bdk_wallet::{
    KeychainKind, PersistedWallet, Wallet,
    bitcoin::Network,
    miniscript::{Descriptor, DescriptorPublicKey},
    rusqlite::Connection,
};
use serde::Serialize;

const DB_FILE: &str = "bdk.sqlite";
const NETWORK: Network = Network::Regtest;
const STOP_GAP: usize = 20;
/// What the bdk_wallet `electrum` example uses.
const BATCH_SIZE: usize = 5;
/// Bounds of the backoff between two syncs under `--watch`. The longest one
/// must leave the orchestrator its quiet window.
const WATCH_FIRST_DELAY: Duration = Duration::from_secs(1);
const WATCH_MAX_DELAY: Duration = Duration::from_secs(32);

type Client = BdkElectrumClient<electrum_client::Client>;

#[derive(Debug)]
struct Args {
    receive: Descriptor<DescriptorPublicKey>,
    change: Descriptor<DescriptorPublicKey>,
    url: String,
    datadir: PathBuf,
    expect_balance: Option<u64>,
    watch: Option<Duration>,
    sync_every: Option<Duration>,
}

fn usage() -> &'static str {
    "bench-bdk - sync a bdk wallet and report its state

USAGE:
    bench-bdk --descriptor <d> --server <host:port> --datadir <dir> [OPTIONS]

The descriptor is a `<0;1>` multipath, split into the receive and the change
descriptors of the wallet.

OPTIONS:
    --expect-balance <sat>   log when the synced confirmed balance is not this
    --watch <secs>           keep syncing, reporting every state change, this long
    --sync-every <secs>      then sync again every <secs>, reporting every state
                             change, until stdin closes
"
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut descriptor = None;
    let mut server = None;
    let mut datadir = None;
    let mut expect_balance = None;
    let mut watch = None;
    let mut sync_every = None;

    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} requires a value"));
        match arg.as_str() {
            "--descriptor" => {
                let v = value()?;
                descriptor = Some(
                    Descriptor::<DescriptorPublicKey>::from_str(&v)
                        .map_err(|e| format!("invalid --descriptor: {e}"))?,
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
            "--sync-every" => {
                let v = value()?;
                let secs = v
                    .parse()
                    .map_err(|_| format!("invalid --sync-every: {v}"))?;
                sync_every = Some(Duration::from_secs(secs));
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    if watch.is_some() && sync_every.is_some() {
        return Err("--watch and --sync-every are exclusive".to_string());
    }
    let descriptor = descriptor.ok_or("--descriptor is required")?;
    let [receive, change]: [_; 2] = descriptor
        .into_single_descriptors()
        .map_err(|e| format!("invalid --descriptor: {e}"))?
        .try_into()
        .map_err(|_| "--descriptor must have a <0;1> multipath".to_string())?;

    Ok(Args {
        receive,
        change,
        url: format!("tcp://{}", server.ok_or("--server is required")?),
        datadir: datadir.ok_or("--datadir is required")?,
        expect_balance,
        watch,
        sync_every,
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
    StdinClosed,
    WatchOver,
}

fn state(wallet: &Wallet) -> State {
    State {
        balance: wallet.balance().confirmed.to_sat(),
        tx_count: wallet.transactions().count(),
    }
}

fn print_line(state: State, start: Instant) -> Result<(), String> {
    let line = Line {
        balance: state.balance,
        tx_count: state.tx_count,
        elapsed_ms: start.elapsed().as_millis(),
    };
    println!(
        "{}",
        serde_json::to_string(&line).map_err(|e| e.to_string())?
    );
    Ok(())
}

/// Opens the wallet persisted in `db`, or creates it. Returns whether it was
/// created.
fn open_wallet(
    args: &Args,
    db: &mut Connection,
) -> Result<(PersistedWallet<Connection>, bool), String> {
    let loaded = Wallet::load()
        .descriptor(KeychainKind::External, Some(args.receive.clone()))
        .descriptor(KeychainKind::Internal, Some(args.change.clone()))
        .check_network(NETWORK)
        .load_wallet(db)
        .map_err(|e| format!("cannot load the wallet: {e}"))?;
    if let Some(wallet) = loaded {
        return Ok((wallet, false));
    }
    let wallet = Wallet::create(args.receive.clone(), args.change.clone())
        .network(NETWORK)
        .create_wallet(db)
        .map_err(|e| format!("cannot create the wallet: {e}"))?;
    Ok((wallet, true))
}

fn full_scan(
    wallet: &mut PersistedWallet<Connection>,
    db: &mut Connection,
    client: &Client,
) -> Result<(), String> {
    client.populate_tx_cache(wallet.tx_graph().full_txs().map(|node| node.tx));
    let update = client
        .full_scan(wallet.start_full_scan(), STOP_GAP, BATCH_SIZE, false)
        .map_err(|e| format!("full scan failed: {e}"))?;
    wallet
        .apply_update(update)
        .map_err(|e| format!("cannot apply the full scan: {e}"))?;
    wallet
        .persist(db)
        .map_err(|e| format!("cannot persist the wallet: {e}"))?;
    Ok(())
}

fn sync(
    wallet: &mut PersistedWallet<Connection>,
    db: &mut Connection,
    client: &Client,
) -> Result<(), String> {
    client.populate_tx_cache(wallet.tx_graph().full_txs().map(|node| node.tx));
    let update = client
        .sync(wallet.start_sync_with_revealed_spks(), BATCH_SIZE, false)
        .map_err(|e| format!("sync failed: {e}"))?;
    wallet
        .apply_update(update)
        .map_err(|e| format!("cannot apply the sync: {e}"))?;
    wallet
        .persist(db)
        .map_err(|e| format!("cannot persist the wallet: {e}"))?;
    Ok(())
}

/// Whether the server pushed a new tip since the last call, the header
/// subscription being the one `bdk_electrum` makes on every scan.
fn new_block(client: &Client) -> Result<bool, String> {
    let mut any = false;
    while client
        .inner
        .block_headers_pop()
        .map_err(|e| format!("cannot read the header notifications: {e}"))?
        .is_some()
    {
        any = true;
    }
    Ok(any)
}

/// Syncs again with a growing delay until stdin closes or the watch is over,
/// reporting each state change. A change, or a new block, brings the delay
/// back to its shortest.
fn watch(
    wallet: &mut PersistedWallet<Connection>,
    db: &mut Connection,
    client: &Client,
    events: &mpsc::Receiver<Event>,
    mut last: State,
    start: Instant,
) -> Result<(), String> {
    let mut delay = WATCH_FIRST_DELAY;
    loop {
        match events.recv_timeout(delay) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Event::StdinClosed | Event::WatchOver) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(());
            }
        }
        delay = (delay * 2).min(WATCH_MAX_DELAY);
        // Once reported, the orchestrator drops the proxy itself.
        if let Err(e) = sync(wallet, db, client) {
            eprintln!("bench-bdk: {e}");
            continue;
        }
        let state = state(wallet);
        if new_block(client)? || state != last {
            delay = WATCH_FIRST_DELAY;
        }
        if state != last {
            last = state;
            print_line(state, start)?;
        }
    }
}

/// Syncs again every `interval` from the start of the last sync, as a wallet
/// polling on a timer does, until stdin closes, reporting each state change.
fn sync_every(
    wallet: &mut PersistedWallet<Connection>,
    db: &mut Connection,
    client: &Client,
    events: &mpsc::Receiver<Event>,
    interval: Duration,
    mut last: State,
    start: Instant,
) -> Result<(), String> {
    let mut next = Instant::now() + interval;
    loop {
        match events.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Event::StdinClosed | Event::WatchOver) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(());
            }
        }
        next = Instant::now() + interval;
        // The orchestrator stops the proxy before it closes stdin, a sync
        // can be cut by it.
        if let Err(e) = sync(wallet, db, client) {
            eprintln!("bench-bdk: {e}");
            continue;
        }
        let state = state(wallet);
        if state != last {
            last = state;
            print_line(state, start)?;
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let start = Instant::now();
    let (events, events_rx) = mpsc::channel();
    let events_cloned = events.clone();
    thread::spawn(move || {
        let _ = io::stdin().read_to_end(&mut Vec::new());
        let _ = events_cloned.send(Event::StdinClosed);
    });

    let db_path = args.datadir.join(DB_FILE);
    let mut db = Connection::open(&db_path)
        .map_err(|e| format!("cannot open {}: {e}", db_path.display()))?;
    let (mut wallet, created) = open_wallet(&args, &mut db)?;
    wallet.next_unused_address(KeychainKind::External);
    wallet
        .persist(&mut db)
        .map_err(|e| format!("cannot persist the wallet: {e}"))?;

    let client = BdkElectrumClient::new(
        electrum_client::Client::new(&args.url)
            .map_err(|e| format!("cannot connect to {}: {e}", args.url))?,
    );
    if created {
        full_scan(&mut wallet, &mut db, &client)?;
    } else {
        sync(&mut wallet, &mut db, &client)?;
    }

    // A sync has one final state: it is reported whatever its balance, the
    // orchestrator tells a missed payment from a match.
    let synced = state(&wallet);
    if let Some(expected) = args.expect_balance
        && expected != synced.balance
    {
        eprintln!(
            "bench-bdk: synced a balance of {} sat, {expected} expected",
            synced.balance
        );
    }
    print_line(synced, start)?;

    match (args.watch, args.sync_every) {
        (Some(secs), _) => {
            thread::spawn(move || {
                thread::sleep(secs);
                let _ = events.send(Event::WatchOver);
            });
            watch(&mut wallet, &mut db, &client, &events_rx, synced, start)
        }
        (None, Some(interval)) => sync_every(
            &mut wallet,
            &mut db,
            &client,
            &events_rx,
            interval,
            synced,
            start,
        ),
        (None, None) => {
            let _ = events_rx.recv();
            Ok(())
        }
    }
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
            eprintln!("bench-bdk: {e}");
            ExitCode::FAILURE
        }
    }
}
