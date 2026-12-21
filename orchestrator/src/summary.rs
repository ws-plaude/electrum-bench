//! Renders the results of a flake revision as `summary.csv`: one row per run,
//! and one per N/A cell.

use crate::{
    idle::Cost,
    results::{Outcome, Results},
    scenario::Payment,
};

const HEADER: &str = "track,server,client,scenario,profile,repeat,bytes_up,bytes_down,calls,\
                      round_trips,connections,sync_ms,runner_elapsed_ms,payment,\
                      idle_bytes_per_hour,bytes_per_block,bytes_per_hour_at_6_blocks,na_reason\n";

/// `field` as a CSV field, quoted when it holds a comma or a quote.
fn field(field: &str) -> String {
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn optional(value: Option<u64>) -> String {
    value.map_or(String::new(), |v| v.to_string())
}

pub fn render(results: &Results) -> String {
    let mut out = HEADER.to_string();
    for track in &results.tracks {
        for cell in &track.cells {
            let key = format!(
                "{},{},{},{},{}",
                track.track, track.server, cell.runner.name, cell.scenario, cell.profile
            );
            match &cell.outcome {
                Outcome::NotApplicable(reason) => {
                    out.push_str(&format!("{key},,,,,,,,,,,,,{}\n", field(reason)));
                }
                Outcome::Runs(runs) => {
                    for (n, run) in runs.iter().enumerate() {
                        let m = run.measure(cell.runner);
                        let cost = run
                            .open
                            .as_ref()
                            .map(|open| open.cost(cell.runner.keep_open));
                        let rounded = |value: fn(&Cost) -> Option<f64>| {
                            cost.and_then(|c| value(&c))
                                .map_or(String::new(), |v| format!("{v:.0}"))
                        };
                        out.push_str(&format!(
                            "{key},{},{},{},{},{},{},{},{},{},{},{},{},\n",
                            n + 1,
                            m.wire.bytes_up,
                            m.wire.bytes_down,
                            m.wire.calls,
                            m.wire.round_trips,
                            m.wire.connections,
                            optional(m.sync_ms),
                            optional(m.elapsed_ms),
                            run.payment.map_or("", Payment::name),
                            rounded(|c| Some(c.idle_per_hour)),
                            rounded(|c| c.per_block),
                            rounded(|c| Some(c.per_hour())),
                        ));
                    }
                }
            }
        }
    }
    out
}
