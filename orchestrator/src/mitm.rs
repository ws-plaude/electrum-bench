//! One bwk-mitm process per measured run, so reports never mix.

use std::{
    fs,
    io::{self, BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::{error::Error, report::Snapshot, trace::Follower, wait};

const LISTENING: &str = "bwk-mitm listening on ";
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Mitm {
    child: Child,
    addr: String,
    report: PathBuf,
    pub trace: PathBuf,
    started: Instant,
}

impl Mitm {
    /// Starts bwk-mitm in front of `upstream`, writing its JSON report and its
    /// trace into `dir`.
    pub fn start(upstream: &str, dir: &Path) -> Result<Self, Error> {
        fs::create_dir_all(dir).map_err(Error::io(dir))?;
        let report = dir.join("report.json");
        let trace = dir.join("trace.jsonl");
        let mut child = Command::new("bwk-mitm")
            .args(["--listen", "127.0.0.1:0", "--upstream", upstream])
            .args(["--format", "json", "--report"])
            .arg(&report)
            .arg("--trace")
            .arg(&trace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|source| Error::Spawn {
                program: "bwk-mitm".to_string(),
                source,
            })?;
        let stdout = child.stdout.take().expect("stdout is piped");
        let addr = listening_addr(stdout)?;
        // The proxy starts its clock just before it prints this line.
        let started = Instant::now();
        Ok(Self {
            child,
            addr,
            report,
            trace,
            started,
        })
    }

    pub fn addr(&self) -> &str {
        &self.addr
    }

    /// Seconds since the proxy started, on about the clock of its trace.
    pub fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// `secs` on the clock of [`Mitm::elapsed_secs`] as an instant.
    pub fn instant_at(&self, secs: f64) -> Instant {
        self.started + Duration::from_secs_f64(secs)
    }

    /// Follows the proxy's trace from its first element.
    pub fn follow(&self) -> Result<Follower, Error> {
        Follower::open(&self.trace)
    }

    /// Stops the proxy with SIGINT, as its README asks, and reads its report.
    pub fn stop(mut self) -> Result<Snapshot, Error> {
        let pid = libc::pid_t::try_from(self.child.id()).expect("pid fits a pid_t");
        // SAFETY: plain kill(2) on our own child, which has not been reaped.
        if unsafe { libc::kill(pid, libc::SIGINT) } != 0 {
            return Err(Error::io(&self.report)(io::Error::last_os_error()));
        }
        let report = self.report.clone();
        let status = wait::until("bwk-mitm to exit", STOP_TIMEOUT, || {
            self.child.try_wait().map_err(Error::io(&report))
        })?;
        if !status.success() {
            return Err(Error::Exited {
                program: "bwk-mitm".to_string(),
                status,
                log: report,
            });
        }
        let raw = fs::read_to_string(&report).map_err(Error::io(&report))?;
        serde_json::from_str(&raw).map_err(|source| Error::Json {
            what: report.display().to_string(),
            source,
        })
    }
}

impl Drop for Mitm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads the listening line, then drains the rest of stdout (the final
/// report is printed there too) so the proxy never blocks on a full pipe.
fn listening_addr(stdout: ChildStdout) -> Result<String, Error> {
    let mut stdout = BufReader::new(stdout);
    let mut line = String::new();
    stdout
        .read_line(&mut line)
        .map_err(Error::io("bwk-mitm stdout"))?;
    thread::spawn(move || io::copy(&mut stdout, &mut io::sink()));
    line.trim()
        .strip_prefix(LISTENING)
        .map(str::to_string)
        .ok_or(Error::MitmAddr(line))
}
