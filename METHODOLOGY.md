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
| `live-idle` | reopen the wallet, then keep it open 10 minutes while an empty block is mined every minute, `small` and `large` only, see [live-idle](#live-idle) |

The restart scenarios and `live-idle` sync the wallet once first, behind a
proxy whose numbers are thrown away, and close the client. The measured run then reopens the same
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

Every run of every cell starts from a fresh copy: of the profile's chain and
its electrs index, built once per profile, of a fresh bitcoind and electrs on
them, and a fresh `bwk-mitm` between the client and electrs. A scenario that
reopens the wallet starts from a copy of that client's datadir, synced once
per client and profile through a proxy whose numbers are dropped; a fresh
scenario starts from an empty datadir. The proxy writes its JSON report and
its trace; the report is kept as `run-N.json` together with the client's
state lines and the counted numbers, the trace (`run-N.jsonl`, not committed)
holds every element in order.

Runs go on a pool of `--jobs` workers (half the CPUs by default), each with
its own directories and the ports the OS gives it; `live-idle` runs all its
cells at once next to the pool. Every cell runs once. A cell whose first run
took under 10 s runs `--repeat` times in all (3 by default), a longer one
stays at one run: its numbers hold still across repeats, and its time is
mostly the client's own. The `runs` column of each table gives the count. A
cell in both tracks runs once and is written to each.

The datadir copy is the same wallet as the original for every client here.
Sparrow keeps the absolute path of its recent wallet in its config: the
runner points it at the datadir it runs on before every start. Electrum keeps
the path of its last wallet as `current_wallet`, which the daemon never reads:
the runner loads the wallet by its path.

### End of a sync

A runner prints a JSON state line, confirmed balance and tx count, on every
change of its settled state, and never decides that the sync is done (see
`orchestrator/src/runner.rs` for the contract). The orchestrator decides,
from the proxy's trace, which it follows while the proxy runs:

- **sync traffic** is every element of `blockchain.scripthash.*`,
  `blockchain.transaction.get`, `blockchain.transaction.get_merkle`,
  `blockchain.block.header`, `blockchain.block.headers` and `server.version`,
  and the first `blockchain.headers.subscribe` request of each connection with
  its reply. Header notifications, later `headers.subscribe` requests (GDK
  polls it), pings, fee and server requests are not.
- **quiet**: no sync element for 3 s. 3 s is above the longest pause any
  client makes inside a sync once it has printed a state: Electrum holds its
  requests up to 1 s, Sparrow 1.1 s at most in the traces.
- The sync **ends** once the client has printed a state that holds what the
  scenario expects and its sync traffic is quiet. A state that does not hold
  it is final only once neither a sync element nor a state line came for
  35 s: nunchuk pauses up to 9 s between two parts of its scan of a fresh
  `large` wallet under load, after its first state. The end of the sync is
  its last sync element before the quiet.

The expected balance never ends a sync early: it only makes the orchestrator
wait longer for a state that does not hold it. A run whose final state does
not hold it fails the cell, except a payment the scenario sends, see
[Missed payments](#missed-payments).

`live-incoming` sends the incoming tx once the sync has ended, waits for the
mempool state, mines, waits for the confirmed state, then for the sync
traffic to be quiet. Both waits end as described in
[Missed payments](#missed-payments) when the state does not come. Every other
scenario stops the proxy and closes the client at the end of the sync, so
what a client sends after 3 s of quiet, a ping or a push, is not counted.

### Calls, bytes and round-trips

The numbers come from `bwk-mitm`, see its README at the pinned bwk revision,
and its trace.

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
- **connections**: TCP connections the client opened to the proxy that carry
  a counted element.

### Calls left out

Calls that are not part of scanning a wallet are left out of every number,
calls, bytes up and down, round-trips and connections:

- `blockchain.estimatefee`, `blockchain.relayfee`, `mempool.get_fee_histogram`
- `server.banner`, `server.donation_address`, `server.features`,
  `server.peers.subscribe`
- `server.ping`, except in `live-idle`

`server.version` stays counted: it opens every connection of every client. `live-idle` keeps the
pings: keeping a connection open is what it measures, and a ping is what
that costs on an idle connection. Its fee and server requests are left out
there too.

The numbers are recomputed from the report and the trace (`Wire::count` in
`report.rs`): the methods kept, their bytes and calls, plus the unattributed
bucket, which is 0 in every committed run. A round-trip is kept when it holds
at least one kept request; one made only of left-out calls is dropped. A
connection is kept when it carries a kept element: GDK's connections for
its login fees and its single ping are dropped. The framing of a connection,
in each direction, is split in proportion to its kept elements out of all of
them.

Electrum pads each write to at least 1024 bytes. A padded write that holds a
left-out call is left out with it; one that holds a kept call counts its
padding in the bytes up of that call.

### Timing

Two times per run, in ms:

- **sync** is measured by the orchestrator from the trace, the same way for
  every client: from the first byte the client sends to the end of its sync,
  as defined in [End of a sync](#end-of-a-sync), every wait in between
  included. It leaves out what a client does before it connects (process,
  JVM or daemon start, opening its datadir), and it does not depend on when
  the runner prints.
- **runner** is the `elapsed_ms` of the first state line the runner prints.
  Each runner counts from a different point, see the client sections. Kept as
  a second column, it is not comparable across clients.

Times are the median of the runs, with `(min..max)`. They come from one
machine, with `--jobs` runs at once, and are only meant to compare clients
on the same run.

### Missed payments

`restart-newtx`, `restart-gap` and `live-incoming` each send one incoming
payment. A client that does not show it is not a failure and not N/A: the run
is kept, with its traffic, as `missed`, along with the last state the client
reported. The report has a `payment` column for these scenarios, `seen` or
`missed`.

In `restart-newtx` and `restart-gap` the payment is in a block before the
client starts: the sync ends as for any other scenario, and the payment is
missed when its final state, 35 s without a sync element or a state line,
does not hold it. In `live-incoming` the
orchestrator waits for the state holding the payment, and takes it as missed
once no sync element came for 35 s since the wait started or since the
client's last state line, or after 60 s in any case. 35 s is above the
longest wait between two syncs of any client here (bdk's 32 s under
`--watch`), so a client still polling is not cut short.

Every runner prints its states whatever their balance: the orchestrator tells
a missed payment from a match.

## Apples to apples

The main track compares clients as they sync by default, trusting the
confirmations the server reports. Header and proof validation is turned off
wherever a client can turn it off, and bwk runs a second time with it on,
`bwk-headers`, next to the clients that cannot turn it off:

| client | header and proof validation |
| --- | --- |
| bwk | off: `header_scanner = false` |
| bwk-headers | on: `header_scanner = true`, header chain and a merkle proof per confirmed tx |
| gdk | off: `spv_enabled: false` |
| sparrow | off: `verifyTransactions: false` |
| bluewallet | none |
| nunchuk | none |
| electrum | on, cannot be turned off: header chain and a merkle proof per tx |
| bdk | on, cannot be turned off: merkle proofs of its confirmed txs and the headers of their blocks |

The headers track compares the two clients that sync the header chain:
`bwk-headers` and Electrum. Its results are kept apart, under
`results/<rev>/headers/`.

Clients that read the block time of a confirmed tx fetch a header for it even
with validation off: bwk, gdk, sparrow and nunchuk count `blockchain.block.header`
calls in the main track.

## Server batch limits

bwk sends `server.version` first on each connection and splits its batches
only for the server implementations that cap them, by the version string
they answer:

| server | limit | source |
| --- | --- | --- |
| Blockstream electrs-esplora | 20 requests per array | `Blockstream/electrs` new-index `251e99db`, `src/electrum/response.rs:10` |
| mempool electrs | 150 requests per array | `mempool/electrs` `b65a0308`, `src/electrum/server.rs:43` |
| Fulcrum | 345 requests in flight per IP | Fulcrum v2.1.4, `src/Options.h:295`, `src/Servers.cpp:3469-3496` |
| romanz electrs | none | electrs v0.12.1, `src/electrum.rs:537-546` |

The server here is romanz electrs, so bwk sends each batch whole in this
bench. Against a capped server the same scan takes more round-trips, the same
calls and about the same bytes.

## live-idle

What a synced wallet costs while it stays open, per client.

### What runs

The wallet is synced once and closed, as in the restart scenarios, then
reopened behind a fresh proxy. From the end of its sync (see
[End of a sync](#end-of-a-sync)), the orchestrator keeps it open for 600 s of
real time (`--idle-secs` changes it), and mines one empty block every 60 s
from there on: blocks at 1 to 9
minutes, holding only their coinbase, paid to the funder. No payment. Then the
proxy is stopped and the client closed, with no wait for quiet: a client that
polls never goes quiet.

Pings and polls run on the clients' own timers, so the duration cannot be
compressed. The scenario runs on `small` and `large` only. Its cells run in
parallel, each in a thread of its own with its own bitcoind, electrs, proxy
and client on ports the OS picks, next to the rest of the matrix: a full pass
takes about 10 minutes plus the setup. Each cell has 1 run.

### What is recorded

From the proxy's trace, which gives the time, direction, method and bytes of
every element (`idle.rs`):

- **reopen sync bytes**: every element up to the end of the sync, plus the
  responses to requests sent before it.
- **open bytes**, up and down: every other element, in one-second buckets
  from the end of the sync to the end of the 600 s. Elements after it are
  left out.

Fee and server requests are left out, pings are kept, see
[Calls left out](#calls-left-out).

The trace holds the bytes of each element, not the framing between them, so
the open bytes leave out the framing. The totals table of the scenario counts
the whole run on the wire, the 10 minutes open included.

### Attribution

For a client that follows the chain on its own, each element open is idle
traffic or a block's:

- Pings (`server.ping`) are idle wherever they fall. Every client here sends
  them on a timer, never because of a block. Several timers run every 60 s,
  the pace of the blocks, and would otherwise land in a block's window or not
  depending on when the client connected.
- Any other element is the block's when it falls in the block's window: the
  40 s from the second the block is mined in. Every such client reacts within
  2 s; the subtraction below keeps the rest of the window from counting idle
  traffic as the block's.
- Any other element outside every window is idle.

bdk is synced by its runner on a timer, whatever the chain does (see
[bdk poll interval](#bdk-poll-interval)): its traffic follows the clock, not
the blocks, and a window would catch one or two of its syncs depending on
where the timer falls against the block. Every element it sends or receives
while open is idle, it has no bytes per block, and its MB/h is its open bytes
scaled from the 600 s to an hour.

From these:

- **idle bytes/h**: the pings over the whole time open, per
  second, plus the other idle elements over the seconds outside every window,
  per second, times 3600.
- **bytes per block**: the other elements in the windows, less the rate of the
  other elements outside the windows times the seconds of the windows, divided
  by the number of blocks. The subtraction removes what a client sends inside
  a window anyway, GDK's header poll every 2 s.
- **MB/h at 6 blocks/h**: idle bytes/h plus 6 times bytes per block, the
  mainnet pace, idle bytes/h alone for bdk. **MB per 24 h** is 24 times
  that. 1 MB is 1,000,000 bytes.

The report's row and chart line for a cell come from its median run by open
bytes, run-1 when the cell has one run.

### Chart

One SVG per track and profile under `results/<rev>/charts/`: the open bytes
up and down added up second by second, one line per client, the blocks as
dashed vertical lines. Linear axes. When one client's total is more than 10
times the next one, a second chart leaves it out, so the others can be read.

### Per client

What each client does while open, from its source at the pinned version and
from the traces:

| client | while open | per empty block | follows the tip |
| --- | --- | --- | --- |
| bwk | `server.ping` every 60 s (`PING_INTERVAL` in `electrum/src/client/mod.rs` of bwk) | nothing: with the header scanner off it does not subscribe headers, and an empty block changes no script hash status | no: a payment still shows through its script hash subscriptions |
| bwk-headers | the same ping on each of its 3 connections | the header notification of its header follower, which carries the header | yes: the `blockchain.headers.subscribe` of its header follower |
| electrum | `server.ping` after a random delay of 0 to 300 s, sometimes followed by more (`Interface.ping`, `_maybe_send_noise` in `interface.py`); 6 `estimatefee` and a `mempool.get_fee_histogram` every 60 s (`request_fee_estimates`), each padded to 1 KB up, left out | the header notification. The first blocks also subscribe new addresses (5 on `small` at the 2nd block, 24 on `large` at the 1st and 2nd): the fixture's last txs reach 3 confirmations and Electrum extends its addresses past them (`address_is_old`) | yes: `blockchain.headers.subscribe` once connected |
| bdk | none of its own: the runner syncs the revealed spks every 30 s, see below the table | the header notification, unread; the next timer sync reads the new tip | on each timer sync: `blockchain.headers.subscribe` as a request and `blockchain.block.headers` for the last 8 blocks (`fetch_tip_and_latest_blocks` in `src/bdk_electrum_client.rs` of bdk_electrum 0.24.1). The request also subscribes the connection: the notifications wait unread in `electrum_client`'s queue |
| gdk | `blockchain.headers.subscribe` every 2 s, as a request | the header notification | yes: polls `blockchain.headers.subscribe` every 2 s, and gets the notifications too |
| sparrow | `server.ping`, 8 `estimatefee` and a `mempool.get_fee_histogram` every 60 s, the fee requests left out | the header notification | yes: `blockchain.headers.subscribe` once connected |
| bluewallet | `server.ping` from rn-electrum-client's keepalive, then nothing, see below | the header notification, which the app does not read | no: it subscribes, the server pushes a notification per block, and the app never reads it |
| nunchuk | `server.ping` every 5 s (`interval_` in `src/backend/electrum/client.cpp`) | the header notification | yes: `blockchain.headers.subscribe` once connected |

bwk with its header scanner off and BlueWallet do not follow the tip while
open: they pay no header per block, which the others do. `bwk-headers` is the
bwk that follows it, and the one to compare with them on this.

**bdk** has no behaviour of its own once synced: `bdk_electrum` syncs when
the app calls it. The wallets built on it poll on a timer, so the runner does
what they do: a `sync` of the revealed spks every 30 s from the start of the
last one, and nothing else (`bench-bdk --sync-every 30`). 30 s is the median
of their timers, see [bdk poll interval](#bdk-poll-interval). `live-incoming`
keeps its `--watch` backoff.

**bluewallet** does not refresh while open: no timer, and the header
notifications its connection subscribes to are never read. The runner stays
connected without a refresh, which is what the app does. The connection's
`keepAlive` (`index.js` of BlueWallet/rn-electrum-client `83420b8`) arms a
5 s timer after each response and pings when more than 5,000 ms passed since
the last call. Only a response arms it again: when the timer fires 5,000 ms
or less after the last call, it sends nothing and stops for good. How many
pings come before that depends on timing: 11 on `small` and 31 on `large` in
the committed run, none after the third minute.

### bdk poll interval

How often the wallets built on bdk with an Electrum or Esplora backend sync
an open wallet, by default, from their source at the pinned version:

| project | version | backend | interval | what a poll syncs | source |
| --- | --- | --- | --- | --- | --- |
| Liana (lianad) | v16.0 | Electrum (bdk_electrum), or bitcoind | 30 s | every spk of the index, the revealed ones and a lookahead of 30 | [`config.rs#L79-L81`](https://github.com/wizardsardine/liana/blob/v16.0/lianad/src/config.rs#L79-L81), [`electrum/mod.rs#L145-L151`](https://github.com/wizardsardine/liana/blob/v16.0/lianad/src/bitcoin/electrum/mod.rs#L145-L151) |
| LDK Node | v0.7.0 | Electrum or Esplora, or bitcoind | 80 s | the revealed spks (`start_sync_with_revealed_spks`) | [`config.rs#L26`](https://github.com/lightningdevkit/ldk-node/blob/v0.7.0/src/config.rs#L26), [`wallet/mod.rs#L93-L95`](https://github.com/lightningdevkit/ldk-node/blob/v0.7.0/src/wallet/mod.rs#L93-L95) |
| Bitkey app | app/2026.19.0 | Electrum (bdk-ffi `ElectrumClient`) | 10 s, in the foreground only | the revealed spks and a lookahead of 25 per keychain | [`BitcoinWalletSyncFrequency.kt#L14`](https://github.com/proto-at-block/bitkey/blob/b0e023281acca7e65b10e7c2a3c109b92c58f32e/app/domain/wallet/impl/src/commonMain/kotlin/build/wallet/bitcoin/transactions/BitcoinWalletSyncFrequency.kt#L14) |
| Mutiny | v1.7.13 | Esplora | 60 s | the unused spks and the unconfirmed txids | [`nodemanager.rs#L589-L593`](https://github.com/MutinyWallet/mutiny-node/blob/v1.7.13/mutiny-core/src/nodemanager.rs#L589-L593) |
| Proton Wallet | flutter-app `d5be961b` | Esplora (its own client, based on bdk's) | no timer: one sync per new block, the tip checked about every 30 s | the revealed spks, its utxos and unconfirmed txids | [`home.viewmodel.dart#L403-L410`](https://github.com/ProtonWallet/flutter-app/blob/d5be961bbcc9db87da905e50ef4971c87ba15431/lib/scenes/home.v3/home.viewmodel.dart#L403-L410) |
| Bull Bitcoin mobile | v6.16.0 | Electrum (bdk_flutter) | no timer: on start, navigation, resume and pull to refresh | a `full_scan` | [`sync_coordinator.dart#L61`](https://github.com/SatoshiPortal/bullbitcoin-mobile/blob/v6.16.0/lib/core/sync/sync_coordinator.dart#L61) |

The Fedimint gateway runs a fork of LDK Node with the same 80 s default
([`config.rs#L26`](https://github.com/fedimint/ldk-node/blob/92c9c58dd05804be06f71eb3e4e64cecaf753943/src/config.rs#L26)),
counted once with it. Padawan wallet, bdk-cli and the bdk examples sync on a
user action or once, with no timer.

The runner uses the median of the Electrum wallets with a timer: Liana 30 s,
LDK Node 80 s and Bitkey 10 s give 30 s. The median rather than the mean,
40 s: both ends are not what an idle open wallet does, Bitkey syncs every 10 s
only while the app is on screen, and LDK Node is a Lightning node whose
on-chain wallet is secondary. Adding Mutiny's 60 s on Esplora gives 45 s,
median or mean.

The runner syncs the revealed spks only, as LDK Node does: Liana and Bitkey
also sync a lookahead past them on each poll, and cost more per poll than
the runner does.

### Limits

- The duration is real time, and 10 minutes is short against timers of up to
  5 minutes: Electrum's random ping moves its idle rate from run to run.
- Regtest empty blocks: a mainnet block may pay the wallet, and the mempool is
  never empty. This measures the cost of staying open, not of receiving.
- The extrapolation assumes the 10 minutes repeat: a client whose behaviour
  changes after a while (BlueWallet's keepalive, Electrum's address extension
  on the first blocks) is over or under counted.
- bdk fetches the tip and the last 8 headers on every timer sync, block or
  not. What a block adds is the header notification it leaves unread, about
  250 bytes, counted here 60 times an hour instead of 6: about 13 kB an hour
  too many in its MB/h.
- Server behaviour is electrs 0.12's: a server pushing more, or less, changes
  the numbers of every client.

## Clients

### bwk

bwk is measured at the head of bwk-bitcoin/bwk PR #190
(`4b931ff52c0f9a45c71ab1581e5df305de10e9d5`), based on `bfa87e38`; bwk-mitm
comes from the same revision.

`bench-bwk` (`bench-bwk/src/main.rs`) opens a `bwk::Account` on the multipath
descriptor with SQLite persistence, look-ahead 20: 20 addresses past the last
used one on each keychain, indexes 0 to 19 on a keychain with none used, so 40
script hashes on an empty wallet. It prints a state on every change of the
account's confirmed balance and tx count.

- Header scanner off: no header chain, no merkle proof. The scanner fetches the
  header of each reported confirmation height, for the block time.
- On every start it subscribes every derived script hash, and fetches history
  and tx bodies only for the ones whose status changed. A tx found in several
  histories is fetched once.
- Runner elapsed counts from process start, account open included.

### bwk-headers

The same runner with `--header-scanner`, in both tracks. The account then
runs bwk's `HeaderFollower` and `Reconciler`: a header chain synced and
validated over two more connections, and a merkle proof per confirmed tx.
3 connections per run.

### electrum

`bench-electrum` (`runners/electrum/bench_electrum.py`) drives the Electrum
daemon from nixpkgs. A fresh wallet is set up offline: `setconfig oneserver
true`, `setconfig auto_connect false`, `restore <vpub>`. Then the runner starts
`electrum --regtest daemon --server <proxy>:t --oneserver`, loads the wallet
over the daemon's RPC, and polls `is_synchronized` and `getbalance` with a
backoff of 5 to 200 ms, and prints a state on every change once the wallet is
synchronized. Restart is a new daemon on the same datadir.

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
  They are left out, see [Calls left out](#calls-left-out).
- It sends `server.ping` after a random delay (`Interface.ping` in
  `interface.py`), left out outside `live-idle`.
- **Takes a shortcut right after activity.** It extends its gap only past
  addresses whose history has at least 3 confirmations (`synchronize_sequence`
  in `wallet.py`, `address_is_old` with `req_conf=3` in
  `address_synchronizer.py`, its "reorg-safe(ish)" roll-forward). Until the
  last txs reach 3 confirmations it watches fewer than 20 unused addresses: 24
  fewer subscriptions on `large` in `initial-funded`, none past receive index
  168 and 16 past change index 246 on a reopened `large`, 15 past change index
  47 on a reopened `medium`. That covers `initial-funded`, `restart-idle`,
  `restart-newtx`, `restart-gap`, `live-incoming` and `live-idle`, where it
  catches up on the first blocks; not `restart-blocks`, whose 6 blocks bring
  the fixture's last txs past 3 confirmations. It is flagged there and left
  out of the standing, as bdk is.
- Runner elapsed counts from runner start: the offline setup commands of a
  fresh wallet and the daemon start are in it.

### bdk

`bench-bdk` (`bench-bdk/src/main.rs`, its own Cargo workspace: bdk_wallet's
rusqlite cannot share a lock with bwk's) follows the `electrum` example of
bdk_wallet: `next_unused_address` then persist, `populate_tx_cache` with the
txs it holds, `full_scan` with stop gap 20 and batch size 5 on a fresh wallet,
`sync` of the revealed spks on a reopened one, then apply and persist, and
prints the state. Plain TCP, no TLS feature.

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
- No mempool signal: under `--watch` it syncs again after a delay doubling from
  4 s to 32 s, back to 4 s on a change or a new block. 4 s is above the 3 s
  quiet of [End of a sync](#end-of-a-sync), so a sync of the watch is never
  read as part of the one before it. `live-incoming` traffic
  depends on where the incoming tx falls in that schedule.
- In `live-idle`, `--sync-every 30` instead: a sync of the revealed spks
  every 30 s, see [bdk poll interval](#bdk-poll-interval).
- Runner elapsed counts from process start.

### gdk

`bench-gdk` (`runners/gdk/bench_gdk.py`) logs into a watch-only singlesig
session of GDK's `electrum-localtest` network with the two descriptors,
`spv_enabled: false`, `gap_limit: 20`, TLS and Tor off. It prints a state,
`get_balance` with 1 confirmation and the tx count, on every subaccount
`synced` notification that changes it. GDK keeps its cache in the datadir.

- Scans 20 addresses past the last used one, in batches of 20, so 40
  subscriptions per keychain on an empty wallet.
- 3 connections per run: one for the wallet, one for 24 `estimatefee` and a
  `relayfee` at login, one for a single `server.ping`. The last two carry
  only left-out calls and are not counted.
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
  Transactions labels from the screen, prints its first state once they and
  Sparrow's log have not changed for 2 s, then one on every change. **sync**
  comes from the trace and does not include those 2 s.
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
event, printing a state on every change.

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
- **Takes a shortcut past a payment.** It subscribes its stored addresses on
  each sync (`ElectrumSynchronizer::BlockchainSync` over
  `NunchukWalletDb::GetAllAddressData`): the highest stored index, `MAX(IDX)`
  in `walletdb.cpp`, plus the gap, so 20 past the first unused address. A
  payment inside that window does not widen it: past a payment 5 addresses
  after the first unused one it watches only 15 unused addresses until a
  rescan. The traces show it in `restart-gap` on `small` and `medium` (no
  subscription past the 47 and 150 of `restart-idle`); on `large` the payment
  lands below the highest used index. A payment at the first unused address
  leaves it 20 (`live-incoming`), or is followed by 20 more subscriptions
  (`restart-newtx`). It is flagged in `restart-gap` and left out of the
  standing there, as bdk is.
- A new wallet's address scan reports no end. The runner polls the local
  database for the first unused address, with a backoff of 1 to 32 ms.
- Runner elapsed counts from runner start, `MakeNunchuk` included.

## Server stack

bitcoind and electrs come from the pinned nixpkgs, see `versions.json`. The
orchestrator starts them itself:

- electrs 0.12 panics when a request arrives before its first index sync, so
  each profile's index is built once with `electrs --sync-once`, and every
  run serves a copy of it.
- A run starts only once electrs has logged the end of its first mempool
  sync. Before that, electrs answers one request, then starts its rocksdb
  compactions and loads the mempool on the thread that serves every request,
  which held back the handshake of a client connecting in its first 100 ms
  by 15 to 80 ms.
- bitcoind runs with `-rest=1 -rpcmaxconnections=256`: electrs opens more
  connections than the default 16.
- electrs polls bitcoind every second (`--wait-duration-secs 1`, 10 s by
  default), so an incoming tx shows up within a second. That moves times, not
  bytes.

## Known drift sources

Bytes and calls should be the same on every repeat, and so should whether the
payment was seen. When they are not, the report shows `min..max` and DRIFT.
Known causes:

- **electrum**, `live-idle`: `server.ping` at a random time, its idle rate
  moves with them.
- **electrum**, bytes up: a padded write counts its padding on its last
  element. When a write groups left-out calls with kept ones, which one is
  last depends on timing, so bytes up move by up to a padding, about 1 KB.
- **bdk**, `live-incoming`: the number of syncs depends on where the incoming
  tx and the block fall in its backoff.
- **gdk**, `live-incoming`: one `headers.subscribe` poll more or less.
- **bluewallet**: round-trips only, from its timing-based batching. In
  `live-idle`, the number of keepalive pings before they stop.

Times always vary; they are reported as a median and a range.

## N/A cells

A cell is N/A when the client cannot run that scenario at all. Its reason is
in the cell's `na.json` and in the report.

- **bluewallet**, `live-incoming`: the app has no live detection. It syncs on
  launch, on pull-to-refresh and on its own push notifications only.
