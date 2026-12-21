//! electrum-bench: measures how Electrum clients scan the same wallet, each
//! run behind a fresh bwk-mitm, on a local regtest chain.

mod chart;
mod error;
mod fixture;
mod idle;
mod markdown;
mod mitm;
mod node;
mod profile;
mod report;
mod results;
mod runner;
mod scenario;
mod stats;
mod summary;
mod trace;
mod wait;

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    error::Error,
    fixture::Keys,
    idle::BLOCK_INTERVAL,
    profile::{Chain, Profile},
    report::Wire,
    results::{MATRIX_FILE, Matrix, NA_FILE, NotApplicable, VERSIONS_FILE, run_file},
    runner::{RUNNERS, Runner, Track},
    scenario::{Cell, Payment, Scenario, sync_snapshot},
    stats::Spread,
};

const REV_VAR: &str = "ELECTRUM_BENCH_REV";
/// A JSON file naming the version of every pinned piece, written by the flake.
const VERSIONS_VAR: &str = "ELECTRUM_BENCH_VERSIONS";
const DEFAULT_REPEAT: usize = 3;
/// A cell whose first run takes this long or more runs once: its numbers
/// hold still across repeats, and its time is dominated by the client.
const SHORT_RUN: Duration = Duration::from_secs(10);
const DEFAULT_IDLE_SECS: u64 = 600;
/// `live-idle` lasts at least this many block intervals, so it mines a block
/// and sees it settle.
const MIN_IDLE_BLOCKS: u32 = 2;
const LOCAL: &str = "local";
const DEFAULT_RESULTS: &str = "results";
const DEFAULT_REPORT: &str = "REPORT.md";
const SUMMARY_FILE: &str = "summary.csv";
const CHARTS_DIR: &str = "charts";

enum Command {
    Bench(Args),
    Report(ReportArgs),
}

struct ReportArgs {
    results: PathBuf,
    rev: Option<String>,
    out: PathBuf,
}

struct Args {
    server: String,
    tracks: Vec<Track>,
    clients: Vec<&'static Runner>,
    scenarios: Vec<Scenario>,
    profiles: Vec<Profile>,
    repeat: usize,
    jobs: usize,
    results: PathBuf,
    open_for: Duration,
}

fn usage() -> &'static str {
    "electrum-bench - measure how Electrum clients scan a wallet

USAGE:
    electrum-bench (--all | [--client <name>]... [--scenario <id>]... [--profile <name>]...)
                   [OPTIONS]
    electrum-bench report [--results <dir>] [--rev <rev>] [--out <file>]

    Each of --track, --client, --scenario and --profile can be repeated; one
    left out selects all of its kind, but the track defaults to main. --all
    selects the whole matrix of the tracks. A cell in several tracks runs once
    and is written to each.

    `report` reads <results>/<rev>/ and writes the markdown report to <out>
    (default: REPORT.md) and <results>/<rev>/summary.csv. <rev> defaults to
    the flake revision of the bench.

OPTIONS:
    --track <main|headers>   a set of clients compared (default: main)
    --server <local>         the Electrum server to measure against (default: local)
    --repeat <n>             runs of a cell whose first run is under 10 s (default: 3);
                             a longer cell runs once
    --jobs <n>               runs at once (default: half the CPUs)
    --idle-secs <n>          how long live-idle keeps the wallet open after its sync,
                             in real seconds (default: 600, at least 120)
    --results <dir>          where results are written (default: results)
    -h, --help               print this help

CLIENTS:     main: bwk, bwk-headers, electrum, bdk, gdk, sparrow, bluewallet,
                   nunchuk
             headers: bwk-headers, electrum
SCENARIOS:   initial-empty, initial-funded, restart-idle, restart-blocks,
             restart-newtx, restart-gap, live-incoming, live-idle (small and
             large only, run once each, all at once next to the rest)
PROFILES:    empty, small, medium, large
"
}

