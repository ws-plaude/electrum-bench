//! The `live-idle` chart: cumulative bytes over the minutes a wallet is kept
//! open, one line per client, as an SVG built from plain strings.

use std::cmp::Reverse;

use crate::runner::{RUNNERS, Runner};

/// Okabe-Ito, one per client in the order of [`RUNNERS`]. bwk-headers takes
/// bwk's blue, the two are never in the same track. Its yellow is left out,
/// too faint on white.
const COLORS: [&str; 8] = [
    "#0072B2", "#0072B2", "#D55E00", "#E69F00", "#009E73", "#56B4E9", "#CC79A7", "#000000",
];
const _: () = assert!(COLORS.len() == RUNNERS.len());

const WIDTH: f64 = 760.0;
const HEIGHT: f64 = 420.0;
const LEFT: f64 = 80.0;
const RIGHT: f64 = 210.0;
const TOP: f64 = 40.0;
const BOTTOM: f64 = 50.0;
const PLOT_W: f64 = WIDTH - LEFT - RIGHT;
const PLOT_H: f64 = HEIGHT - TOP - BOTTOM;
const Y_TICKS: f64 = 5.0;
const X_TICKS: f64 = 10.0;
const SECS_PER_MIN: f64 = 60.0;
const LEGEND_ROW: f64 = 20.0;
const GRID: &str = "#e5e5e5";
const BLOCK: &str = "#bbbbbb";
const TEXT: &str = "#222222";
/// A client whose total is above this many times the next largest one
/// flattens the others: the chart is drawn a second time without it.
const DWARF_RATIO: u64 = 10;

/// One client's line: bytes moved by the end of each second.
pub struct Series {
    pub runner: &'static Runner,
    pub cumulative: Vec<u64>,
}

impl Series {
    pub fn total(&self) -> u64 {
        self.cumulative.last().copied().unwrap_or(0)
    }
}

/// A unit of bytes the y axis is labeled in.
struct Unit {
    name: &'static str,
    bytes: f64,
}

impl Unit {
    fn for_max(max: u64) -> Self {
        match max {
            0..10_000 => Unit {
                name: "bytes",
                bytes: 1.0,
            },
            10_000..10_000_000 => Unit {
                name: "kB",
                bytes: 1e3,
            },
            _ => Unit {
                name: "MB",
                bytes: 1e6,
            },
        }
    }

    /// `bytes` in this unit, one decimal at most.
    fn show(&self, bytes: u64) -> String {
        label((bytes as f64 / self.bytes * 10.0).round() / 10.0)
    }
}

/// Where the data goes on the plot area.
struct Frame {
    secs: f64,
    unit: Unit,
    y_step: f64,
    y_max: f64,
}

impl Frame {
    fn new(max: u64, secs: usize) -> Self {
        let unit = Unit::for_max(max);
        let y_step = nice_step(max as f64 / unit.bytes, Y_TICKS);
        let y_max = (max as f64 / unit.bytes / y_step).ceil().max(1.0) * y_step;
        Self {
            secs: secs as f64,
            unit,
            y_step,
            y_max,
        }
    }

    fn x(&self, sec: f64) -> f64 {
        LEFT + sec / self.secs * PLOT_W
    }

    /// The y of `bytes`.
    fn y(&self, bytes: u64) -> f64 {
        self.y_of(bytes as f64 / self.unit.bytes)
    }

    /// The y of `value`, in the frame's unit.
    fn y_of(&self, value: f64) -> f64 {
        TOP + PLOT_H - value / self.y_max * PLOT_H
    }
}

fn color(runner: &Runner) -> &'static str {
    let index = RUNNERS
        .iter()
        .position(|r| r.name == runner.name)
        .expect("every runner is in RUNNERS");
    COLORS[index]
}

/// A round step, 1, 2 or 5 times a power of ten and at least 1, giving about
/// `ticks` ticks up to `max`.
fn nice_step(max: f64, ticks: f64) -> f64 {
    let raw = (max / ticks).max(1.0);
    let power = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * power)
        .find(|step| *step >= raw)
        .expect("10 times the power is at least raw")
}

