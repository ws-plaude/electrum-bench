//! The local regtest server stack: bitcoind and electrs, both taken from
//! PATH, each in a directory of its own.

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use bitcoin::base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use crate::{error::Error, wait};

const START_TIMEOUT: Duration = Duration::from_secs(60);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
const RPC_TIMEOUT: Duration = Duration::from_secs(60);
const RPC_MAX_CONNECTIONS: u32 = 256;
const ELECTRUM_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How often electrs polls bitcoind for new blocks and mempool txs, down
/// from its default of 10 s, so an incoming tx shows up within a second.
const ELECTRS_WAIT_SECS: u64 = 1;
/// The line electrs logs at debug level for `electrs::mempool` at the end
/// of each mempool sync. Its first one closes the one-off step electrs runs
/// on its request thread once its index has caught up: it starts the
/// rocksdb auto compactions, then loads the mempool for the first time.
const ELECTRS_MEMPOOL_SYNCED: &str = " mempool txs: ";
/// Starts of a daemon on ports another run took between their pick and
/// their bind.
const PORT_ATTEMPTS: usize = 5;

/// Picks `N` distinct ports the OS reports free right now. They are all
/// held until the last one is picked, so the OS cannot hand one out twice.
pub fn free_ports<const N: usize>() -> Result<[u16; N], Error> {
    let listeners = (0..N)
        .map(|_| TcpListener::bind("127.0.0.1:0").map_err(Error::io("127.0.0.1:0")))
        .collect::<Result<Vec<_>, _>>()?;
    let mut ports = [0; N];
    for (port, listener) in ports.iter_mut().zip(&listeners) {
        *port = listener
            .local_addr()
            .map_err(Error::io("127.0.0.1:0"))?
            .port();
    }
    Ok(ports)
}

/// A child process killed on drop, its stdout and stderr in `log`.
pub struct Daemon {
    program: String,
    child: Child,
    log: PathBuf,
}

impl Daemon {
    pub fn spawn(command: &mut Command, log: PathBuf) -> Result<Self, Error> {
        let program = command.get_program().to_string_lossy().into_owned();
        let out = File::create(&log).map_err(Error::io(&log))?;
        let err = out.try_clone().map_err(Error::io(&log))?;
        let child = command
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|source| Error::Spawn {
                program: program.clone(),
                source,
            })?;
        Ok(Self {
            program,
            child,
            log,
        })
    }

    /// Errors if the process has already exited.
    pub fn check_alive(&mut self) -> Result<(), Error> {
        match self.child.try_wait().map_err(Error::io(&self.log))? {
            Some(status) => Err(Error::Exited {
                program: self.program.clone(),
                status,
                log: self.log.clone(),
            }),
            None => Ok(()),
        }
    }

    /// Waits for the process to exit with success.
    pub fn wait_success(&mut self, timeout: Duration) -> Result<(), Error> {
        let log = self.log.clone();
        let status = wait::until(&format!("{} to exit", self.program), timeout, || {
            self.child.try_wait().map_err(Error::io(&log))
        })?;
        if !status.success() {
            return Err(Error::Exited {
                program: self.program.clone(),
                status,
                log,
            });
        }
        Ok(())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A bitcoind JSON-RPC endpoint, cookie authenticated.
#[derive(Clone)]
pub struct Rpc {
    agent: ureq::Agent,
    url: String,
    auth: String,
}

impl Rpc {
    fn new(port: u16, cookie: &str) -> Self {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(RPC_TIMEOUT))
            .build()
            .into();
        Self {
            agent,
            url: format!("http://127.0.0.1:{port}"),
            auth: format!("Basic {}", STANDARD.encode(cookie.trim())),
        }
    }

    /// The same endpoint, scoped to wallet `name`.
    pub fn wallet(&self, name: &str) -> Self {
        Self {
            url: format!("{}/wallet/{name}", self.url),
            ..self.clone()
        }
    }

    /// Calls `method` with named `params`.
    pub fn call(&self, method: &str, params: Value) -> Result<Value, Error> {
        let body = json!({"jsonrpc": "1.0", "id": 0, "method": method, "params": params});
        let mut answer: Value = self
            .agent
            .post(&self.url)
            .header("Authorization", &self.auth)
            .send_json(&body)
            .and_then(|mut response| response.body_mut().read_json())
            .map_err(|source| Error::Http {
                method: method.to_string(),
                source,
            })?;
        if !answer["error"].is_null() {
            return Err(Error::Rpc {
                method: method.to_string(),
                error: answer["error"].to_string(),
            });
        }
        Ok(answer["result"].take())
    }
}

