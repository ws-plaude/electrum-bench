# Methodology

How electrum-bench measures each client, and every way a client deviates from
the others. REPORT.md links here; the code is the reference when the two
disagree.

## Fixture

One BIP84 key, watch-only in every client: account `84'/1'/0'` of the
mnemonic `abandon abandon abandon abandon abandon abandon abandon abandon
abandon abandon abandon about` (fingerprint `73c5da0a`). Account `84'/1'/1'`
of the same mnemonic is the funder. `orchestrator/src/fixture.rs` derives
every form, and each run writes them to `results/<rev>/fixture.json`.

| client | what it imports |
| --- | --- |
| bwk, bwk-headers | the multipath descriptor `wpkh([73c5da0a/84'/1'/0']tpub.../<0;1>/*)` |
| bdk | the same descriptor, split by the runner into its `/0/*` and `/1/*` descriptors |
| gdk | the same descriptor, split by the runner into two `core_descriptors` |
| nunchuk | the same descriptor, through `Utils::ParseWalletDescriptor` |
| sparrow | the same descriptor, typed into its watch-only wallet dialog |
| electrum | the account vpub |
| bluewallet | the account vpub, turned into a zpub (same key, other version bytes) |

Gap limit 20 on both chains for every client. It is the default of every
client but Electrum, whose change gap defaults to 10: the runner sets it to 20
through the wallet's `gap_limit_for_change` key.

## Funding profiles

Each profile is a regtest chain built once per run of the bench by
`orchestrator/src/profile.rs`, then copied for every repeat. The funder mines
101 blocks, then sends the fixture txs, 10 per block. Every tx is built with
an explicit input, change address and position, fee rate (2 sat/vB) and
locktime 0, and amounts come from a ChaCha8 RNG with a fixed seed, so the
chain is the same on every run and every machine.

| profile | fixture txs | receive addresses | change spends | gap edge |
| --- | --- | --- | --- | --- |
| `empty` | 0 | 0 | no | no |
| `small` | 10 | 5 | no | no |
| `medium` | 200 | 60 | yes | no |
| `large` | 1000 | 150 | yes | yes |

- Receives first use each receive address once, in order, then reuse a random
  one of them.
- With change spends, every 4th tx spends the fixture's largest confirmed coin
  back to the funder, its change to the next fixture change address.
- With the gap edge, the last receive goes to the last index a gap limit of 20
  still finds: index 168 on `large`, after 19 unused addresses (149 to 167)
  that follow the 149 receive addresses used before.

The tx counts include the spends: every one of them is a fixture tx.

## Scenarios

| id | what the measured run does |
| --- | --- |
| `initial-empty` | first sync of a fresh wallet, `empty` profile only |
| `initial-funded` | first sync of a fresh wallet on a funded profile |
| `restart-idle` | reopen the wallet synced before, nothing changed on chain |
| `restart-blocks` | reopen it after 6 empty blocks were mined while it was closed |
| `restart-newtx` | reopen it after 1 incoming tx (100,000 sat) and 1 block while it was closed |
| `restart-gap` | as `restart-newtx`, the tx paid 5 receive addresses past the first unused one |
| `live-incoming` | sync, then receive 1 tx in the mempool, then confirm it in 1 block, the client running |

The restart scenarios sync the wallet once first, behind a proxy whose numbers
are thrown away, and close the client. The measured run then reopens the same
datadir. The incoming tx goes to the fixture's first unused receive address,
the lowest index with no tx (what a wallet hands out next), except in
`restart-gap`. On `large` that is index 149, in the hole below the gap edge.