fn parse_report_args(mut args: impl Iterator<Item = String>) -> Result<ReportArgs, Error> {
    let mut report = ReportArgs {
        results: PathBuf::from(DEFAULT_RESULTS),
        rev: None,
        out: PathBuf::from(DEFAULT_REPORT),
    };
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| Error::Args(format!("{arg} requires a value")))
        };
        match arg.as_str() {
            "--results" => report.results = PathBuf::from(value()?),
            "--rev" => report.rev = Some(value()?),
            "--out" => report.out = PathBuf::from(value()?),
            other => return Err(Error::Args(format!("unknown argument: {other}"))),
        }
    }
    Ok(report)
}

fn parse_command(args: Vec<String>) -> Result<Command, Error> {
    let mut args = args.into_iter().peekable();
    if args.next_if(|a| a == "report").is_some() {
        return parse_report_args(args).map(Command::Report);
    }
    parse_args(args).map(Command::Bench)
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, Error> {
    let mut server = LOCAL.to_string();
    let mut tracks = Vec::new();
    let mut clients = Vec::new();
    let mut scenarios = Vec::new();
    let mut profiles = Vec::new();
    let mut all = false;
    let mut repeat = DEFAULT_REPEAT;
    let mut jobs = thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1));
    let mut results = PathBuf::from(DEFAULT_RESULTS);
    let min_idle = BLOCK_INTERVAL * MIN_IDLE_BLOCKS;
    let mut open_for = Duration::from_secs(DEFAULT_IDLE_SECS);

    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| Error::Args(format!("{arg} requires a value")))
        };
        match arg.as_str() {
            "--server" => server = value()?,
            "--track" => tracks.push(value()?.parse()?),
            "--client" => clients.push(Runner::find(&value()?)?),
            "--scenario" => scenarios.push(value()?.parse()?),
            "--profile" => profiles.push(value()?.parse()?),
            "--all" => all = true,
            "--repeat" => repeat = positive(&arg, &value()?)?,
            "--jobs" => jobs = positive(&arg, &value()?)?,
            "--results" => results = PathBuf::from(value()?),
            "--idle-secs" => {
                let v = value()?;
                open_for = v
                    .parse()
                    .ok()
                    .map(Duration::from_secs)
                    .filter(|d| *d >= min_idle)
                    .ok_or_else(|| {
                        Error::Args(format!(
                            "invalid --idle-secs: {v}, at least {} expected",
                            min_idle.as_secs()
                        ))
                    })?;
            }
            other => return Err(Error::Args(format!("unknown argument: {other}"))),
        }
    }

    if server != LOCAL {
        return Err(Error::Args(format!("unknown server: {server}")));
    }
    let filtered = !(clients.is_empty() && scenarios.is_empty() && profiles.is_empty());
    if all == filtered {
        return Err(Error::Args(
            "pass either --all or at least one of --client, --scenario, --profile".to_string(),
        ));
    }
    if tracks.is_empty() {
        tracks.push(Track::Main);
    }
    tracks.dedup();
    let in_tracks = |r: &Runner| tracks.iter().any(|t| r.tracks.contains(t));
    if let Some(runner) = clients.iter().find(|r| !in_tracks(r)) {
        return Err(Error::Args(format!(
            "{} is in none of the tracks selected",
            runner.name
        )));
    }
    if clients.is_empty() {
        clients = RUNNERS.iter().filter(|r| in_tracks(r)).collect();
    }
    if scenarios.is_empty() {
        scenarios = Scenario::ALL.to_vec();
    }
    if profiles.is_empty() {
        profiles = Profile::ALL.to_vec();
    }
    Ok(Args {
        server,
        tracks,
        clients,
        scenarios,
        profiles,
        repeat,
        jobs,
        results,
        open_for,
    })
}

fn positive(arg: &str, value: &str) -> Result<usize, Error> {
    value
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::Args(format!("invalid {arg}: {value}")))
}