pub struct Bitcoind {
    daemon: Daemon,
    pub rpc: Rpc,
    datadir: PathBuf,
    rpc_port: u16,
}

impl Bitcoind {
    /// Starts a regtest bitcoind on `datadir`, empty or holding a chain.
    pub fn start(datadir: &Path) -> Result<Self, Error> {
        fs::create_dir_all(datadir).map_err(Error::io(datadir))?;
        let log = datadir.join("bitcoind.log");
        retry_port_taken(&log, || Self::start_once(datadir, &log))
    }

    fn start_once(datadir: &Path, log: &Path) -> Result<Self, Error> {
        let [rpc_port] = free_ports()?;
        let mut command = Command::new("bitcoind");
        command.args([
            "-regtest".to_string(),
            format!("-datadir={}", datadir.display()),
            format!("-rpcport={rpc_port}"),
            "-rpcbind=127.0.0.1".to_string(),
            "-rpcallowip=127.0.0.1".to_string(),
            "-rest=1".to_string(),
            // electrs fetches blocks over many REST connections at once, more
            // than the default 16 bitcoind serves.
            format!("-rpcmaxconnections={RPC_MAX_CONNECTIONS}"),
            "-listen=0".to_string(),
            "-dnsseed=0".to_string(),
            "-fixedseeds=0".to_string(),
            "-printtoconsole=1".to_string(),
            "-nodebuglogfile".to_string(),
        ]);
        let mut daemon = Daemon::spawn(&mut command, log.to_path_buf())?;

        let cookie_path = datadir.join("regtest").join(".cookie");
        let cookie = wait::until("the bitcoind cookie", START_TIMEOUT, || {
            daemon.check_alive()?;
            Ok(fs::read_to_string(&cookie_path).ok())
        })?;
        let rpc = Rpc::new(rpc_port, &cookie);
        wait::until("bitcoind rpc", START_TIMEOUT, || {
            daemon.check_alive()?;
            Ok(rpc.call("getblockcount", json!([])).ok())
        })?;
        Ok(Self {
            daemon,
            rpc,
            datadir: datadir.to_path_buf(),
            rpc_port,
        })
    }

    pub fn datadir(&self) -> &Path {
        &self.datadir
    }

    pub fn height(&self) -> Result<u64, Error> {
        let height = self.rpc.call("getblockcount", json!([]))?;
        height.as_u64().ok_or_else(|| Error::RpcAnswer {
            method: "getblockcount".to_string(),
            answer: height.to_string(),
        })
    }

    pub fn mine(&self, blocks: u32, address: &str) -> Result<(), Error> {
        self.rpc.call(
            "generatetoaddress",
            json!({"nblocks": blocks, "address": address}),
        )?;
        Ok(())
    }

    /// Shuts bitcoind down cleanly, so its datadir can be copied.
    pub fn stop(mut self) -> Result<(), Error> {
        self.rpc.call("stop", json!([]))?;
        self.daemon.wait_success(STOP_TIMEOUT)
    }
}

pub struct Electrs {
    daemon: Daemon,
    port: u16,
}

impl Electrs {
    /// Indexes the chain of `bitcoind` into `dir` with a `--sync-once` run,
    /// for [`Electrs::start`] to serve a copy of: electrs 0.12 serves a
    /// request that lands before its first sync from an empty header chain,
    /// and panics.
    pub fn index(dir: &Path, bitcoind: &Bitcoind) -> Result<(), Error> {
        fs::create_dir_all(dir).map_err(Error::io(dir))?;
        let log = dir.join("electrs-sync.log");
        retry_port_taken(&log, || {
            let [port, monitoring_port] = free_ports()?;
            Daemon::spawn(
                electrs_command(dir, bitcoind, port, monitoring_port).arg("--sync-once"),
                log.clone(),
            )?
            .wait_success(START_TIMEOUT)
        })
    }

