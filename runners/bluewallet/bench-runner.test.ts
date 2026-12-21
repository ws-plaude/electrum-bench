/* Bench runner for BlueWallet: syncs one watch-only wallet as the app does and
 * prints its state as a JSON line, following the runner contract of the
 * orchestrator. Runs as a jest test under BlueWallet's own jest config, whose
 * tests/setup.js injects Node's net and tls and mocks the React Native
 * modules. bench-bluewallet passes the contract's arguments in BENCH_*
 * variables. */
import fs from 'fs';
import path from 'path';
import bs58check from 'bs58check';
import * as bitcoin from 'bitcoinjs-lib';
import DefaultPreference from 'react-native-default-preference';

import * as BlueElectrum from '../../blue_modules/BlueElectrum';
import { GROUP_IO_BLUEWALLET } from '../../blue_modules/currency';
import { WatchOnlyWallet } from '../../class/wallets/watch-only-wallet';

// The app keeps its Electrum tx cache in an encrypted realm; this keeps it in
// the datadir instead, so a rerun starts with the cache the app would have.
jest.mock('realm', () => {
  const mockFs = require('fs');
  const mockPath = require('path');
  const file = mockPath.join(process.env.BENCH_DATADIR, 'electrumcache.json');
  const rows: Record<string, any> = mockFs.existsSync(file) ? JSON.parse(mockFs.readFileSync(file, 'utf8')) : {};
  const instance = {
    objectForPrimaryKey: (_type: string, key: string) => rows[key],
    write: (fn: () => void) => {
      fn();
      mockFs.writeFileSync(file, JSON.stringify(rows));
    },
    create: (_type: string, row: any) => {
      rows[row.cache_key] = row;
    },
    delete: () => {},
    objects: () => Object.values(rows),
    close: () => {},
    isClosed: false,
  };
  const Realm: any = {
    open: async () => instance,
    UpdateMode: { Modified: 'modified', All: 'all', Never: 'never' },
  };
  return { __esModule: true, default: Realm, ...Realm };
});

// The largest delay a Node timer takes: the test lasts until stdin closes.
const NO_TIMEOUT_MS = 2 ** 31 - 1;
jest.setTimeout(NO_TIMEOUT_MS);

const WALLET_FILE = 'wallet.json';
const VPUB_PREFIX = 'vpub';
const ZPUB_VERSION = Buffer.from('04b24746', 'hex');
const MS_PER_SEC = 1000;

// BlueWallet only knows mainnet. electrs reports regtest addresses (bcrt1) in
// its verbose transactions, which the wallet matches against the addresses it
// derives, so its mainnet must speak bcrt.
(bitcoin.networks.bitcoin as any).bech32 = 'bcrt';

type Args = {
  vpub: string;
  host: string;
  port: string;
  datadir: string;
  expectBalance?: number;
};

type State = {
  balance: number;
  tx_count: number;
};

function numberVar(name: string): number | undefined {
  const value = process.env[name];
  if (value === undefined) return undefined;
  const n = Number(value);
  if (!Number.isSafeInteger(n) || n < 0) throw new Error(`invalid ${name}: ${value}`);
  return n;
}

function readArgs(): Args {
  const env = process.env;
  const [host, port] = (env.BENCH_SERVER ?? '').split(':');
  if (!env.BENCH_DESCRIPTOR || !host || !port || !env.BENCH_DATADIR) {
    throw new Error('BENCH_DESCRIPTOR, BENCH_SERVER (host:port) and BENCH_DATADIR are required');
  }
  return {
    vpub: env.BENCH_DESCRIPTOR,
    host,
    port,
    datadir: env.BENCH_DATADIR,
    expectBalance: numberVar('BENCH_EXPECT_BALANCE'),
  };
}

// The app imports zpubs only. A vpub holds the same key under the testnet
// version, so it derives the same scripts and the same Electrum scripthashes.
function vpubToZpub(vpub: string): string {
  if (!vpub.startsWith(VPUB_PREFIX)) throw new Error(`not a vpub: ${vpub}`);
  const raw = Buffer.from(bs58check.decode(vpub));
  ZPUB_VERSION.copy(raw, 0);
  return bs58check.encode(raw);
}

// Opens the wallet as BlueApp.loadFromDisk does, or creates it.
function openWallet(file: string, vpub: string): WatchOnlyWallet {
  if (fs.existsSync(file)) {
    const wallet = WatchOnlyWallet.fromJson(fs.readFileSync(file, 'utf8'));
    wallet.init();
    return wallet;
  }
  const wallet = new WatchOnlyWallet();
  wallet.setSecret(vpubToZpub(vpub));
  wallet.init();
  return wallet;
}

// Persists the wallet with its txs. The app offloads the txs to its own realm
// and reads them back on load, which gives the same wallet.
function saveWallet(file: string, wallet: WatchOnlyWallet) {
  wallet.prepareForSerialization();
  fs.writeFileSync(file, JSON.stringify(wallet));
}

function stateOf(wallet: WatchOnlyWallet): State {
  const hd: any = wallet._hdWalletInstance;
  // getBalance is the confirmed balance minus any unconfirmed spend.
  const unconfirmed = hd.getUnconfirmedBalance();
  return {
    balance: hd.getBalance() - Math.min(unconfirmed, 0),
    tx_count: wallet.getTransactions().length,
  };
}

// One refresh as StorageProvider.refreshAllWalletTransactions runs it.
async function refresh(wallet: WatchOnlyWallet, file: string) {
  if (!(await BlueElectrum.ensureConnected())) throw new Error('cannot connect to the Electrum server');
  await wallet.fetchBalance();
  await wallet.fetchTransactions();
  saveWallet(file, wallet);
}

afterAll(() => BlueElectrum.forceDisconnect());

it('bench', async () => {
  fs.writeSync(2, `bench-bluewallet: jest started in ${Math.round(process.uptime() * MS_PER_SEC)} ms\n`);
  const args = readArgs();
  fs.mkdirSync(args.datadir, { recursive: true });
  const file = path.join(args.datadir, WALLET_FILE);

  await DefaultPreference.setName(GROUP_IO_BLUEWALLET);
  await DefaultPreference.set(BlueElectrum.ELECTRUM_HOST, args.host);
  await DefaultPreference.set(BlueElectrum.ELECTRUM_TCP_PORT, args.port);

  const wallet = openWallet(file, args.vpub);
  const start = Date.now();
  await refresh(wallet, file);
  const state = stateOf(wallet);
  // A refresh has one final state: it is reported whatever its balance, the
  // orchestrator tells a missed payment from a match.
  if (args.expectBalance !== undefined && args.expectBalance !== state.balance) {
    fs.writeSync(2, `bench-bluewallet: synced balance ${state.balance}, expected ${args.expectBalance}\n`);
  }
  fs.writeSync(1, JSON.stringify({ ...state, elapsed_ms: Date.now() - start }) + '\n');

  // The app has no live detection, the runner only waits for stdin to close.
  await new Promise<void>(resolve => {
    process.stdin.on('end', resolve);
    process.stdin.resume();
  });
});