/// Bytes and calls of every repeat must match; a mismatch is drift.
fn drifts(wires: &[Wire]) -> bool {
    let key = |w: &Wire| (w.bytes_up, w.bytes_down, w.calls);
    wires.iter().any(|w| key(w) != key(&wires[0]))
}

/// The spread of the runs that have a time, `-` when none has.
fn timing(values: &[Option<u64>]) -> String {
    match Spread::of(values.iter().flatten().copied()) {
        Some(s) => format!("{}ms ({}..{})", s.median, s.min, s.max),
        None => "-".to_string(),
    }
}

/// How many runs missed the scenario's incoming payment, if it has one.
fn missed(payments: &[Option<Payment>]) -> String {
    if payments.iter().all(Option::is_none) {
        return String::new();
    }
    let missed = payments
        .iter()
        .filter(|p| **p == Some(Payment::Missed))
        .count();
    format!(" missed {missed}/{}", payments.len())
}

/// What the summary keeps of a run once it is written.
struct Outcome {
    wire: Wire,
    sync_ms: Option<u64>,
    elapsed_ms: Option<u64>,
    payment: Option<Payment>,
}

/// One line per cell, and one per repeat when they drift.
fn summarize(label: &str, runs: &[Outcome]) -> String {
    let wires: Vec<Wire> = runs.iter().map(|r| r.wire).collect();
    let sync_ms: Vec<Option<u64>> = runs.iter().map(|r| r.sync_ms).collect();
    let elapsed_ms: Vec<Option<u64>> = runs.iter().map(|r| r.elapsed_ms).collect();
    let payments: Vec<Option<Payment>> = runs.iter().map(|r| r.payment).collect();
    let w = wires[0];
    let rtt_min = wires.iter().map(|w| w.round_trips).min().unwrap_or(0);
    let rtt_max = wires.iter().map(|w| w.round_trips).max().unwrap_or(0);
    let drift = if drifts(&wires) { "  DRIFT" } else { "" };
    let mut out = format!(
        "{label}: up {} down {} calls {} rtt {rtt_min}..{rtt_max} conns {} sync {} elapsed {}{}{drift}\n",
        w.bytes_up,
        w.bytes_down,
        w.calls,
        w.connections,
        timing(&sync_ms),
        timing(&elapsed_ms),
        missed(&payments),
    );
    if !drift.is_empty() {
        for (n, w) in wires.iter().enumerate() {
            out.push_str(&format!(
                "    run-{}: up {} down {} calls {}\n",
                n + 1,
                w.bytes_up,
                w.bytes_down,
                w.calls
            ));
        }
    }
    out
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<(), Error> {
    let json = serde_json::to_string_pretty(value).map_err(|source| Error::Json {
        what: path.display().to_string(),
        source,
    })?;
    fs::write(path, json).map_err(Error::io(path))
}

/// A cell of the matrix, the directories its runs are written to, one per
/// track it is in, and the outcome of each run.
struct Planned<'a> {
    cell: Cell<'a>,
    label: String,
    work: PathBuf,
    outs: Vec<PathBuf>,
    runs: Mutex<Vec<Option<Outcome>>>,
}