`restart-gap` is the case of the same wallet used on a second device, which
handed out the next addresses while this one was closed: the payment lands
inside the gap limit of 20, but past the addresses this client has handed
out. A client that only looks at the addresses it handed out, or at the ones
it already knows of, does not see it until it scans further. On `large` the
first unused address is in the hole below the gap edge, so the payment (index
154) lands below the highest used index (168). The scenario
measures what each client does there, see
[Missed payments](#missed-payments).

## Measurement

### One run

Every repeat of every cell starts from scratch: a fresh copy of the profile's
chain, a fresh bitcoind and electrs on it, a fresh client datadir and a fresh
`bwk-mitm` between the client and electrs. The proxy writes its JSON report
and its trace; the report is kept as `run-N.json` together with the client's
state lines, the trace (`run-N.jsonl`, not committed) holds every element in
order. Each cell runs 5 times by default.

### Done and quiescence

Each runner prints one JSON line once its wallet holds the expected confirmed
balance (see `orchestrator/src/runner.rs` for the contract), then stays
connected. The orchestrator then waits until the proxy has moved no byte for
3 s, read from its `/proc/<pid>/io` counters, then stops the proxy and closes
the client. So:

- requests a client sends right after its done line are counted;
- a keepalive ping or a push that comes after 3 s of silence is not.

`live-incoming` also waits for 3 s of silence before sending the incoming tx,
then for the mempool line, then mines and waits for the confirmed line. Both
waits end as described in [Missed payments](#missed-payments) when the line
does not come.

### Calls, bytes and round-trips

The numbers come from `bwk-mitm`, see its README at the pinned bwk revision.

- **calls**: JSON-RPC elements the client sends. A batch of 42 requests is 42
  calls.
- **bytes up and down**: every byte on the wire, per method plus framing.
  A notification the server pushes counts as bytes down of its method, not as
  a call.
- **framing**: the brackets, commas and newlines that belong to no single
  element. It is its own line in the per-method tables.
- **round-trips**: per connection, a request sent after at least one element
  came down (or the first one) starts a new round-trip. It is the number of
  request bursts, not of TCP writes.
- **connections**: TCP connections the client opened to the proxy.

### Timing

Two times per run, in ms:

- **sync** is measured by the orchestrator, the same way for every client:
  from the moment the proxy accepted the client's first connection to the
  moment the orchestrator read the client's done line. It leaves out what a
  client does before it connects (process, JVM or daemon start, opening its
  datadir) and includes how long the runner takes to notice the sync is done.
- **runner** is the `elapsed_ms` the runner itself prints. Each runner counts
  from a different point, see the client sections. Kept as a second column, it
  is not comparable across clients.

Times are the median of the repeats, with `(min..max)`. They come from one
machine and are only meant to compare clients on the same run.

The committed run under `results/` ran 36 bench processes, one per track,
client and profile, 12 at a time on a 20-core machine. Times were measured
under that load; bytes and calls do not depend on it. Each cell has 3 runs,
except nunchuk on `large`: 1 run, since its first sync alone takes close to a
minute under load. The `runs` column of each table gives the count.

### Missed payments

`restart-newtx`, `restart-gap` and `live-incoming` each send one incoming
payment. A client that does not show it is not a failure and not N/A: the run
is kept, with its traffic, as `missed`, along with the last state the client
reported. The report has a `payment` column for these scenarios, `seen` or
`missed`.

The orchestrator waits for the state line holding the payment. It takes the
payment as missed once the proxy has moved no byte for 35 s since the wait
started or since the client's last state line, or after 60 s in any case.
35 s is above the longest wait between two syncs of any client here (bdk's
32 s under `--watch`), so a client still polling is not cut short. A missed
run then ends like any other: 3 s of silence, then the proxy and the client
are stopped. `sync` has no value for a missed run, as there is no state line
to time.

Runners whose sync is one call with one final state (bdk, bluewallet) print
that state whatever its balance; the others print a state only once it holds
the balance they were told to expect.

## Apples to apples

The main track compares clients as they sync by default, trusting the
confirmations the server reports. Header and proof validation is turned off
wherever a client can turn it off:

| client | header and proof validation |
| --- | --- |
| bwk | off: `header_scanner = false` |
| gdk | off: `spv_enabled: false` |
| sparrow | off: `verifyTransactions: false` |
| bluewallet | none |
| nunchuk | none |
| electrum | on, cannot be turned off: header chain and a merkle proof per tx |
| bdk | on, cannot be turned off: merkle proofs of its confirmed txs and the headers of their blocks |

The headers track compares the two clients that sync the header chain:
`bwk-headers` (bwk with `header_scanner = true`) and Electrum. Its results are
kept apart, under `results/<rev>/headers/`.

Clients that read the block time of a confirmed tx fetch a header for it even
with validation off: bwk, gdk, sparrow and nunchuk count `blockchain.block.header`
calls in the main track.

## Clients

### bwk

bwk is measured at the head of bwk-bitcoin/bwk PR #190
(`a6d09a70a4981571bca5bb59c9008b9ed0b7b786`), based on `bfa87e38`; bwk-mitm
comes from the same revision.

`bench-bwk` (`bench-bwk/src/main.rs`) opens a `bwk::Account` on the multipath
descriptor with SQLite persistence, look-ahead 20 (indexes 0 to 20 on each
keychain, so 42 script hashes on an empty wallet). Done is the first state,
after the first scan response, with the expected confirmed balance.

- Header scanner off: no header chain, no merkle proof. The scanner fetches the
  header of each reported confirmation height, for the block time.
- On every start it subscribes every derived script hash, and fetches history
  and tx bodies only for the ones whose status changed.
- Runner elapsed counts from process start, account open included.

### bwk-headers

The same runner with `--header-scanner`, in the headers track only. The
account then runs bwk's `HeaderFollower` and `Reconciler`: a header chain
synced and validated over two more connections, and a merkle proof per
confirmed tx. Done waits until no confirmed tx is left unverified. 3
connections per run.

### electrum

`bench-electrum` (`runners/electrum/bench_electrum.py`) drives the Electrum
daemon from nixpkgs. A fresh wallet is set up offline: `setconfig oneserver
true`, `setconfig auto_connect false`, `restore <vpub>`. Then the runner starts
`electrum --regtest daemon --server <proxy>:t --oneserver`, loads the wallet
over the daemon's RPC, and polls `is_synchronized` and `getbalance` with a
backoff of 5 to 200 ms. Restart is a new daemon on the same datadir.

- Always syncs the header chain and checks a merkle proof per tx, in both
  tracks: no setting turns it off.
- Gap limit 20 on receive and on change. Electrum's change default is 10;
  the `restore` command has no option for it, so the runner writes
  `gap_limit_for_change` into the wallet file before its first start.
- `PaddedRSTransport` holds requests up to 1 s and pads each write with spaces
  to a power of two, at least 1024 bytes. The padding is counted in the bytes
  up of the element it trails, so a single call costs about 1 KB up and bytes
  up move in steps of 1024.
- On connect it also asks for fees and server data: `estimatefee` 6 times,
  `relayfee`, `mempool.get_fee_histogram`, `server.banner`,
  `server.donation_address`, `server.peers.subscribe`, `server.features`.
- It sends `server.ping` after a random delay (`Interface.ping` in
  `interface.py`): a ping that falls inside the run makes calls drift.
- It adds receive addresses past the gap only when one of the last 20 has a
  tx with at least 3 confirmations (`synchronize_sequence` in `wallet.py`,
  `address_is_old` in `address_synchronizer.py`).
- Runner elapsed counts from runner start: the offline setup commands of a
  fresh wallet and the daemon start are in it.

### bdk

`bench-bdk` (`bench-bdk/src/main.rs`, its own Cargo workspace: bdk_wallet's
rusqlite cannot share a lock with bwk's) follows the `electrum` example of
bdk_wallet: `next_unused_address` then persist, `populate_tx_cache` with the
txs it holds, `full_scan` with stop gap 20 and batch size 5 on a fresh wallet,
`sync` of the revealed spks on a reopened one, then apply and persist. Done is
the call returning with the expected balance. Plain TCP, no TLS feature.

- **Takes a shortcut that misses payments.** On a reopened wallet `sync`
  only looks at the spks bdk itself revealed, and never at the gap past them.
  A payment to an address past the last one bdk handed out, still inside the
  gap limit (a second device using the same descriptor, a restored backup),
  is not seen: `restart-gap` shows it on every profile where the payment
  lands past bdk's revealed tip. bdk leaves it to the app to run `full_scan`
  again at some point; its own example does not. A wallet that has to be
  told to rescan from time to time to find its own money does not sync it.
  bdk's low restart cost on small wallets comes from this shortcut, not from
  a cheaper way to sync the same addresses.
- Never subscribes to script hashes: it re-requests `get_history` for every
  revealed spk on each sync.
- Fetches tx bodies one by one, a round-trip each.
- Always requests a merkle proof for each confirmed tx of each history it
  reads, and the header of each block they are in: there is no switch for it.
  A tx found in two histories, a spend and its change, is proven twice. The
  proofs are cached in memory only, and the example never fills that cache
  from the wallet (`populate_anchor_cache`), so a reopened wallet requests
  every proof again. The tx cache is filled, so tx bodies are not fetched
  again.
- It reports the state after its sync whatever the balance: the sync is one
  call, with no later state to wait for.
- No mempool signal: under `--watch` it syncs again after a delay doubling from
  1 s to 32 s, back to 1 s on a change or a new block. `live-incoming` traffic
  depends on where the incoming tx falls in that schedule.
- Runner elapsed counts from process start.

### gdk

`bench-gdk` (`runners/gdk/bench_gdk.py`) logs into a watch-only singlesig
session of GDK's `electrum-localtest` network with the two descriptors,
`spv_enabled: false`, `gap_limit: 20`, TLS and Tor off. Done is the first
subaccount `synced` notification after which `get_balance` with 1
confirmation matches. GDK keeps its cache in the datadir.

- Scans 20 addresses past the last used one, in batches of 20, so 40
  subscriptions per keychain on an empty wallet.
- 3 connections per run: one for the wallet, one for 24 `estimatefee` and a
  `relayfee` at login, one for a single `server.ping`.
- Polls `headers.subscribe` every 2 s and handles script hash pushes on those
  ticks, so `live-incoming` can differ by a poll between repeats.
- Runner elapsed counts from runner start, `gdk.init` included.
- The pinned `green_gdk` wheel exists for x86_64 Linux only.

### sparrow

`sparrow-runner` (`runners/sparrow/sparrow-runner.sh`) drives Sparrow's
terminal UI (`sparrow-desktop -t`) through tmux on a private Xvfb display
(JavaFX needs one even in terminal mode). The config is merged before every
start: Electrum server type, the proxy URL, no proxy, no exchange rate or
version check, `verifyTransactions: false`, `includeMempoolOutputs: true`.
The wallet is created from the multipath descriptor as a watch-only wallet;
an xpub would make Sparrow probe several script types.

- With `verifyTransactions` off there is no header chain and no merkle proof,
  but it still fetches 2 `block.header` on connect.
- On creation, account discovery requests `get_history` for receive 0 to 19
  before the wallet subscribes. It is part of the numbers.
- Sparrow has no sync-done signal: the runner reads the Balance, Mempool and
  Transactions labels from the screen, and takes the sync as done once they
  and Sparrow's log have not changed for 2 s. The done line is printed after
  those 2 s, so **sync** includes them.
- With `includeMempoolOutputs` the Balance label includes the mempool, the
  runner reports Balance minus Mempool as the confirmed balance.
- Runner elapsed counts from script start to the last change before the 2 s
  window: Xvfb, the JVM start and the keystrokes are in it.

### bluewallet

`bench-bluewallet` (`runners/bluewallet/`) runs BlueWallet's own
`BlueElectrum` and wallet classes under Node, as a test of BlueWallet's own
jest setup (which injects Node's `net` and `tls` and mocks the React Native
modules). It is not the React Native app. It builds a `WatchOnlyWallet` and
runs `fetchBalance` then `fetchTransactions`, as the app's refresh does, then
saves the wallet to the datadir; a restart loads it from there.

- The app's code is mainnet only: the vpub is imported as a zpub, and
  bitcoinjs' mainnet bech32 prefix is set to `bcrt` so the addresses it
  derives match the ones electrs reports.
- No script hash subscriptions: each refresh asks `get_balance` and
  `get_history` for addresses.
- Txs with fewer than 7 confirmations are not cached, so their addresses and
  bodies are fetched again on the next refresh
  (`class/wallets/abstract-hd-electrum-wallet.ts`). That is why
  `restart-idle` fetches tx bodies again, and `restart-blocks`, 6 blocks later,
  fewer.
- The app's Electrum tx cache lives in Realm; the runner replaces Realm with a
  JSON file in the datadir, so a restart starts with the cache the app would
  have.
- The node_modules are built without native modules (node-gyp outputs are
  removed to keep the build reproducible), so secp256k1 runs its pure JS
  fallback: CPU only, no effect on the traffic.
- It reports the state after its refresh whatever the balance, as bdk does.
- `BlueElectrum` batches concurrent requests by timing, so round-trips can
  differ between repeats with the same calls and bytes.
- Runner elapsed counts from after jest starts and the wallet is opened, the
  save included.
- No `live-incoming`, see [N/A cells](#na-cells).

### nunchuk

`bench-nunchuk` (`runners/nunchuk/main.cpp`) links libnunchuk built from
source with `nix/nunchuk.patch`. It opens a regtest `Nunchuk` with one
Electrum server (the proxy) and no proxy, creates the wallet from the
descriptor when it is new, and reads coins and history on every transaction
event. Done is the first state with the expected confirmed balance.

`nix/nunchuk.patch` changes three things, none of which changes which requests
are sent or their order:

- The Liquid synchronizer starts only when a Liquid server is set. Unpatched,
  it connects to `127.0.0.1:50001` directly, never through the proxy, and
  retries every 3 s.
- The sync starts when the first connection listener is registered instead of
  in the constructor, so the runner cannot miss the ONLINE event.
- Requests are queued on the connection's own thread. Unpatched, a request
  queued while the connection opens can be written twice; its second answer
  ends up unattributed, or kills the connection thread.

Other points:

- No header or proof validation; a `block.header` per confirmation height, for
  the block time.
- Batches requests only when the server version starts with `ElectrumX`,
  `electrs/`, `Fulcrum` or `libbitcoin`: electrs here, so batching is on.
- A new wallet's address scan reports no end. The runner polls the local
  database for the first unused address, with a backoff of 1 to 32 ms.
- Runner elapsed counts from runner start, `MakeNunchuk` included.

## Server stack

bitcoind and electrs come from the pinned nixpkgs, see `versions.json`. The
orchestrator starts them itself:

- electrs 0.12 panics when a request arrives before its first index sync, so
  each run builds the index with `electrs --sync-once` first.
- bitcoind runs with `-rest=1 -rpcmaxconnections=256`: electrs opens more
  connections than the default 16.
- electrs polls bitcoind's mempool every 10 s, so an incoming mempool tx shows
  up a few seconds late. That moves times, not bytes.

## Known drift sources

Bytes and calls should be the same on every repeat, and so should whether the
payment was seen. When they are not, the report shows `min..max` and DRIFT.
Known causes:

- **electrum**: `server.ping` at a random time; a run that catches one has 1
  more call.
- **bdk**, `live-incoming`: the number of syncs depends on where the incoming
  tx and the block fall in its backoff.
- **gdk**, `live-incoming`: one `headers.subscribe` poll more or less.
- **bluewallet**: round-trips only, from its timing-based batching.

Times always vary; they are reported as a median and a range.

## N/A cells

A cell is N/A when the client cannot run that scenario at all. Its reason is
in the cell's `na.json` and in the report.

- **bluewallet**, `live-incoming`: the app has no live detection. It syncs on
  launch, on pull-to-refresh and on its own push notifications only.