/// `value` with no trailing `.0`.
fn label(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn y_axis(svg: &mut Vec<String>, frame: &Frame) {
    let mut tick = 0.0;
    while tick <= frame.y_max {
        let y = frame.y_of(tick);
        svg.push(format!(
            r#"<line x1="{LEFT}" y1="{y:.1}" x2="{:.1}" y2="{y:.1}" stroke="{GRID}"/>"#,
            LEFT + PLOT_W
        ));
        svg.push(format!(
            r#"<text x="{:.1}" y="{:.1}" text-anchor="end" fill="{TEXT}">{}</text>"#,
            LEFT - 6.0,
            y + 4.0,
            label(tick)
        ));
        tick += frame.y_step;
    }
    svg.push(format!(
        r#"<text transform="translate(18 {:.1}) rotate(-90)" text-anchor="middle" fill="{TEXT}">cumulative bytes up and down ({})</text>"#,
        TOP + PLOT_H / 2.0,
        frame.unit.name
    ));
}

fn x_axis(svg: &mut Vec<String>, frame: &Frame) {
    let minutes = (frame.secs / SECS_PER_MIN).ceil();
    let step = nice_step(minutes, X_TICKS);
    let mut minute = 0.0;
    while minute <= minutes {
        let x = frame.x(minute * SECS_PER_MIN);
        svg.push(format!(
            r#"<line x1="{x:.1}" y1="{:.1}" x2="{x:.1}" y2="{:.1}" stroke="{TEXT}"/>"#,
            TOP + PLOT_H,
            TOP + PLOT_H + 4.0
        ));
        svg.push(format!(
            r#"<text x="{x:.1}" y="{:.1}" text-anchor="middle" fill="{TEXT}">{}</text>"#,
            TOP + PLOT_H + 18.0,
            label(minute)
        ));
        minute += step;
    }
    svg.push(format!(
        r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" fill="{TEXT}">minutes since the reopen sync finished</text>"#,
        LEFT + PLOT_W / 2.0,
        HEIGHT - 12.0
    ));
}

fn block_marks(svg: &mut Vec<String>, frame: &Frame, blocks: &[f64]) {
    for &block in blocks {
        let x = frame.x(block);
        svg.push(format!(
            r#"<line x1="{x:.1}" y1="{TOP}" x2="{x:.1}" y2="{:.1}" stroke="{BLOCK}" stroke-dasharray="3,3"/>"#,
            TOP + PLOT_H
        ));
    }
}

fn series_line(svg: &mut Vec<String>, frame: &Frame, series: &Series) {
    let mut points = vec![format!("{:.1},{:.1}", frame.x(0.0), frame.y(0))];
    for (sec, total) in series.cumulative.iter().enumerate() {
        points.push(format!(
            "{:.1},{:.1}",
            frame.x((sec + 1) as f64),
            frame.y(*total)
        ));
    }
    svg.push(format!(
        r#"<polyline points="{}" fill="none" stroke="{}" stroke-width="2"/>"#,
        points.join(" "),
        color(series.runner)
    ));
}

fn legend_row(svg: &mut Vec<String>, y: f64, stroke: &str, text: &str) {
    let x = LEFT + PLOT_W + 16.0;
    svg.push(format!(
        r#"<line x1="{x}" y1="{y}" x2="{}" y2="{y}" {stroke}/>"#,
        x + 22.0
    ));
    svg.push(format!(
        r#"<text x="{}" y="{:.1}" fill="{TEXT}">{text}</text>"#,
        x + 28.0,
        y + 4.0
    ));
}

fn legend(svg: &mut Vec<String>, frame: &Frame, series: &[Series]) {
    let mut y = TOP + 8.0;
    for s in series {
        let stroke = format!(r#"stroke="{}" stroke-width="3""#, color(s.runner));
        let text = format!(
            "{} ({} {})",
            s.runner.name,
            frame.unit.show(s.total()),
            frame.unit.name
        );
        legend_row(svg, y, &stroke, &text);
        y += LEGEND_ROW;
    }
    let stroke = format!(r#"stroke="{BLOCK}" stroke-dasharray="3,3""#);
    legend_row(svg, y, &stroke, "block mined");
}

/// The chart of `series` over `secs` seconds, a block mined at each of
/// `blocks` (seconds), titled `title`.
pub fn render(title: &str, series: &[Series], blocks: &[f64], secs: usize) -> String {
    let max = series.iter().map(Series::total).max().unwrap_or(0);
    let frame = Frame::new(max, secs);
    let mut svg = vec![
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}" font-family="sans-serif" font-size="12">"#
        ),
        format!(r#"<rect width="{WIDTH}" height="{HEIGHT}" fill="white"/>"#),
        format!(
            r#"<text x="{LEFT}" y="{:.1}" font-size="14" fill="{TEXT}">{title}</text>"#,
            TOP - 16.0
        ),
    ];
    y_axis(&mut svg, &frame);
    x_axis(&mut svg, &frame);
    block_marks(&mut svg, &frame, blocks);
    svg.push(format!(
        r#"<rect x="{LEFT}" y="{TOP}" width="{PLOT_W}" height="{PLOT_H}" fill="none" stroke="{TEXT}"/>"#
    ));
    for s in series {
        series_line(&mut svg, &frame, s);
    }
    legend(&mut svg, &frame, series);
    svg.push("</svg>\n".to_string());
    svg.join("\n")
}

/// The client whose total is above [`DWARF_RATIO`] times every other one, if
/// one is.
pub fn dwarfing(series: &[Series]) -> Option<&'static Runner> {
    let mut totals: Vec<(u64, &'static Runner)> =
        series.iter().map(|s| (s.total(), s.runner)).collect();
    totals.sort_by_key(|(total, _)| Reverse(*total));
    match totals.as_slice() {
        [(first, runner), (second, _), ..] if *first > (*second).max(1) * DWARF_RATIO => {
            Some(*runner)
        }
        _ => None,
    }
}