impl Planned<'_> {
    /// Runs repeat `n` and writes it to every track of the cell. Returns how
    /// long the run took.
    fn run(&self, n: usize) -> Result<Duration, Error> {
        let start = Instant::now();
        let dir = self.work.join(format!("run-{n}"));
        let (run, trace) = self.cell.run(&dir)?;
        let took = start.elapsed();
        for out in &self.outs {
            write_json(&out.join(run_file(n)), &run)?;
            let trace_out = out.join(format!("run-{n}.jsonl"));
            fs::copy(&trace, &trace_out).map_err(Error::io(&trace))?;
        }
        fs::remove_dir_all(&dir).map_err(Error::io(&dir))?;
        if run.wire.unattributed > 0 {
            eprintln!(
                "WARNING: {} unattributed elements in {}",
                run.wire.unattributed,
                self.outs[0].join(run_file(n)).display()
            );
        }
        let mut runs = self.runs.lock().expect("no run panics holding it");
        if runs.len() < n {
            runs.resize_with(n, || None);
        }
        runs[n - 1] = Some(Outcome {
            wire: run.wire,
            sync_ms: run.sync_ms,
            elapsed_ms: run.states.first().map(|s| s.elapsed_ms),
            payment: run.payment,
        });
        println!("{} run-{n}: {} s", self.label, took.as_secs());
        Ok(took)
    }

    /// The summary of the runs done, and whether every one was fully
    /// attributed.
    fn summary(&self) -> (String, bool) {
        let runs = self.runs.lock().expect("no run panics holding it");
        let runs: Vec<&Outcome> = runs.iter().flatten().collect();
        let attributed = runs.iter().all(|r| r.wire.unattributed == 0);
        let owned: Vec<Outcome> = runs
            .iter()
            .map(|r| Outcome {
                wire: r.wire,
                sync_ms: r.sync_ms,
                elapsed_ms: r.elapsed_ms,
                payment: r.payment,
            })
            .collect();
        (summarize(&self.label, &owned), attributed)
    }
}

