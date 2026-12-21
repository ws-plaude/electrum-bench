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
    sync::Arc,
    thread,
    time::Duration,
};

use crate::{
    error::Error,
    fixture::Keys,
    idle::BLOCK_INTERVAL,
    profile::Profile,
    report::Wire,
    results::{MATRIX_FILE, Matrix, NA_FILE, NotApplicable, VERSIONS_FILE, run_file},
    runner::{RUNNERS, Runner, Track},
    scenario::{Cell, Payment, Scenario},
    stats::Spread,
};

const REV_VAR: &str = "ELECTRUM_BENCH_REV";
/// A JSON file naming the version of every pinned piece, written by the flake.
const VERSIONS_VAR: &str = "ELECTRUM_BENCH_VERSIONS";
const DEFAULT_REPEAT: usize = 5;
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
    track: Track,
    clients: Vec<&'static Runner>,
    scenarios: Vec<Scenario>,
    profiles: Vec<Profile>,
    repeat: usize,
    results: PathBuf,
    open_for: Duration,
}

fn usage() -> &'static str {
    "electrum-bench - measure how Electrum clients scan a wallet

USAGE:
    electrum-bench (--all | [--client <name>]... [--scenario <id>]... [--profile <name>]...)
                   [OPTIONS]
    electrum-bench report [--results <dir>] [--rev <rev>] [--out <file>]

    Each of --client, --scenario and --profile can be repeated; one left out
    selects all of its kind. --all selects the whole matrix of the track.

    `report` reads <results>/<rev>/ and writes the markdown report to <out>
    (default: REPORT.md) and <results>/<rev>/summary.csv. <rev> defaults to
    the flake revision of the bench.

OPTIONS:
    --track <main|headers>   the set of clients compared (default: main)
    --server <local>         the Electrum server to measure against (default: local)
    --repeat <n>             runs per cell (default: 5)
    --idle-secs <n>          how long live-idle keeps the wallet open after its sync,
                             in real seconds (default: 600, at least 120)
    --results <dir>          where results are written (default: results)
    -h, --help               print this help

CLIENTS:     main: bwk, bwk-headers, electrum, bdk, gdk, sparrow, bluewallet,
                   nunchuk
             headers: bwk-headers, electrum
SCENARIOS:   initial-empty, initial-funded, restart-idle, restart-blocks,
             restart-newtx, restart-gap, live-incoming, live-idle (small and
             large only, its cells run in parallel with the rest)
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
    let mut track = Track::Main;
    let mut clients = Vec::new();
    let mut scenarios = Vec::new();
    let mut profiles = Vec::new();
    let mut all = false;
    let mut repeat = DEFAULT_REPEAT;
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
            "--track" => track = value()?.parse()?,
            "--client" => clients.push(Runner::find(&value()?)?),
            "--scenario" => scenarios.push(value()?.parse()?),
            "--profile" => profiles.push(value()?.parse()?),
            "--all" => all = true,
            "--repeat" => {
                let v = value()?;
                repeat = v
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| Error::Args(format!("invalid --repeat: {v}")))?;
            }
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
    if let Some(runner) = clients.iter().find(|r| !r.tracks.contains(&track)) {
        return Err(Error::Args(format!(
            "{} is not in the {track} track",
            runner.name
        )));
    }
    if clients.is_empty() {
        clients = RUNNERS
            .iter()
            .filter(|r| r.tracks.contains(&track))
            .collect();
    }
    if scenarios.is_empty() {
        scenarios = Scenario::ALL.to_vec();
    }
    if profiles.is_empty() {
        profiles = Profile::ALL.to_vec();
    }
    Ok(Args {
        server,
        track,
        clients,
        scenarios,
        profiles,
        repeat,
        results,
        open_for,
    })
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

