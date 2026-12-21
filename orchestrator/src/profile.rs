//! Funding profiles: a regtest chain built once per profile, deterministic
//! from a fixed seed, then copied for every cell.
//!
//! Every tx is built with an explicit input, change address, change position,
//! fee rate and locktime, so bitcoind's coin selection and anti fee sniping
//! never pick anything at random and the txs come out identical on every run.

use std::{
    cmp::Reverse,
    collections::BTreeSet,
    fmt, fs,
    path::{Path, PathBuf},
    str::FromStr,
};

use bitcoin::{Amount, Denomination};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    error::Error,
    fixture::{CHANGE, FIXTURE_ACCOUNT, FUNDER_ACCOUNT, Keys, RECEIVE},
    node::{Bitcoind, Electrs, Rpc},
};

pub const GAP_LIMIT: u32 = 20;
/// Sent to the fixture by the scenarios with an incoming payment.
pub const INCOMING_SAT: u64 = 100_000;
/// How far past the first unused receive address an [`Incoming::InGap`]
/// payment goes, well inside a gap limit of [`GAP_LIMIT`].
pub const GAP_OFFSET: u32 = 5;

const SEED: u64 = 0x656c_6563_7472_756d;
const MATURITY_BLOCKS: u32 = 101;
const TXS_PER_BLOCK: usize = 10;
const SPEND_EVERY: usize = 4;
const FEE_RATE_SAT_VB: u64 = 2;
const RECEIVE_MIN_SAT: u64 = 10_000;
const RECEIVE_MAX_SAT: u64 = 5_000_000;
const FUNDER: &str = "funder";
const FIXTURE: &str = "fixture";
const MINING_INDEX: u32 = 0;
const FUNDER_CHANGE_INDEX: u32 = 1;
const SPEND_TARGET_INDEX: u32 = 2;
const BITCOIND_DIR: &str = "bitcoind";
const ELECTRS_DIR: &str = "electrs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Empty,
    Small,
    Medium,
    Large,
}

/// What a profile puts on chain for the fixture.
struct Shape {
    txs: usize,
    addrs: u32,
    change_spends: bool,
    /// One receive at the last index a gap limit of [`GAP_LIMIT`] still
    /// finds.
    gap_edge: bool,
}

impl Profile {
    pub const ALL: [Profile; 4] = [
        Profile::Empty,
        Profile::Small,
        Profile::Medium,
        Profile::Large,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Profile::Empty => "empty",
            Profile::Small => "small",
            Profile::Medium => "medium",
            Profile::Large => "large",
        }
    }

    fn shape(self) -> Shape {
        match self {
            Profile::Empty => Shape {
                txs: 0,
                addrs: 0,
                change_spends: false,
                gap_edge: false,
            },
            Profile::Small => Shape {
                txs: 10,
                addrs: 5,
                change_spends: false,
                gap_edge: false,
            },
            Profile::Medium => Shape {
                txs: 200,
                addrs: 60,
                change_spends: true,
                gap_edge: false,
            },
            Profile::Large => Shape {
                txs: 1000,
                addrs: 150,
                change_spends: true,
                gap_edge: true,
            },
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Profile {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Profile::ALL
            .into_iter()
            .find(|p| p.name() == s)
            .ok_or_else(|| Error::Args(format!("unknown profile: {s}")))
    }
}

/// What the fixture holds once a profile is funded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expected {
    pub balance: u64,
    pub tx_count: usize,
    /// The lowest receive index with no tx, what a wallet hands out next.
    pub first_unused_receive: u32,
}

/// Where an incoming payment goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incoming {
    /// The fixture's first unused receive address.
    NextUnused,
    /// [`GAP_OFFSET`] receive addresses past it.
    InGap,
}

/// A funded chain and its electrs index, both stopped, ready to be copied
/// for each run.
pub struct Chain {
    template: PathBuf,
    pub expected: Expected,
    mining_address: String,
    funder_change: String,
    incoming_address: String,
    gap_address: String,
}