/// Runs `work` on every item on `workers` threads, and returns what each
/// returned, in order. Stops handing out items at the first error, and
/// returns it.
fn pool<T: Sync, R: Send>(
    items: &[T],
    workers: usize,
    label: impl Fn(&T) -> String + Sync,
    work: impl Fn(&T) -> Result<R, Error> + Sync,
) -> Result<Vec<R>, Error> {
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    let failed = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        return;
                    };
                    if failed.lock().expect("no work panics holding it").is_some() {
                        return;
                    }
                    match work(item) {
                        Ok(result) => {
                            done.lock().expect("no work panics holding it")[index] = Some(result);
                        }
                        Err(e) => {
                            eprintln!("error: {}: {e}", label(item));
                            failed
                                .lock()
                                .expect("no work panics holding it")
                                .get_or_insert(e);
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().expect("no work panics holding it") {
        return Err(e);
    }
    Ok(done
        .into_inner()
        .expect("no work panics holding it")
        .into_iter()
        .map(|r| r.expect("every item ran without an error"))
        .collect())
}

/// Records a cell the client cannot run as N/A, with its reason.
fn skip_cell(label: &str, reason: &'static str, out: &Path) -> Result<(), Error> {
    fs::create_dir_all(out).map_err(Error::io(out))?;
    let na = NotApplicable {
        reason: reason.to_string(),
    };
    write_json(&out.join(NA_FILE), &na)?;
    println!("{label}: N/A ({reason})");
    Ok(())
}

/// Funds every profile at once, each on a bitcoind of its own.
fn build_chains(profiles: &[Profile], keys: &Keys, work: &Path) -> Result<Vec<Chain>, Error> {
    let start = Instant::now();
    thread::scope(|scope| {
        let builds: Vec<_> = profiles
            .iter()
            .map(|&profile| {
                scope.spawn(move || {
                    let chain =
                        profile::build(profile, keys, &work.join(profile.name()).join("chain"));
                    println!(
                        "funded profile {profile} in {} s",
                        start.elapsed().as_secs()
                    );
                    chain
                })
            })
            .collect();
        builds
            .into_iter()
            .map(|build| build.join().expect("a profile build does not panic"))
            .collect()
    })
}

/// Syncs each client of `needed` once on its chain, in its directory.
/// Returns the datadirs, in the order of `needed`.
fn sync_snapshots(
    needed: &[(&Runner, &Chain, PathBuf)],
    keys: &Keys,
    jobs: usize,
) -> Result<Vec<PathBuf>, Error> {
    pool(
        needed,
        jobs,
        |(runner, _, dir)| format!("{} snapshot in {}", runner.name, dir.display()),
        |&(runner, chain, ref dir)| sync_snapshot(keys, runner, chain, dir),
    )
}

fn run_matrix(args: &Args, rev: &str, work: &Path) -> Result<bool, Error> {
    let start = Instant::now();
    let keys = Keys::derive()?;
    let rev_dir = args.results.join(rev);
    fs::create_dir_all(&rev_dir).map_err(Error::io(&rev_dir))?;
    write_json(&rev_dir.join("fixture.json"), &keys)?;
    let versions = PathBuf::from(std::env::var(VERSIONS_VAR).map_err(|_| Error::NoVersions)?);
    // Read and written rather than copied: a copy keeps the read-only mode
    // of the store file, and the next run could not replace it.
    let raw = fs::read(&versions).map_err(Error::io(&versions))?;
    let versions_out = rev_dir.join(VERSIONS_FILE);
    fs::write(&versions_out, raw).map_err(Error::io(&versions_out))?;
    let matrix = Matrix {
        date: time::OffsetDateTime::now_utc().date().to_string(),
        repeat: args.repeat,
    };
    let track_dir = |track: Track| rev_dir.join(track.name()).join(&args.server);
    for &track in &args.tracks {
        let out = track_dir(track);
        fs::create_dir_all(&out).map_err(Error::io(&out))?;
        write_json(&out.join(MATRIX_FILE), &matrix)?;
    }

    let profiles: Vec<Profile> = args
        .profiles
        .iter()
        .copied()
        .filter(|&p| args.scenarios.iter().any(|sc| sc.applies_to(p)))
        .collect();
    let chains = build_chains(&profiles, &keys, work)?;

    let mut wanted = Vec::new();
    // The largest profile first: its runs are the longest.
    for (&profile, chain) in profiles.iter().zip(&chains).rev() {
        for &runner in &args.clients {
            for &scenario in args.scenarios.iter().filter(|sc| sc.applies_to(profile)) {
                let outs: Vec<PathBuf> = args
                    .tracks
                    .iter()
                    .filter(|t| runner.tracks.contains(t))
                    .map(|&t| {
                        track_dir(t)
                            .join(runner.name)
                            .join(scenario.name())
                            .join(profile.name())
                    })
                    .collect();
                let label = format!("{:<14} {:<15} {profile:<7}", runner.name, scenario.name());
                if let Some(reason) = runner.unsupported_reason(scenario) {
                    for out in &outs {
                        skip_cell(&label, reason, out)?;
                    }
                    continue;
                }
                for out in &outs {
                    fs::create_dir_all(out).map_err(Error::io(out))?;
                }
                wanted.push((profile, chain, runner, scenario, label, outs));
            }
        }
    }

    let mut needed: Vec<(&Runner, &Chain, PathBuf)> = Vec::new();
    for (profile, chain, runner, scenario, _, _) in &wanted {
        let dir = work.join(profile.name()).join(runner.name).join("snapshot");
        if scenario.reopens() && !needed.iter().any(|(_, _, d)| *d == dir) {
            needed.push((runner, chain, dir));
        }
    }
    let snapshots_start = Instant::now();
    let snapshots = sync_snapshots(&needed, &keys, args.jobs)?;
    println!(
        "synced {} snapshots in {} s",
        snapshots.len(),
        snapshots_start.elapsed().as_secs()
    );

    let cells: Vec<Planned> = wanted
        .into_iter()
        .map(|(profile, chain, runner, scenario, label, outs)| {
            let snapshot_dir = work.join(profile.name()).join(runner.name).join("snapshot");
            let snapshot = scenario
                .reopens()
                .then(|| {
                    needed
                        .iter()
                        .position(|(_, _, dir)| *dir == snapshot_dir)
                        .map(|i| snapshots[i].as_path())
                })
                .flatten();
            Planned {
                cell: Cell {
                    keys: &keys,
                    runner,
                    scenario,
                    chain,
                    open_for: args.open_for,
                    snapshot,
                },
                label,
                work: work
                    .join(profile.name())
                    .join(runner.name)
                    .join(scenario.name()),
                outs,
                runs: Mutex::new(Vec::new()),
            }
        })
        .collect();

    // live-idle cells last real minutes and idle most of it: they all run
    // at once on threads of their own, next to the pool.
    let (idle, rest): (Vec<&Planned>, Vec<&Planned>) = cells
        .iter()
        .partition(|p| p.cell.scenario == Scenario::LiveIdle);
    thread::scope(|scope| {
        let idle_runs: Vec<_> = idle
            .iter()
            .map(|planned| scope.spawn(move || planned.run(1)))
            .collect();
        let firsts = pool(&rest, args.jobs, |p| p.label.clone(), |p| p.run(1))?;
        let repeats: Vec<(&Planned, usize)> = rest
            .iter()
            .zip(&firsts)
            .filter(|(_, took)| **took < SHORT_RUN)
            .flat_map(|(&planned, _)| (2..=args.repeat).map(move |n| (planned, n)))
            .collect();
        pool(
            &repeats,
            args.jobs,
            |(p, n)| format!("{} run-{n}", p.label),
            |&(p, n)| p.run(n),
        )?;
        for idle_run in idle_runs {
            idle_run.join().expect("a live-idle run does not panic")?;
        }
        Ok::<(), Error>(())
    })?;

    let mut attributed = true;
    for planned in &cells {
        let (summary, all) = planned.summary();
        print!("{summary}");
        attributed &= all;
    }
    println!(
        "{} cells on {} jobs in {} s",
        cells.len(),
        args.jobs,
        start.elapsed().as_secs()
    );
    Ok(attributed)
}

fn run(args: Args) -> Result<bool, Error> {
    let rev = std::env::var(REV_VAR).map_err(|_| Error::NoRev)?;
    let work = tempfile::Builder::new()
        .prefix("electrum-bench-")
        .tempdir()
        .map_err(Error::io(std::env::temp_dir()))?;
    let result = run_matrix(&args, &rev, work.path());
    if result.is_err() {
        eprintln!("work dir kept for inspection: {}", work.keep().display());
    }
    result
}

/// Writes the report and the summary of one revision's results.
fn report(args: ReportArgs) -> Result<(), Error> {
    let rev = match args.rev {
        Some(rev) => rev,
        None => std::env::var(REV_VAR).map_err(|_| Error::NoRev)?,
    };
    let results = results::read(&args.results, &rev)?;
    let summary = results.dir.join(SUMMARY_FILE);
    fs::write(&summary, summary::render(&results)).map_err(Error::io(&summary))?;
    let charts = results.dir.join(CHARTS_DIR);
    // Linked from the report, so relative to its directory when they are in it.
    let chart_link = args
        .out
        .parent()
        .and_then(|dir| charts.strip_prefix(dir).ok())
        .unwrap_or(&charts);
    let report = markdown::render(&results, chart_link);
    fs::write(&args.out, report.markdown).map_err(Error::io(&args.out))?;
    if !report.charts.is_empty() {
        fs::create_dir_all(&charts).map_err(Error::io(&charts))?;
    }
    for chart in &report.charts {
        let path = charts.join(&chart.name);
        fs::write(&path, &chart.svg).map_err(Error::io(&path))?;
    }
    println!(
        "wrote {}, {} and {} charts",
        args.out.display(),
        summary.display(),
        report.charts.len()
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{}", usage());
        return ExitCode::SUCCESS;
    }
    let outcome = parse_command(args).and_then(|command| match command {
        Command::Bench(args) => run(args),
        Command::Report(args) => report(args).map(|()| true),
    });
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("some runs had unattributed elements, see the warnings above");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