/// Prints one line per cell, and every repeat when they drift.
fn summarize(
    label: &str,
    wires: &[Wire],
    sync_ms: &[Option<u64>],
    elapsed_ms: &[Option<u64>],
    payments: &[Option<Payment>],
) {
    let w = wires[0];
    let rtt_min = wires.iter().map(|w| w.round_trips).min().unwrap_or(0);
    let rtt_max = wires.iter().map(|w| w.round_trips).max().unwrap_or(0);
    let drift = if drifts(wires) { "  DRIFT" } else { "" };
    println!(
        "{label}: up {} down {} calls {} rtt {rtt_min}..{rtt_max} conns {} sync {} elapsed {}{}{drift}",
        w.bytes_up,
        w.bytes_down,
        w.calls,
        w.connections,
        timing(sync_ms),
        timing(elapsed_ms),
        missed(payments),
    );
    if !drift.is_empty() {
        for (n, w) in wires.iter().enumerate() {
            println!(
                "    run-{}: up {} down {} calls {}",
                n + 1,
                w.bytes_up,
                w.bytes_down,
                w.calls
            );
        }
    }
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<(), Error> {
    let json = serde_json::to_string_pretty(value).map_err(|source| Error::Json {
        what: path.display().to_string(),
        source,
    })?;
    fs::write(path, json).map_err(Error::io(path))
}

/// Runs every repeat of one cell and writes its results into `out`. Returns
/// whether every run was fully attributed.
fn run_cell(
    cell: &Cell,
    label: &str,
    repeat: usize,
    work: &Path,
    out: &Path,
) -> Result<bool, Error> {
    fs::create_dir_all(out).map_err(Error::io(out))?;
    let mut wires = Vec::with_capacity(repeat);
    let mut sync_ms = Vec::with_capacity(repeat);
    let mut elapsed_ms = Vec::with_capacity(repeat);
    let mut payments = Vec::with_capacity(repeat);
    let mut attributed = true;
    for n in 1..=repeat {
        let dir = work.join(format!("run-{n}"));
        let (run, trace) = cell.run(&dir)?;
        write_json(&out.join(run_file(n)), &run)?;
        let trace_out = out.join(format!("run-{n}.jsonl"));
        fs::copy(&trace, &trace_out).map_err(Error::io(&trace))?;
        let wire = run.report.wire();
        if wire.unattributed > 0 {
            eprintln!(
                "WARNING: {} unattributed elements in {}",
                wire.unattributed,
                out.join(run_file(n)).display()
            );
            attributed = false;
        }
        wires.push(wire);
        sync_ms.push(run.sync_ms);
        elapsed_ms.push(run.states.first().map(|s| s.elapsed_ms));
        payments.push(run.payment);
        fs::remove_dir_all(&dir).map_err(Error::io(&dir))?;
    }
    summarize(label, &wires, &sync_ms, &elapsed_ms, &payments);
    Ok(attributed)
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

fn run_matrix(args: &Args, rev: &str, work: &Path) -> Result<bool, Error> {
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
    let out = rev_dir.join(args.track.name()).join(&args.server);
    fs::create_dir_all(&out).map_err(Error::io(&out))?;
    let matrix = Matrix {
        date: time::OffsetDateTime::now_utc().date().to_string(),
        repeat: args.repeat,
    };
    write_json(&out.join(MATRIX_FILE), &matrix)?;

    // live-idle cells last real minutes and idle most of it: each runs in a
    // thread of its own, next to the rest of the matrix.
    thread::scope(|scope| {
        let mut attributed = true;
        let mut idle_cells = Vec::new();
        for &profile in &args.profiles {
            let cells: Vec<(&Runner, Scenario)> = args
                .clients
                .iter()
                .flat_map(|&runner| {
                    args.scenarios
                        .iter()
                        .filter(|sc| sc.applies_to(profile))
                        .map(move |&sc| (runner, sc))
                })
                .collect();
            if cells.is_empty() {
                continue;
            }
            println!("funding profile {profile}");
            let profile_work = work.join(profile.name());
            let chain = Arc::new(profile::build(
                profile,
                &keys,
                &profile_work.join("template"),
            )?);
            for (runner, scenario) in cells {
                let cell_out = out
                    .join(runner.name)
                    .join(scenario.name())
                    .join(profile.name());
                let label = format!("{:<14} {:<15} {profile:<7}", runner.name, scenario.name());
                if let Some(reason) = runner.unsupported_reason(scenario) {
                    skip_cell(&label, reason, &cell_out)?;
                    continue;
                }
                let cell_work = profile_work.join(runner.name).join(scenario.name());
                let chain_cloned = chain.clone();
                let keys = &keys;
                let run = move || {
                    let cell = Cell {
                        keys,
                        runner,
                        scenario,
                        chain: &chain_cloned,
                        open_for: args.open_for,
                    };
                    run_cell(&cell, &label, args.repeat, &cell_work, &cell_out)
                };
                if scenario == Scenario::LiveIdle {
                    idle_cells.push(scope.spawn(run));
                } else {
                    attributed &= run()?;
                }
            }
        }
        for cell in idle_cells {
            attributed &= cell.join().expect("a live-idle cell does not panic")?;
        }
        Ok(attributed)
    })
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