impl Chain {
    /// Starts a bitcoind and an electrs on a copy of this chain and its
    /// index in `dir`.
    pub fn start(&self, dir: &Path) -> Result<(Bitcoind, Electrs), Error> {
        copy_dir(&self.template, dir)?;
        let bitcoind = Bitcoind::start(&dir.join(BITCOIND_DIR))?;
        let electrs = Electrs::start(&dir.join(ELECTRS_DIR), &bitcoind)?;
        Ok((bitcoind, electrs))
    }

    pub fn mine(&self, bitcoind: &Bitcoind, blocks: u32) -> Result<(), Error> {
        bitcoind.mine(blocks, &self.mining_address)
    }

    /// Pays [`INCOMING_SAT`] to the fixture at `to`.
    pub fn send_incoming(&self, bitcoind: &Bitcoind, to: Incoming) -> Result<(), Error> {
        bitcoind
            .rpc
            .call("loadwallet", json!({"filename": FUNDER}))?;
        let funder = bitcoind.rpc.wallet(FUNDER);
        let input = largest_utxo(&funder, 0)?.ok_or_else(|| Error::RpcAnswer {
            method: "listunspent".to_string(),
            answer: "the funder has no coin".to_string(),
        })?;
        send(
            &funder,
            &input,
            match to {
                Incoming::NextUnused => &self.incoming_address,
                Incoming::InGap => &self.gap_address,
            },
            INCOMING_SAT,
            &self.funder_change,
        )
    }
}

/// Funds `profile` on a fresh chain in `dir`, indexes it, then stops
/// bitcoind.
pub fn build(profile: Profile, keys: &Keys, dir: &Path) -> Result<Chain, Error> {
    let bitcoind = Bitcoind::start(&dir.join(BITCOIND_DIR))?;
    let mut funding = Funding::new(&bitcoind, keys, profile.shape())?;
    bitcoind.mine(MATURITY_BLOCKS, &funding.mining_address)?;
    funding.run()?;
    let expected = Expected {
        balance: funding.fixture_balance()?,
        tx_count: funding.shape.txs,
        first_unused_receive: funding.first_unused_receive(),
    };
    let receive = keys.private_descriptor(FIXTURE_ACCOUNT, RECEIVE);
    let chain = Chain {
        template: dir.to_path_buf(),
        expected,
        mining_address: funding.mining_address,
        funder_change: funding.funder_change,
        incoming_address: address_at(&bitcoind.rpc, &receive, expected.first_unused_receive)?,
        gap_address: address_at(
            &bitcoind.rpc,
            &receive,
            expected.first_unused_receive + GAP_OFFSET,
        )?,
    };
    Electrs::index(&dir.join(ELECTRS_DIR), &bitcoind)?;
    bitcoind.stop()?;
    Ok(chain)
}

struct Utxo {
    txid: String,
    vout: u32,
    sat: u64,
}

struct Funding<'a> {
    bitcoind: &'a Bitcoind,
    keys: &'a Keys,
    shape: Shape,
    rng: ChaCha8Rng,
    funder: Rpc,
    fixture: Rpc,
    mining_address: String,
    funder_change: String,
    spend_target: String,
    /// Receive indexes handed out in order before any is reused.
    fresh_receives: u32,
    used_receives: BTreeSet<u32>,
    change_index: u32,
}

impl<'a> Funding<'a> {
    fn new(bitcoind: &'a Bitcoind, keys: &'a Keys, shape: Shape) -> Result<Self, Error> {
        let funder = create_wallet(bitcoind, keys, FUNDER, FUNDER_ACCOUNT)?;
        let fixture = create_wallet(bitcoind, keys, FIXTURE, FIXTURE_ACCOUNT)?;
        let funder_receive = keys.private_descriptor(FUNDER_ACCOUNT, RECEIVE);
        let funder_address = |index| address_at(&bitcoind.rpc, &funder_receive, index);
        Ok(Self {
            bitcoind,
            keys,
            shape,
            rng: ChaCha8Rng::seed_from_u64(SEED),
            funder,
            fixture,
            mining_address: funder_address(MINING_INDEX)?,
            funder_change: funder_address(FUNDER_CHANGE_INDEX)?,
            spend_target: funder_address(SPEND_TARGET_INDEX)?,
            fresh_receives: 0,
            used_receives: BTreeSet::new(),
            change_index: 0,
        })
    }

