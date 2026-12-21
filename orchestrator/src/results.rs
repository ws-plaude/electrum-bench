//! The results of a flake revision, as the orchestrator writes them:
//! `results/<rev>/<track>/<server>/<client>/<scenario>/<profile>/`, holding
//! `run-N.json` per repeat or `na.json`, and how to read them back.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    error::Error,
    profile::Profile,
    report::Wire,
    runner::{RUNNERS, Runner, Track},
    scenario::{Run, Scenario},
};

pub const VERSIONS_FILE: &str = "versions.json";
pub const MATRIX_FILE: &str = "matrix.json";
pub const NA_FILE: &str = "na.json";

/// When and how a track was run.
#[derive(Debug, Serialize, Deserialize)]
pub struct Matrix {
    pub date: String,
    pub repeat: usize,
}

/// A cell the client cannot run.
#[derive(Debug, Serialize, Deserialize)]
pub struct NotApplicable {
    pub reason: String,
}

pub fn run_file(n: usize) -> String {
    format!("run-{n}.json")
}

/// What one repeat of a cell measured.
#[derive(Debug, Clone, Copy)]
pub struct Measure {
    pub wire: Wire,
    pub sync_ms: Option<u64>,
    /// What the runner itself reports, see `runner.rs` for what each counts.
    /// `None` when it printed no state.
    pub elapsed_ms: Option<u64>,
    /// `live-idle`: bytes per hour open at mainnet pace, see
    /// [`Cost::per_hour`](crate::idle::Cost::per_hour).
    pub open_per_hour: Option<u64>,
}

pub enum Outcome {
    Runs(Vec<Run>),
    NotApplicable(String),
}

pub struct CellResults {
    pub runner: &'static Runner,
    pub scenario: Scenario,
    pub profile: Profile,
    pub outcome: Outcome,
}

pub struct TrackResults {
    pub track: Track,
    pub server: String,
    pub matrix: Matrix,
    /// In the order of [`RUNNERS`], [`Scenario::ALL`] and [`Profile::ALL`].
    pub cells: Vec<CellResults>,
}

pub struct Results {
    pub rev: String,
    pub dir: PathBuf,
    pub versions: BTreeMap<String, String>,
    pub tracks: Vec<TrackResults>,
}

impl Run {
    pub fn measure(&self, runner: &Runner) -> Measure {
        Measure {
            wire: self.report.wire(),
            sync_ms: self.sync_ms,
            elapsed_ms: self.states.first().map(|s| s.elapsed_ms),
            open_per_hour: self
                .open
                .as_ref()
                .map(|open| open.cost(runner.keep_open).per_hour().round() as u64),
        }
    }
}

impl TrackResults {
    pub fn cell(
        &self,
        runner: &Runner,
        scenario: Scenario,
        profile: Profile,
    ) -> Option<&CellResults> {
        self.cells.iter().find(|c| {
            c.runner.name == runner.name && c.scenario == scenario && c.profile == profile
        })
    }

    /// The clients with at least one cell in this track.
    pub fn runners(&self) -> Vec<&'static Runner> {
        RUNNERS
            .iter()
            .filter(|r| self.cells.iter().any(|c| c.runner.name == r.name))
            .collect()
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, Error> {
    let raw = fs::read_to_string(path).map_err(Error::io(path))?;
    serde_json::from_str(&raw).map_err(|source| Error::Json {
        what: path.display().to_string(),
        source,
    })
}

/// Reads every repeat in `dir`, `run-1.json` upward.
fn read_runs(dir: &Path) -> Result<Vec<Run>, Error> {
    let mut runs = Vec::new();
    loop {
        let path = dir.join(run_file(runs.len() + 1));
        if !path.exists() {
            break;
        }
        runs.push(read_json(&path)?);
    }
    if runs.is_empty() {
        return Err(Error::Results(format!(
            "{} holds neither {NA_FILE} nor {}",
            dir.display(),
            run_file(1)
        )));
    }
    Ok(runs)
}

fn read_cell(dir: &Path) -> Result<Outcome, Error> {
    let na = dir.join(NA_FILE);
    if na.exists() {
        let na: NotApplicable = read_json(&na)?;
        return Ok(Outcome::NotApplicable(na.reason));
    }
    read_runs(dir).map(Outcome::Runs)
}

fn read_track(track: Track, server: String, dir: &Path) -> Result<TrackResults, Error> {
    let matrix = read_json(&dir.join(MATRIX_FILE))?;
    let mut cells = Vec::new();
    for runner in RUNNERS {
        for scenario in Scenario::ALL {
            for profile in Profile::ALL {
                let cell_dir = dir
                    .join(runner.name)
                    .join(scenario.name())
                    .join(profile.name());
                if !cell_dir.exists() {
                    continue;
                }
                cells.push(CellResults {
                    runner,
                    scenario,
                    profile,
                    outcome: read_cell(&cell_dir)?,
                });
            }
        }
    }
    Ok(TrackResults {
        track,
        server,
        matrix,
        cells,
    })
}

/// Reads the results of `rev` under `root`.
pub fn read(root: &Path, rev: &str) -> Result<Results, Error> {
    let dir = root.join(rev);
    let versions = read_json(&dir.join(VERSIONS_FILE))?;
    let mut tracks = Vec::new();
    for track in Track::ALL {
        let track_dir = dir.join(track.name());
        if !track_dir.exists() {
            continue;
        }
        let mut servers = Vec::new();
        for entry in fs::read_dir(&track_dir).map_err(Error::io(&track_dir))? {
            let entry = entry.map_err(Error::io(&track_dir))?;
            servers.push(entry.file_name().to_string_lossy().into_owned());
        }
        servers.sort();
        for server in servers {
            let server_dir = track_dir.join(&server);
            tracks.push(read_track(track, server, &server_dir)?);
        }
    }
    if tracks.is_empty() {
        return Err(Error::Results(format!("no track under {}", dir.display())));
    }
    Ok(Results {
        rev: rev.to_string(),
        dir,
        versions,
        tracks,
    })
}
