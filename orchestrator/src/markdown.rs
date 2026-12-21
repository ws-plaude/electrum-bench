//! Renders the results of a flake revision as REPORT.md.

use std::{cmp::Reverse, collections::BTreeSet, path::Path};

use crate::{
    chart::{self, Series},
    idle::{BLOCK_INTERVAL, BLOCK_WINDOW_SECS, MAINNET_BLOCKS_PER_HOUR, Open},
    profile::Profile,
    report::MethodStats,
    results::{CellResults, Measure, Outcome, Results, TrackResults},
    runner::{KeepOpen, Runner},
    scenario::{Payment, Run, Scenario},
    stats::Spread,
};

const METHODOLOGY: &str = "METHODOLOGY.md";
/// The scenarios broken down per method, and followed across profiles.
const DETAILED: [Scenario; 2] = [Scenario::InitialFunded, Scenario::RestartIdle];
const FUNDED: [Profile; 3] = [Profile::Small, Profile::Medium, Profile::Large];
const TOTALS_HEADERS: [&str; 9] = [
    "client",
    "runs",
    "bytes up",
    "bytes down",
    "calls",
    "round-trips",
    "conns",
    "sync ms",
    "runner ms",
];
const IDLE_PROFILES: [Profile; 2] = [Profile::Small, Profile::Large];
const IDLE_HEADERS: [&str; 10] = [
    "client",
    "runs",
    "reopen sync bytes",
    "open bytes up",
    "open bytes down",
    "idle bytes/h",
    "bytes per block",
    "MB/h at 6 blocks/h",
    "MB per 24 h",
    "note",
];
const BYTES_PER_MB: f64 = 1e6;
const BWK: &str = "bwk";
const BWK_HEADERS: &str = "bwk-headers";
/// Added to the totals of a scenario with an incoming payment.
const PAYMENT_HEADER: &str = "payment";
const NOTE_HEADER: &str = "note";

/// How the per-method breakdown groups Electrum methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Subscriptions,
    History,
    TxBodies,
    HeadersProofs,
    Server,
    Other,
}

impl Group {
    const ALL: [Group; 6] = [
        Group::Subscriptions,
        Group::History,
        Group::TxBodies,
        Group::HeadersProofs,
        Group::Server,
        Group::Other,
    ];

    fn name(self) -> &'static str {
        match self {
            Group::Subscriptions => "subscriptions",
            Group::History => "history",
            Group::TxBodies => "tx bodies",
            Group::HeadersProofs => "headers and proofs",
            Group::Server => "server",
            Group::Other => "other",
        }
    }

    fn of(method: &str) -> Self {
        match method {
            "blockchain.scripthash.subscribe"
            | "blockchain.scripthash.unsubscribe"
            | "blockchain.headers.subscribe" => Group::Subscriptions,
            "blockchain.scripthash.get_history"
            | "blockchain.scripthash.get_balance"
            | "blockchain.scripthash.listunspent"
            | "blockchain.scripthash.get_mempool" => Group::History,
            "blockchain.transaction.get" => Group::TxBodies,
            "blockchain.block.header"
            | "blockchain.block.headers"
            | "blockchain.transaction.get_merkle"
            | "blockchain.transaction.id_from_pos" => Group::HeadersProofs,
            m if m.starts_with("server.") => Group::Server,
            _ => Group::Other,
        }
    }
}