    fn run(&mut self) -> Result<(), Error> {
        let txs = self.shape.txs;
        for i in 0..txs {
            let last = i + 1 == txs;
            if last && self.shape.gap_edge {
                self.receive(self.reused_addrs() - 1 + GAP_LIMIT)?;
            } else if !(self.shape.change_spends
                && i % SPEND_EVERY == SPEND_EVERY - 1
                && self.spend()?)
            {
                let index = self.next_receive_index();
                self.receive(index)?;
            }
            if (i + 1) % TXS_PER_BLOCK == 0 || last {
                self.bitcoind.mine(1, &self.mining_address)?;
            }
        }
        Ok(())
    }

    /// The receive addresses regular receives spread over.
    fn reused_addrs(&self) -> u32 {
        self.shape.addrs - u32::from(self.shape.gap_edge)
    }

    fn next_receive_index(&mut self) -> u32 {
        if self.fresh_receives < self.reused_addrs() {
            self.fresh_receives += 1;
            self.fresh_receives - 1
        } else {
            self.rng.random_range(0..self.reused_addrs())
        }
    }

    fn receive(&mut self, index: u32) -> Result<(), Error> {
        let address = address_at(
            &self.bitcoind.rpc,
            &self.keys.private_descriptor(FIXTURE_ACCOUNT, RECEIVE),
            index,
        )?;
        let sat = self.rng.random_range(RECEIVE_MIN_SAT..=RECEIVE_MAX_SAT);
        let input = largest_utxo(&self.funder, 0)?.ok_or_else(|| Error::RpcAnswer {
            method: "listunspent".to_string(),
            answer: "the funder has no coin".to_string(),
        })?;
        send(&self.funder, &input, &address, sat, &self.funder_change)?;
        self.used_receives.insert(index);
        Ok(())
    }

    /// Spends the fixture's largest confirmed coin back to the funder, the
    /// change to its next change address. `false` when it has none.
    fn spend(&mut self) -> Result<bool, Error> {
        let Some(input) = largest_utxo(&self.fixture, 1)? else {
            return Ok(false);
        };
        let change = address_at(
            &self.bitcoind.rpc,
            &self.keys.private_descriptor(FIXTURE_ACCOUNT, CHANGE),
            self.change_index,
        )?;
        let sat = self.rng.random_range(input.sat / 4..=input.sat / 2);
        send(&self.fixture, &input, &self.spend_target, sat, &change)?;
        self.change_index += 1;
        Ok(true)
    }

    fn first_unused_receive(&self) -> u32 {
        (0..)
            .find(|i| !self.used_receives.contains(i))
            .expect("a finite set leaves an index free")
    }

    fn fixture_balance(&self) -> Result<u64, Error> {
        let balances = self.fixture.call("getbalances", json!([]))?;
        let trusted = &balances["mine"]["trusted"];
        trusted
            .as_f64()
            .map(btc_to_sat)
            .ok_or_else(|| Error::RpcAnswer {
                method: "getbalances".to_string(),
                answer: balances.to_string(),
            })
    }
}

