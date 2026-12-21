//! The bwk-mitm trace: one JSON line per element on the wire, followed while
//! the proxy runs (it flushes the file every 100 ms) and read whole once it
//! is stopped.

use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{error::Error, wait};

/// No sync element for this long: the client's sync traffic is quiet. Above
/// the longest pause any client makes inside its sync once it has printed a
/// state (Electrum holds its requests up to 1 s), see METHODOLOGY.md.
pub const QUIET: Duration = Duration::from_secs(3);
const QUIET_TIMEOUT: Duration = Duration::from_secs(120);
const SCRIPTHASH_PREFIX: &str = "blockchain.scripthash.";
const HEADERS_SUBSCRIBE: &str = "blockchain.headers.subscribe";
/// Sync traffic besides the script hash methods and the first
/// `blockchain.headers.subscribe` of a connection.
const SYNC_METHODS: [&str; 5] = [
    "blockchain.transaction.get",
    "blockchain.transaction.get_merkle",
    "blockchain.block.header",
    "blockchain.block.headers",
    "server.version",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dir {
    Up,
    Down,
}

/// One line of the trace.
#[derive(Debug, Deserialize)]
pub struct Element {
    pub elapsed_secs: f64,
    pub conn: u64,
    pub dir: Dir,
    /// `None` for unattributed traffic.
    pub method: Option<String>,
    /// `None` for a notification.
    pub id: Option<String>,
    pub bytes: u64,
}

impl Element {
    /// The request this element is or answers, on its connection.
    pub fn request(&self) -> Option<(u64, &str)> {
        self.id.as_deref().map(|id| (self.conn, id))
    }

    pub fn method(&self) -> &str {
        self.method.as_deref().unwrap_or_default()
    }
}

fn parse(trace: &Path, line: &str) -> Result<Element, Error> {
    serde_json::from_str(line).map_err(|source| Error::Json {
        what: trace.display().to_string(),
        source,
    })
}

pub fn read(trace: &Path) -> Result<Vec<Element>, Error> {
    let file = File::open(trace).map_err(Error::io(trace))?;
    BufReader::new(file)
        .lines()
        .map(|line| parse(trace, &line.map_err(Error::io(trace))?))
        .collect()
}

/// Tells a wallet's sync traffic from the rest: the script hash methods,
/// tx bodies, merkle proofs, headers, `server.version`, and the first
/// `blockchain.headers.subscribe` of each connection with its reply. A
/// header notification, a later `headers.subscribe` (GDK polls it), pings
/// and fee or server requests are not sync traffic.
#[derive(Default)]
pub struct SyncFilter {
    /// The id of the first `headers.subscribe` request of each connection.
    first_headers: HashMap<u64, String>,
}

impl SyncFilter {
    pub fn is_sync(&mut self, element: &Element) -> bool {
        let method = element.method();
        if method.starts_with(SCRIPTHASH_PREFIX) || SYNC_METHODS.contains(&method) {
            return true;
        }
        if method != HEADERS_SUBSCRIBE {
            return false;
        }
        let Some(id) = &element.id else {
            return false;
        };
        match element.dir {
            Dir::Up => {
                *self
                    .first_headers
                    .entry(element.conn)
                    .or_insert_with(|| id.clone())
                    == *id
            }
            Dir::Down => self.first_headers.get(&element.conn) == Some(id),
        }
    }
}

/// When the client's sync traffic started and ended, in seconds on the proxy
/// clock: its first element sent, and the last sync element before `until`.
pub struct SyncSpan {
    pub first_up: f64,
    pub last_sync: f64,
}

impl SyncSpan {
    pub fn of(elements: &[Element], until: f64) -> Option<Self> {
        let first_up = elements.iter().find(|e| e.dir == Dir::Up)?.elapsed_secs;
        let mut sync = SyncFilter::default();
        let last_sync = elements
            .iter()
            .filter(|e| sync.is_sync(e))
            .take_while(|e| e.elapsed_secs <= until)
            .last()?
            .elapsed_secs;
        Some(Self {
            first_up,
            last_sync,
        })
    }

    pub fn ms(&self) -> u64 {
        ((self.last_sync - self.first_up).max(0.0) * 1000.0).round() as u64
    }
}

/// Follows the trace while the proxy writes it, for how long its sync
/// traffic has been quiet.
pub struct Follower {
    path: PathBuf,
    reader: BufReader<File>,
    /// The end of a line the proxy has not flushed yet.
    partial: String,
    filter: SyncFilter,
    /// When the last sync element was read, or the last reset.
    last_sync: Option<Instant>,
    /// The proxy-clock time of the last sync element read.
    pub last_sync_secs: Option<f64>,
}

impl Follower {
    pub fn open(path: &Path) -> Result<Self, Error> {
        let file = File::open(path).map_err(Error::io(path))?;
        Ok(Self {
            path: path.to_path_buf(),
            reader: BufReader::new(file),
            partial: String::new(),
            filter: SyncFilter::default(),
            last_sync: None,
            last_sync_secs: None,
        })
    }

    /// Reads every line written since the last call.
    fn poll(&mut self) -> Result<(), Error> {
        loop {
            let read = self
                .reader
                .read_line(&mut self.partial)
                .map_err(Error::io(&self.path))?;
            if read == 0 || !self.partial.ends_with('\n') {
                return Ok(());
            }
            let element = parse(&self.path, &self.partial)?;
            self.partial.clear();
            if self.filter.is_sync(&element) {
                self.last_sync = Some(Instant::now());
                self.last_sync_secs = Some(element.elapsed_secs);
            }
        }
    }

    /// How long no sync element came, since the last [`Follower::reset`]
    /// if later. `None` before the first sync element and reset.
    pub fn sync_idle(&mut self) -> Result<Option<Duration>, Error> {
        self.poll()?;
        Ok(self.last_sync.map(|at| at.elapsed()))
    }

    pub fn reset(&mut self) {
        self.last_sync = Some(Instant::now());
    }

    pub fn is_quiet(&mut self) -> Result<bool, Error> {
        Ok(self.sync_idle()?.is_some_and(|idle| idle >= QUIET))
    }

    /// Waits until no sync element came for [`QUIET`].
    pub fn wait_quiet(&mut self) -> Result<(), Error> {
        wait::until("the sync traffic to go quiet", QUIET_TIMEOUT, || {
            Ok(self.is_quiet()?.then_some(()))
        })
    }
}