    /// Starts electrs on the index in `dir`, built by [`Electrs::index`],
    /// serving `bitcoind`, and waits until it is done with its first mempool
    /// sync and serves the tip. A request answered before that first sync
    /// does not mean electrs is ready: the sync runs on the thread that
    /// handles every request, and holds back the next ones for up to 80 ms.
    pub fn start(dir: &Path, bitcoind: &Bitcoind) -> Result<Self, Error> {
        let log = dir.join("electrs.log");
        retry_port_taken(&log, || {
            let [port, monitoring_port] = free_ports()?;
            let daemon = Daemon::spawn(
                &mut electrs_command(dir, bitcoind, port, monitoring_port),
                log.clone(),
            )?;
            let mut electrs = Self { daemon, port };
            electrs.wait_mempool_synced(&log)?;
            electrs.wait_synced(bitcoind)?;
            Ok(electrs)
        })
    }

    pub fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn wait_mempool_synced(&mut self, log: &Path) -> Result<(), Error> {
        wait::until("electrs to sync its mempool", START_TIMEOUT, || {
            self.daemon.check_alive()?;
            let log = fs::read_to_string(log).map_err(Error::io(log))?;
            Ok(log.contains(ELECTRS_MEMPOOL_SYNCED).then_some(()))
        })
    }

    /// Waits until electrs serves bitcoind's current tip.
    pub fn wait_synced(&mut self, bitcoind: &Bitcoind) -> Result<(), Error> {
        let height = bitcoind.height()?;
        let addr = self.addr();
        wait::until("electrs to reach the tip", START_TIMEOUT, || {
            self.daemon.check_alive()?;
            Ok(electrum_tip(&addr).filter(|tip| *tip >= height))
        })?;
        Ok(())
    }
}

fn electrs_command(dir: &Path, bitcoind: &Bitcoind, port: u16, monitoring_port: u16) -> Command {
    let mut command = Command::new("electrs");
    command
        .arg("--skip-default-conf-files")
        .args(["--network", "regtest"])
        .arg("--db-dir")
        .arg(dir.join("db"))
        .arg("--daemon-dir")
        .arg(bitcoind.datadir())
        .args([
            "--daemon-rpc-addr".to_string(),
            format!("127.0.0.1:{}", bitcoind.rpc_port),
            "--electrum-rpc-addr".to_string(),
            format!("127.0.0.1:{port}"),
            "--monitoring-addr".to_string(),
            format!("127.0.0.1:{monitoring_port}"),
            "--wait-duration-secs".to_string(),
            ELECTRS_WAIT_SECS.to_string(),
            "--log-filters".to_string(),
            "INFO,electrs::mempool=DEBUG".to_string(),
        ]);
    command
}

/// The tip height electrs serves, `None` while it does not answer.
fn electrum_tip(addr: &str) -> Option<u64> {
    let mut stream = TcpStream::connect(addr).ok()?;
    stream.set_read_timeout(Some(ELECTRUM_READ_TIMEOUT)).ok()?;
    stream
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"blockchain.headers.subscribe\",\"params\":[]}\n")
        .ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let answer: Value = serde_json::from_str(&line).ok()?;
    answer["result"]["height"].as_u64()
}

/// Runs `start` again, on fresh ports, while its daemon exits on a port it
/// could not bind: free when picked, a port can be taken by another run
/// before the daemon binds it.
fn retry_port_taken<T>(
    log: &Path,
    mut start: impl FnMut() -> Result<T, Error>,
) -> Result<T, Error> {
    let mut attempt = 1;
    loop {
        match start() {
            Err(Error::Exited { .. }) if attempt < PORT_ATTEMPTS && port_taken(log) => {
                attempt += 1;
            }
            started => return started,
        }
    }
}

fn port_taken(log: &Path) -> bool {
    fs::read_to_string(log)
        .is_ok_and(|log| log.contains("Address already in use") || log.contains("Unable to bind"))
}