/// `1234567` as `1,234,567`.
fn num(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i != 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A count that should not move across repeats: its value, or `min..max`.
fn count(spread: Spread) -> String {
    if spread.is_stable() {
        num(spread.min)
    } else {
        format!("{}..{}", num(spread.min), num(spread.max))
    }
}

/// A duration over the runs that have one: its median, then `(min..max)`.
fn timing(values: impl IntoIterator<Item = Option<u64>>) -> String {
    match Spread::of(values.into_iter().flatten()) {
        Some(s) => format!("{} ({}..{})", num(s.median), num(s.min), num(s.max)),
        None => "-".to_string(),
    }
}

/// `n` rounded, with thousands separators and its sign.
fn signed(n: f64) -> String {
    let rounded = n.round();
    let digits = num(rounded.abs() as u64);
    if rounded < 0.0 {
        format!("-{digits}")
    } else {
        digits
    }
}

fn spread_of<T>(items: &[T], value: impl Fn(&T) -> u64) -> Spread {
    Spread::of(items.iter().map(value)).expect("a cell holds at least one run")
}

fn table(out: &mut String, headers: &[impl AsRef<str>], rows: &[Vec<String>]) {
    let line = |cells: &[String]| format!("| {} |\n", cells.join(" | "));
    let headers: Vec<String> = headers.iter().map(|h| h.as_ref().to_string()).collect();
    out.push_str(&line(&headers));
    out.push_str(&line(&vec!["---".to_string(); headers.len()]));
    for row in rows {
        out.push_str(&line(row));
    }
    out.push('\n');
}

fn methodology_link(runner: &Runner) -> String {
    format!("[{METHODOLOGY}]({METHODOLOGY}#{})", runner.name)
}

fn render_header(out: &mut String, results: &Results) {
    out.push_str("# electrum-bench report\n\n");
    out.push_str(&format!(
        "Generated by `electrum-bench report` from `results/{}/`, do not edit by hand. \
         How each number is measured, and what each client does differently, is in \
         [{METHODOLOGY}]({METHODOLOGY}).\n\n",
        results.rev
    ));
    out.push_str(&format!("- flake revision: `{}`\n", results.rev));
    for track in &results.tracks {
        out.push_str(&format!(
            "- {} track on the {} server: run on {}\n",
            track.track, track.server, track.matrix.date
        ));
    }
    out.push_str(&format!(
        "- server batch limits: bwk sends `server.version` first and splits its batches only \
         for the implementations that cap them (Blockstream electrs-esplora 20 per array, \
         mempool electrs 150 per array, Fulcrum 345 in flight per IP). romanz electrs, the \
         server here, has no cap, so bwk sends unbounded arrays in this bench, see \
         [{METHODOLOGY}]({METHODOLOGY}#server-batch-limits).\n"
    ));
    out.push('\n');
    let rows: Vec<Vec<String>> = results
        .versions
        .iter()
        .map(|(piece, version)| vec![piece.clone(), format!("`{version}`")])
        .collect();
    table(out, &["piece", "version"], &rows);
}

/// Whether the runs showed the incoming payment, and for the ones that missed
/// it, the last state their client reported.
fn payment_cell(runs: &[Run]) -> String {
    let missed: Vec<&Run> = runs
        .iter()
        .filter(|r| r.payment == Some(Payment::Missed))
        .collect();
    if missed.is_empty() {
        return "seen".to_string();
    }
    let mut last_states = BTreeSet::new();
    for run in &missed {
        last_states.insert(match run.states.last() {
            Some(s) => format!("{} sat, {} txs", num(s.balance), s.tx_count),
            None => "no state".to_string(),
        });
    }
    let last_states = last_states.into_iter().collect::<Vec<_>>().join("; ");
    if missed.len() == runs.len() {
        format!("missed (last reported: {last_states})")
    } else {
        format!(
            "seen {}, missed {} (last reported: {last_states})",
            runs.len() - missed.len(),
            missed.len()
        )
    }
}

fn totals_row(runner: &Runner, scenario: Scenario, outcome: &Outcome) -> Vec<String> {
    let paid = scenario.incoming().is_some();
    let runs = match outcome {
        Outcome::Runs(runs) => runs,
        Outcome::NotApplicable(reason) => {
            let mut row = vec![runner.name.to_string()];
            let empty = TOTALS_HEADERS.len() - 1 + usize::from(paid);
            row.extend(vec!["-".to_string(); empty]);
            row.push(format!("N/A: {reason}"));
            return row;
        }
    };
    let measures: Vec<Measure> = runs.iter().map(|run| run.measure(runner)).collect();
    let up = spread_of(&measures, |m| m.wire.bytes_up);
    let down = spread_of(&measures, |m| m.wire.bytes_down);
    let calls = spread_of(&measures, |m| m.wire.calls);
    let same_payment = runs.iter().all(|r| r.payment == runs[0].payment);
    let drift = !(up.is_stable() && down.is_stable() && calls.is_stable() && same_payment);
    let mut row = vec![
        runner.name.to_string(),
        runs.len().to_string(),
        count(up),
        count(down),
        count(calls),
        count(spread_of(&measures, |m| m.wire.round_trips)),
        count(spread_of(&measures, |m| m.wire.connections as u64)),
        timing(measures.iter().map(|m| m.sync_ms)),
        timing(measures.iter().map(|m| m.elapsed_ms)),
    ];
    if paid {
        row.push(payment_cell(runs));
    }
    let mut notes = Vec::new();
    if drift {
        notes.push("DRIFT");
    }
    notes.extend(runner.caveat_in(scenario));
    row.push(notes.join("; "));
    row
}

fn render_totals(out: &mut String, track: &TrackResults) {
    out.push_str(&format!("## {} track: totals\n\n", track.track));
    out.push_str(&format!(
        "One table per scenario and profile, every number over the `runs` of the cell. \
         Bytes and calls are one value when every repeat agrees, `min..max` and DRIFT \
         otherwise. Times are in ms, median then `(min..max)`: `sync` is measured by the \
         orchestrator the same way for every client, `runner` is what the runner itself \
         reports. In a scenario with an incoming payment, `payment` says whether the client \
         showed it, see [{METHODOLOGY}]({METHODOLOGY}#missed-payments). Fee, server \
         information and ping calls are left out of every number, see \
         [{METHODOLOGY}]({METHODOLOGY}#calls-left-out). See \
         [{METHODOLOGY}]({METHODOLOGY}#measurement).\n\n"
    ));
    for scenario in Scenario::ALL {
        for profile in Profile::ALL {
            let rows: Vec<Vec<String>> = track
                .runners()
                .into_iter()
                .filter_map(|runner| track.cell(runner, scenario, profile))
                .map(|cell| totals_row(cell.runner, scenario, &cell.outcome))
                .collect();
            if rows.is_empty() {
                continue;
            }
            let mut headers = TOTALS_HEADERS.to_vec();
            if scenario.incoming().is_some() {
                headers.push(PAYMENT_HEADER);
            }
            headers.push(NOTE_HEADER);
            out.push_str(&format!("### {} {scenario}, {profile}\n\n", track.track));
            table(out, &headers, &rows);
        }
    }
}

/// Calls, bytes up and bytes down of one line of the breakdown, per run.
#[derive(Debug, Default, Clone, Copy)]
struct Traffic {
    calls: u64,
    up: u64,
    down: u64,
}

impl Traffic {
    fn add(&mut self, stats: &MethodStats) {
        self.calls += stats.calls;
        self.up += stats.bytes_up;
        self.down += stats.bytes_down;
    }
}

fn traffic_row(label: &str, method: &str, per_run: &[Traffic]) -> Vec<String> {
    vec![
        label.to_string(),
        method.to_string(),
        count(spread_of(per_run, |t| t.calls)),
        count(spread_of(per_run, |t| t.up)),
        count(spread_of(per_run, |t| t.down)),
    ]
}

fn method_traffic(run: &Run, method: &str) -> Traffic {
    let mut traffic = Traffic::default();
    if let Some(stats) = run.report.totals.methods.get(method) {
        traffic.add(stats);
    }
    traffic
}

fn group_traffic(run: &Run, scenario: Scenario, group: Group) -> Traffic {
    let mut traffic = Traffic::default();
    for (method, stats) in &run.report.totals.methods {
        if Group::of(method) == group && scenario.counts(method) {
            traffic.add(stats);
        }
    }
    traffic
}

fn framing_traffic(run: &Run) -> Traffic {
    Traffic {
        calls: 0,
        up: run.wire.framing_up,
        down: run.wire.framing_down,
    }
}

fn unattributed_traffic(run: &Run) -> Traffic {
    let mut traffic = Traffic::default();
    for conn in &run.report.connections {
        traffic.add(&conn.unattributed);
    }
    traffic
}

fn total_traffic(run: &Run) -> Traffic {
    Traffic {
        calls: run.wire.calls,
        up: run.wire.bytes_up,
        down: run.wire.bytes_down,
    }
}

/// The counted methods of `runs`, grouped, then the unattributed elements,
/// the framing and the total.
fn breakdown_rows(runs: &[Run], scenario: Scenario) -> Vec<Vec<String>> {
    let per_run = |f: &dyn Fn(&Run) -> Traffic| -> Vec<Traffic> { runs.iter().map(f).collect() };
    let methods: BTreeSet<&str> = runs
        .iter()
        .flat_map(|r| r.report.totals.methods.keys().map(String::as_str))
        .filter(|m| scenario.counts(m))
        .collect();
    let mut rows = Vec::new();
    for group in Group::ALL {
        let in_group: Vec<&str> = methods
            .iter()
            .copied()
            .filter(|m| Group::of(m) == group)
            .collect();
        if in_group.is_empty() {
            continue;
        }
        rows.push(traffic_row(
            &format!("**{}**", group.name()),
            "",
            &per_run(&|r| group_traffic(r, scenario, group)),
        ));
        for method in in_group {
            rows.push(traffic_row(
                "",
                &format!("`{method}`"),
                &per_run(&|r| method_traffic(r, method)),
            ));
        }
    }
    let unattributed = per_run(&unattributed_traffic);
    if unattributed.iter().any(|t| t.calls + t.up + t.down > 0) {
        rows.push(traffic_row("**unattributed**", "", &unattributed));
    }
    rows.push(traffic_row("**framing**", "", &per_run(&framing_traffic)));
    rows.push(traffic_row("**total**", "", &per_run(&total_traffic)));
    rows
}

fn render_breakdown_cell(out: &mut String, cell: &CellResults) {
    out.push_str(&format!("#### {}\n\n", cell.runner.name));
    match &cell.outcome {
        Outcome::NotApplicable(reason) => {
            out.push_str(&format!("N/A: {reason}\n\n"));
        }
        Outcome::Runs(runs) => table(
            out,
            &["group", "method", "calls", "bytes up", "bytes down"],
            &breakdown_rows(runs, cell.scenario),
        ),
    }
}

fn render_breakdown(out: &mut String, track: &TrackResults) {
    out.push_str(&format!("## {} track: per method\n\n", track.track));
    out.push_str(&format!(
        "Every counted Electrum method each client sends, grouped, on the scenarios that \
         move the most data. A notification the server pushes counts as bytes down of its \
         method, not as a call. Framing is the brackets, commas and newlines that belong to \
         no single element, the counted share of it. See \
         [{METHODOLOGY}]({METHODOLOGY}#measurement).\n\n"
    ));
    for scenario in DETAILED {
        for profile in FUNDED {
            let cells: Vec<&CellResults> = track
                .runners()
                .into_iter()
                .filter_map(|runner| track.cell(runner, scenario, profile))
                .collect();
            if cells.is_empty() {
                continue;
            }
            out.push_str(&format!("### {} {scenario}, {profile}\n\n", track.track));
            for cell in cells {
                render_breakdown_cell(out, cell);
            }
        }
    }
}

/// Median bytes down and calls of a cell, or why it has none.
fn scaling_cells(cell: Option<&CellResults>) -> [String; 2] {
    match cell.map(|c| (c.runner, &c.outcome)) {
        Some((runner, Outcome::Runs(runs))) => {
            let measures: Vec<Measure> = runs.iter().map(|run| run.measure(runner)).collect();
            [
                count(spread_of(&measures, |m| m.wire.bytes_down)),
                count(spread_of(&measures, |m| m.wire.calls)),
            ]
        }
        Some((_, Outcome::NotApplicable(_))) => ["N/A".to_string(), "N/A".to_string()],
        None => ["-".to_string(), "-".to_string()],
    }
}

fn render_scaling(out: &mut String, track: &TrackResults) {
    out.push_str(&format!(
        "## {} track: scaling with history\n\n",
        track.track
    ));
    out.push_str(&format!(
        "Bytes down and calls of each client as the funded history grows, see \
         [{METHODOLOGY}]({METHODOLOGY}#funding-profiles) for what each profile holds.\n\n"
    ));
    let mut headers = vec!["client".to_string(), "scenario".to_string()];
    for profile in FUNDED {
        headers.push(format!("{profile} down"));
        headers.push(format!("{profile} calls"));
    }
    let mut rows = Vec::new();
    for runner in track.runners() {
        for scenario in DETAILED {
            let mut row = vec![runner.name.to_string(), scenario.to_string()];
            for profile in FUNDED {
                row.extend(scaling_cells(track.cell(runner, scenario, profile)));
            }
            rows.push(row);
        }
    }
    table(out, &headers, &rows);
}

fn render_notes(out: &mut String, results: &Results) {
    out.push_str("## Client notes\n\n");
    let mut seen = BTreeSet::new();
    for track in &results.tracks {
        for runner in track.runners() {
            if seen.insert(runner.name) {
                out.push_str(&format!(
                    "- **{}**: {} See {}.\n",
                    runner.name,
                    runner.note,
                    methodology_link(runner)
                ));
            }
        }
    }
    out.push('\n');
}

/// A chart of the report, written next to the results.
pub struct ChartFile {
    pub name: String,
    pub svg: String,
}

pub struct Report {
    pub markdown: String,
    pub charts: Vec<ChartFile>,
}

/// The run of a `live-idle` cell its table row and chart line show: the
/// median by bytes moved while open.
fn median_open(runs: &[Run]) -> Option<&Open> {
    let mut opens: Vec<&Open> = runs.iter().filter_map(|r| r.open.as_ref()).collect();
    opens.sort_by_key(|open| Reverse(open.up_total() + open.down_total()));
    opens.get(opens.len() / 2).copied()
}

fn live_idle_row(cell: &CellResults) -> Vec<String> {
    let runner = cell.runner;
    let mut row = vec![runner.name.to_string()];
    let runs = match &cell.outcome {
        Outcome::NotApplicable(reason) => {
            row.extend(vec!["-".to_string(); IDLE_HEADERS.len() - 2]);
            row.push(format!("N/A: {reason}"));
            return row;
        }
        Outcome::Runs(runs) => runs,
    };
    row.push(runs.len().to_string());
    match median_open(runs) {
        Some(open) => {
            let cost = open.cost(runner.keep_open);
            row.extend([
                num(open.sync_up + open.sync_down),
                num(open.up_total()),
                num(open.down_total()),
                signed(cost.idle_per_hour),
                cost.per_block.map_or("-".to_string(), signed),
                format!("{:.2}", cost.per_hour() / BYTES_PER_MB),
                format!("{:.1}", cost.per_day() / BYTES_PER_MB),
            ]);
        }
        None => row.extend(vec!["-".to_string(); IDLE_HEADERS.len() - 3]),
    }
    row.push(
        runner
            .caveat_in(Scenario::LiveIdle)
            .unwrap_or_default()
            .to_string(),
    );
    row
}

/// The chart of a profile, and a second one without the client that dwarfs
/// the others, if one does.
fn live_idle_charts(
    track: &TrackResults,
    profile: Profile,
    cells: &[&CellResults],
) -> Vec<(ChartFile, String)> {
    let mut series = Vec::new();
    let mut blocks: &[f64] = &[];
    let mut secs = 0;
    for cell in cells {
        let Outcome::Runs(runs) = &cell.outcome else {
            continue;
        };
        let Some(open) = median_open(runs) else {
            continue;
        };
        if series.is_empty() {
            blocks = &open.blocks;
            secs = open.up.len();
        }
        series.push(Series {
            runner: cell.runner,
            cumulative: open.cumulative(),
        });
    }
    if series.is_empty() {
        return Vec::new();
    }
    let name = format!("{}-live-idle-{profile}", track.track);
    let title = format!("{} track, live-idle, {profile}", track.track);
    let mut charts = vec![(
        ChartFile {
            name: format!("{name}.svg"),
            svg: chart::render(&title, &series, blocks, secs),
        },
        format!("{title}: cumulative bytes over time"),
    )];
    if let Some(dwarf) = chart::dwarfing(&series) {
        series.retain(|s| s.runner.name != dwarf.name);
        let title = format!("{title}, without {}", dwarf.name);
        charts.push((
            ChartFile {
                name: format!("{name}-without-{}.svg", dwarf.name),
                svg: chart::render(&title, &series, blocks, secs),
            },
            format!("{title}: cumulative bytes over time"),
        ));
    }
    charts
}

fn render_live_idle(
    out: &mut String,
    track: &TrackResults,
    chart_link: &Path,
    charts: &mut Vec<ChartFile>,
) {
    let profiles: Vec<(Profile, Vec<&CellResults>)> = IDLE_PROFILES
        .into_iter()
        .map(|profile| {
            let cells = track
                .runners()
                .into_iter()
                .filter_map(|runner| track.cell(runner, Scenario::LiveIdle, profile))
                .collect();
            (profile, cells)
        })
        .filter(|(_, cells): &(Profile, Vec<&CellResults>)| !cells.is_empty())
        .collect();
    if profiles.is_empty() {
        return;
    }
    out.push_str(&format!(
        "## {} track: live-idle

",
        track.track
    ));
    out.push_str(&format!(
        "What keeping a synced wallet open costs: the wallet is reopened, then kept open \
         while one empty block is mined every {} s. Bytes are up and down together, from \
         the proxy's trace, starting at the end of the client's sync: `reopen sync bytes` \
         is everything up to it and the responses to its requests. Fee and server information \
         calls are left out; pings are counted, they run on timers and are idle traffic \
         wherever they fall. Any other element is a \
         block's when it falls in the {BLOCK_WINDOW_SECS} s from that block on, idle \
         otherwise. `idle bytes/h` is the idle traffic per hour; `bytes per block` is the \
         block traffic less what the rate of the other elements outside the windows gives \
         for the same seconds, per block. The extrapolation is `idle bytes/h` plus \
         {MAINNET_BLOCKS_PER_HOUR} times `bytes per block`, the mainnet pace, and is an \
         estimate. Each row and each chart line is the median run by bytes moved while \
         open, run-1 when the cell has one run. See \
         [{METHODOLOGY}]({METHODOLOGY}#live-idle).\n\n",
        BLOCK_INTERVAL.as_secs()
    ));
    for runner in track.runners() {
        if let KeepOpen::SyncEvery(interval) = runner.keep_open {
            out.push_str(&format!(
                "`{}` is synced by its runner every {} s, the median poll interval of the \
                 wallets built on it, see [{METHODOLOGY}]({METHODOLOGY}#bdk-poll-interval). Its \
                 open traffic follows that timer, not the blocks: all of it is idle traffic, \
                 `bytes per block` is `-` and the extrapolation is its open bytes scaled to an \
                 hour.\n\n",
                runner.name,
                interval.as_secs()
            ));
        }
    }
    for (profile, cells) in profiles {
        out.push_str(&format!("### {} live-idle, {profile}\n\n", track.track));
        let rows: Vec<Vec<String>> = cells.iter().map(|cell| live_idle_row(cell)).collect();
        table(out, &IDLE_HEADERS, &rows);
        for (chart, alt) in live_idle_charts(track, profile, &cells) {
            out.push_str(&format!(
                "![{alt}]({})\n\n",
                chart_link.join(&chart.name).display()
            ));
            charts.push(chart);
        }
    }
}

/// A measure of the standing table: its label and how to read it from a run.
type StandingMeasure = (&'static str, fn(&Measure) -> Option<u64>);

const STANDING_MEASURES: [StandingMeasure; 6] = [
    ("bytes up", |m| Some(m.wire.bytes_up)),
    ("bytes down", |m| Some(m.wire.bytes_down)),
    ("calls", |m| Some(m.wire.calls)),
    ("round-trips", |m| Some(m.wire.round_trips)),
    ("sync ms", |m| m.sync_ms),
    ("live-idle bytes/h", |m| m.open_per_hour),
];

fn median(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// Whether `runner` takes part in the comparison of `scenario`: a client is
/// left out of the scenarios its caveat applies to, where its numbers come
/// from watching less than the others.
fn compared(runner: &Runner, scenario: Scenario) -> bool {
    runner.caveat_in(scenario).is_none()
}

/// Per client and measure: in how many cells it is the lowest, and how far
/// behind the lowest it is in the others.
fn render_standing(out: &mut String, track: &TrackResults) {
    out.push_str(&format!("## {} track: standing\n\n", track.track));
    out.push_str(
        "For each client and measure, the cells (scenario and profile) where its median is \
         the lowest of all clients, or tied, out of the cells it is compared in, then its \
         largest gap to the lowest where it is behind. A client that takes a shortcut and \
         watches fewer addresses than the others in a scenario (see the `note` of the \
         totals) is left out of that scenario, on both sides of the comparison. A cell \
         left with a single client is not counted. `live-idle \
         bytes/h` is what the wallet costs kept open, at 6 blocks per hour, see the \
         live-idle section. Generated from the results like the rest of this report.\n\n",
    );
    let runners = track.runners();
    standing_table(out, track, &runners);
    let names: Vec<&str> = runners.iter().map(|r| r.name).collect();
    if names.contains(&BWK) && names.contains(&BWK_HEADERS) && names.len() > 2 {
        out.push_str(&format!(
            "The same without `{BWK}`: how `{BWK_HEADERS}`, which syncs and validates the \
             header chain and the merkle proofs, does against every other client.\n\n"
        ));
        let without: Vec<&Runner> = runners.into_iter().filter(|r| r.name != BWK).collect();
        standing_table(out, track, &without);
    }
}

/// The standing of `runners` against each other, one row per client.
fn standing_table(out: &mut String, track: &TrackResults, runners: &[&Runner]) {
    let mut rows = Vec::new();
    for runner in runners {
        let mut row = vec![runner.name.to_string()];
        for (_, read) in STANDING_MEASURES {
            let (mut cells, mut best, mut worst_abs, mut worst_ratio) = (0, 0, 0u64, 1.0f64);
            for scenario in Scenario::ALL {
                for profile in Profile::ALL {
                    let medians: Vec<(&str, u64)> = runners
                        .iter()
                        .filter(|r| compared(r, scenario))
                        .filter_map(|r| {
                            let cell = track.cell(r, scenario, profile)?;
                            let Outcome::Runs(runs) = &cell.outcome else {
                                return None;
                            };
                            let values = runs.iter().filter_map(|run| read(&run.measure(r)));
                            Some((r.name, median(values.collect())?))
                        })
                        .collect();
                    let Some(&(_, own)) = medians.iter().find(|(name, _)| *name == runner.name)
                    else {
                        continue;
                    };
                    if medians.len() < 2 {
                        continue;
                    }
                    let lowest = medians.iter().map(|(_, v)| *v).min().unwrap_or(own);
                    cells += 1;
                    if own <= lowest {
                        best += 1;
                    } else {
                        worst_abs = worst_abs.max(own - lowest);
                        worst_ratio = worst_ratio.max(own as f64 / lowest.max(1) as f64);
                    }
                }
            }
            row.push(if cells == best {
                format!("{best}/{cells}")
            } else {
                format!(
                    "{best}/{cells}, at most +{} (+{:.0}%)",
                    num(worst_abs),
                    (worst_ratio - 1.0) * 100.0
                )
            });
        }
        rows.push(row);
    }
    let mut headers = vec!["client"];
    headers.extend(STANDING_MEASURES.iter().map(|(label, _)| *label));
    table(out, &headers, &rows);
}

/// The report, its charts linked under `chart_link`.
pub fn render(results: &Results, chart_link: &Path) -> Report {
    let mut out = String::new();
    let mut charts = Vec::new();
    render_header(&mut out, results);
    for track in &results.tracks {
        render_standing(&mut out, track);
    }
    for track in &results.tracks {
        render_totals(&mut out, track);
    }
    for track in &results.tracks {
        render_breakdown(&mut out, track);
    }
    for track in &results.tracks {
        render_scaling(&mut out, track);
    }
    for track in &results.tracks {
        render_live_idle(&mut out, track, chart_link, &mut charts);
    }
    render_notes(&mut out, results);
    Report {
        markdown: format!("{}\n", out.trim_end()),
        charts,
    }
}
