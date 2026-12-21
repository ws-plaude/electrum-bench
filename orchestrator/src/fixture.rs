//! The one key every client watches: BIP84 account 0 of a fixed mnemonic, in
//! every form a client may want it. Account 1 of the same mnemonic funds it.

use std::str::FromStr;

use bip39::Mnemonic;
use bitcoin::{
    NetworkKind, base58,
    bip32::{DerivationPath, Xpriv, Xpub},
    secp256k1::Secp256k1,
};
use serde::Serialize;

use crate::error::Error;

pub const MNEMONIC: &str =
    "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
pub const FIXTURE_ACCOUNT: u32 = 0;
pub const FUNDER_ACCOUNT: u32 = 1;
pub const RECEIVE: u32 = 0;
pub const CHANGE: u32 = 1;

const ACCOUNT_PATH: &str = "84'/1'/0'";
const VPUB_VERSION: [u8; 4] = [0x04, 0x5f, 0x1c, 0xf6];
const XPUB_VERSION: [u8; 4] = [0x04, 0x88, 0xb2, 0x1e];

#[derive(Debug, Serialize)]
pub struct Keys {
    pub mnemonic: &'static str,
    pub fingerprint: String,
    pub path: &'static str,
    /// `wpkh([fp/84'/1'/0']tpub/<0;1>/*)`
    pub multipath: String,
    pub receive: String,
    pub change: String,
    pub tpub: String,
    /// The same key under the SLIP-132 BIP84 testnet prefix.
    pub vpub: String,
    /// The same key under the mainnet prefix, for clients importing an xpub.
    pub xpub: String,
    #[serde(skip)]
    master: Xpriv,
}

impl Keys {
    pub fn derive() -> Result<Self, Error> {
        let secp = Secp256k1::new();
        let seed = Mnemonic::parse(MNEMONIC)?.to_seed("");
        let master = Xpriv::new_master(NetworkKind::Test, &seed)?;
        let path = DerivationPath::from_str(ACCOUNT_PATH)?;
        let xpub = Xpub::from_priv(&secp, &master.derive_priv(&secp, &path)?);
        let fingerprint = master.fingerprint(&secp).to_string();
        let tpub = xpub.to_string();
        let single =
            |keychain: u32| format!("wpkh([{fingerprint}/{ACCOUNT_PATH}]{tpub}/{keychain}/*)");
        Ok(Self {
            mnemonic: MNEMONIC,
            multipath: format!("wpkh([{fingerprint}/{ACCOUNT_PATH}]{tpub}/<0;1>/*)"),
            receive: single(RECEIVE),
            change: single(CHANGE),
            vpub: with_version(&xpub, VPUB_VERSION),
            xpub: with_version(&xpub, XPUB_VERSION),
            path: ACCOUNT_PATH,
            fingerprint,
            tpub,
            master,
        })
    }

    /// The private descriptor bitcoind signs with for BIP84 `account` and
    /// `keychain`.
    pub fn private_descriptor(&self, account: u32, keychain: u32) -> String {
        format!("wpkh({}/84h/1h/{account}h/{keychain}/*)", self.master)
    }
}

fn with_version(xpub: &Xpub, version: [u8; 4]) -> String {
    let mut data = xpub.encode();
    data[..4].copy_from_slice(&version);
    base58::encode_check(&data)
}
