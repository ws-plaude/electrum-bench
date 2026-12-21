//! The results of a flake revision, as the orchestrator writes them:
//! `results/<rev>/<track>/<server>/<client>/<scenario>/<profile>/`.

use serde::Serialize;

pub const VERSIONS_FILE: &str = "versions.json";
pub const MATRIX_FILE: &str = "matrix.json";

/// When and how a track was run.
#[derive(Debug, Serialize)]
pub struct Matrix {
    pub date: String,
    pub repeat: usize,
}
