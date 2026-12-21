//! Renders the results of a flake revision as `summary.csv`: one row per run,
//! and one per N/A cell.

use crate::results::{Outcome, Results};

const HEADER: &str = "track,server,client,scenario,profile,repeat,bytes_up,bytes_down,calls,\
                      round_trips,connections,sync_ms,runner_elapsed_ms,na_reason\n";

/// `field` as a CSV field, quoted when it holds a comma or a quote.
fn field(field: &str) -> String {
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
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
                    out.push_str(&format!("{key},,,,,,,,,{}\n", field(reason)));
                }
                Outcome::Runs(runs) => {
                    for (n, run) in runs.iter().enumerate() {
                        let m = run.measure();
                        out.push_str(&format!(
                            "{key},{},{},{},{},{},{},{},{},\n",
                            n + 1,
                            m.wire.bytes_up,
                            m.wire.bytes_down,
                            m.wire.calls,
                            m.wire.round_trips,
                            m.wire.connections,
                            m.sync_ms,
                            m.elapsed_ms,
                        ));
                    }
                }
            }
        }
    }
    out
}