/// A blank descriptor wallet holding BIP84 `account` of the fixture
/// mnemonic. Not loaded when bitcoind starts on a copy: only a run that pays
/// loads the funder.
fn create_wallet(bitcoind: &Bitcoind, keys: &Keys, name: &str, account: u32) -> Result<Rpc, Error> {
    bitcoind.rpc.call(
        "createwallet",
        json!({"wallet_name": name, "blank": true, "load_on_startup": false}),
    )?;
    let wallet = bitcoind.rpc.wallet(name);
    let mut requests = Vec::new();
    for keychain in [RECEIVE, CHANGE] {
        let descriptor = with_checksum(&bitcoind.rpc, &keys.private_descriptor(account, keychain))?;
        requests.push(json!({
            "desc": descriptor,
            "active": true,
            "internal": keychain == CHANGE,
            "timestamp": "now",
        }));
    }
    let results = wallet.call("importdescriptors", json!({"requests": requests}))?;
    let imported = results
        .as_array()
        .is_some_and(|all| all.iter().all(|r| r["success"].as_bool() == Some(true)));
    if !imported {
        return Err(Error::RpcAnswer {
            method: "importdescriptors".to_string(),
            answer: results.to_string(),
        });
    }
    Ok(wallet)
}

fn with_checksum(rpc: &Rpc, descriptor: &str) -> Result<String, Error> {
    let info = rpc.call("getdescriptorinfo", json!({"descriptor": descriptor}))?;
    let checksum = info["checksum"].as_str().ok_or_else(|| Error::RpcAnswer {
        method: "getdescriptorinfo".to_string(),
        answer: info.to_string(),
    })?;
    Ok(format!("{descriptor}#{checksum}"))
}

fn address_at(rpc: &Rpc, descriptor: &str, index: u32) -> Result<String, Error> {
    let descriptor = with_checksum(rpc, descriptor)?;
    let addresses = rpc.call(
        "deriveaddresses",
        json!({"descriptor": descriptor, "range": [index, index]}),
    )?;
    addresses[0]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Error::RpcAnswer {
            method: "deriveaddresses".to_string(),
            answer: addresses.to_string(),
        })
}

/// The wallet's largest coin with at least `minconf` confirmations, ties
/// broken by outpoint.
fn largest_utxo(wallet: &Rpc, minconf: u32) -> Result<Option<Utxo>, Error> {
    let unspent = wallet.call("listunspent", json!({"minconf": minconf}))?;
    let parse = |coin: &Value| {
        Some(Utxo {
            txid: coin["txid"].as_str()?.to_string(),
            vout: u32::try_from(coin["vout"].as_u64()?).ok()?,
            sat: btc_to_sat(coin["amount"].as_f64()?),
        })
    };
    let mut coins = unspent
        .as_array()
        .into_iter()
        .flatten()
        .map(|coin| {
            parse(coin).ok_or_else(|| Error::RpcAnswer {
                method: "listunspent".to_string(),
                answer: coin.to_string(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    coins.sort_by(|a, b| (Reverse(a.sat), &a.txid, a.vout).cmp(&(Reverse(b.sat), &b.txid, b.vout)));
    Ok(coins.into_iter().next())
}

fn send(wallet: &Rpc, input: &Utxo, to: &str, sat: u64, change: &str) -> Result<(), Error> {
    let amount = Amount::from_sat(sat).to_string_in(Denomination::Bitcoin);
    let sent = wallet.call(
        "send",
        json!({
            "outputs": [{to: amount}],
            "fee_rate": FEE_RATE_SAT_VB,
            "options": {
                "inputs": [{"txid": input.txid, "vout": input.vout}],
                "add_inputs": false,
                "change_address": change,
                "change_position": 1,
                "locktime": 0,
            },
        }),
    )?;
    if sent["complete"].as_bool() != Some(true) {
        return Err(Error::RpcAnswer {
            method: "send".to_string(),
            answer: sent.to_string(),
        });
    }
    Ok(())
}

fn btc_to_sat(btc: f64) -> u64 {
    (btc * 100_000_000.0).round() as u64
}

/// Copies the tree at `from` into `to`.
pub fn copy_dir(from: &Path, to: &Path) -> Result<(), Error> {
    fs::create_dir_all(to).map_err(Error::io(to))?;
    for entry in fs::read_dir(from).map_err(Error::io(from))? {
        let entry = entry.map_err(Error::io(from))?;
        let target = to.join(entry.file_name());
        if entry.file_type().map_err(Error::io(entry.path()))?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(Error::io(entry.path()))?;
        }
    }
    Ok(())
}
