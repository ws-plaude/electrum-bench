use std::{io, path::PathBuf, process::ExitStatus};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Args(String),
    #[error("ELECTRUM_BENCH_REV is not set, run through `nix run .#bench` or `nix develop`")]
    NoRev,
    #[error("ELECTRUM_BENCH_VERSIONS is not set, run through `nix run .#bench` or `nix develop`")]
    NoVersions,
    #[error("io error on {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("cannot start {program}: {source}")]
    Spawn { program: String, source: io::Error },
    #[error("{program} exited with {status}, see {log}")]
    Exited {
        program: String,
        status: ExitStatus,
        log: PathBuf,
    },
    #[error("timed out after {secs}s waiting for {what}")]
    Timeout { what: String, secs: u64 },
    #[error("http error calling {method}: {source}")]
    Http { method: String, source: ureq::Error },
    #[error("rpc {method} failed: {error}")]
    Rpc { method: String, error: String },
    #[error("unexpected rpc answer to {method}: {answer}")]
    RpcAnswer { method: String, answer: String },
    #[error("invalid json from {what}: {source}")]
    Json {
        what: String,
        source: serde_json::Error,
    },
    #[error("key derivation failed: {0}")]
    Bip32(#[from] bitcoin::bip32::Error),
    #[error("invalid mnemonic: {0}")]
    Mnemonic(#[from] bip39::Error),
    #[error("unexpected results layout: {0}")]
    Results(String),
    #[error("bwk-mitm printed no listening address, got {0:?}")]
    MitmAddr(String),
    #[error("{runner} printed an invalid state line {line:?}: {source}")]
    RunnerLine {
        runner: String,
        line: String,
        source: serde_json::Error,
    },
    #[error("{runner} synced a balance of {balance} sat, {expected} expected")]
    WrongBalance {
        runner: String,
        balance: u64,
        expected: u64,
    },
    #[error("{runner} exited before reaching {what}, see {log}")]
    RunnerGone {
        runner: String,
        what: String,
        log: PathBuf,
    },
}

impl Error {
    pub fn io(path: impl Into<PathBuf>) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| Error::Io { path, source }
    }
}
