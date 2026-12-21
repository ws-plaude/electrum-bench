# electrum-bench

Measures how Electrum wallets sync the same wallet: every request, byte and
round-trip they exchange with an Electrum server, counted by
[bwk-mitm](https://github.com/ws-plaude/bwk/tree/4b931ff52c0f9a45c71ab1581e5df305de10e9d5/mitm)
sitting between the client and a local regtest electrs.

Clients: bwk (with its header scanner off, and on as `bwk-headers`), bdk,
Electrum, Sparrow, Blockstream GDK, libnunchuk and BlueWallet. Liana is left
out, it syncs through bdk_electrum.

## Where bwk stands

Three clients take a shortcut that makes them watch fewer addresses than the
others in some scenarios, and are left out of the comparison there, on both
sides: bdk in every scenario that reopens a wallet (it syncs only the
addresses it handed out and misses a payment past them, see `restart-gap`),
Electrum in `initial-funded` and every reopen but `restart-blocks` (it
extends its gap only past txs with 3 confirmations), nunchuk in `restart-gap`
(a payment inside its window does not widen it). See
[METHODOLOGY.md](METHODOLOGY.md#clients). The standing tables at the top of
[REPORT.md](REPORT.md) are generated from the results.

On the main track (no header or proof validation where a client can turn it
off, `bwk-headers` aside), bwk has the lowest bytes up, bytes down and calls
in all 26 cells it is compared in (8 scenarios over 1 to 4 wallet sizes), the
lowest round-trips in 25 and the lowest sync time in 22. Its round-trips in
`live-idle` small count the 10 minutes it is kept open: 11, its subscribe
array and a ping a minute, against BlueWallet's 9, whose pings stop after
about 3 minutes. Its sync time is behind `bwk-headers` in 4 cells, by 1 to
18 ms (`restart-blocks` large 36 ms against 18, `restart-idle` large 31
against 23, `restart-idle` small 4 against 3, `live-incoming` empty 5
against 2), on the same requests: in `restart-blocks` large electrs answers
the same array of 456 subscribes in 34 ms for one and 16 ms for the other.
electrs computes such an array on a thread pool, so its time follows the CPU
the 10 runs going at once leave it. The bench now waits for electrs to finish
its startup work before a run starts, which held back bwk's `server.version`
by up to 80 ms before: its reply takes 1.1 ms at p90 over all of bwk's runs,
against 21 ms before. Fee, server and ping calls are left out of the counts,
see [METHODOLOGY.md](METHODOLOGY.md#calls-left-out).

`bwk-headers`, the same bwk with its header scanner on, does against every
client but bwk: the lowest bytes up in 16 of 26 cells, bytes down in 13, calls
in 12, round-trips in 3, sync time in 24. It is behind nunchuk in
`live-idle` large (184 ms against 86: electrs took 179 ms on its subscribe
array, the `live-idle` runs all start at once next to the pool) and in
`live-incoming` large (26 ms against 21). It pays for its validation: the
header chain (16 kB down on an empty wallet), a merkle proof per confirmed tx
(on `large`, `initial-funded`, 425 kB up and 1.03 MB down against Sparrow's
282 kB and 690 kB, the lowest there), and 3 connections, each opened with
`server.version`, which is most of its extra round-trips against nunchuk.

Kept open, bwk moves the least over the 10 minutes of `live-idle` (about 1 kB,
one ping a minute), but it does not follow the tip. BlueWallet has the lowest
extrapolated cost: its keepalive pings stop for good after about 3 minutes and
it never reads the header notifications the server keeps pushing, 2.1 to 3.3
kB an hour against bwk's 5 to 6 kB. `bwk-headers`, which follows the tip,
costs 17 to 19 kB an hour: a ping a minute on each of its 3 connections and a
252 byte header notification per block, more than Sparrow (7.5 kB an hour
once its fee polls are left out) and less than Electrum (28 to 31 kB), nunchuk
(65 kB) and GDK (532 kB).

On the headers track (bwk with its header scanner against Electrum), the
Electrum shortcut leaves 5 cells to compare, `initial-empty` and
`restart-blocks`: `bwk-headers` has the lowest bytes, round-trips and sync
time in all 5, and one call more than Electrum in each, the `server.version`
of its extra connections. Kept open, it costs about 60% of what Electrum
does.

Everything is pinned by the flake, so the same revision gives the same bytes
and calls on any machine. The published numbers are in [REPORT.md](REPORT.md),
how they are measured in [METHODOLOGY.md](METHODOLOGY.md).

## Requirements

- Nix with flakes (`experimental-features = nix-command flakes`).
- x86_64-linux: GDK ships its Python wheel for that platform only. Elsewhere
  the bench builds without `bench-gdk`, and the `gdk` cells fail.
- The first build fetches the pinned sources and builds libnunchuk from
  source, which takes a while.

## Reproduce

```sh
# both tracks, every client, scenario and profile, live-idle included
nix run .#bench -- --track main --track headers --all

# the main track only
nix run .#bench -- --all

# the headers track: bwk with its header scanner against Electrum
nix run .#bench -- --track headers --all

# one cell, or any subset: each of --client, --scenario and --profile can be repeated
nix run .#bench -- --client bwk --scenario restart-idle --profile medium

# REPORT.md and results/<rev>/summary.csv from the results of this revision
nix run .#bench -- report
```

`nix run .#bench -- --help` lists every option. `--jobs <n>` sets how many
runs go at once (half the CPUs by default), `--repeat <n>` the runs of a cell
whose first run is under 10 s (3 by default, a longer one runs once),
`--results <dir>` where they go, `--idle-secs <n>` how long `live-idle` keeps
the wallet open.

`nix develop` gives a shell with bitcoind, electrs, bwk-mitm, the Electrum
runner and a Rust toolchain, for working on the orchestrator.

## Results

A run writes under `results/<rev>/`, `<rev>` being the short revision of the
flake (`-dirty` when the tree has changes):

```
results/<rev>/
  versions.json      version of every pinned piece
  fixture.json       the watched key in every form a client imports
  summary.csv        one row per run, written by `report`
  charts/            the live-idle charts, written by `report`
  <track>/<server>/
    matrix.json      run date and the most runs per cell
    <client>/<scenario>/<profile>/
      run-N.json     bwk-mitm's report, the counted numbers and the client's
                     state lines, per repeat
      run-N.jsonl    bwk-mitm's trace, per repeat (not committed)
      na.json        instead of runs, when the client cannot run the scenario
```

`report` reads `results/<rev>/` for the revision it is run from, or the one
given with `--rev`, and writes `REPORT.md` (`--out` to change it).

## Compare with the committed results

The committed results are the ones under `results/`, and `REPORT.md` is
generated from them. After a run of your own:

```sh
# bytes and calls per run, without the times
cut -d, -f1-11 results/<committed rev>/summary.csv > committed.csv
cut -d, -f1-11 results/<your rev>/summary.csv > mine.csv
diff committed.csv mine.csv
```

Bytes and calls should match. Round-trips can differ for a few clients, and
some cells drift between repeats for known reasons, see
[METHODOLOGY.md](METHODOLOGY.md#known-drift-sources). Times depend on the
machine.

`nix run .#bench -- report` also rewrites `REPORT.md` from your results, so
`git diff REPORT.md` shows the same comparison in the report's layout.

## What is pinned, and where

| piece | pinned by |
| --- | --- |
| nixpkgs: bitcoind, electrs, Electrum, Sparrow, Node, Python, toolchains | `flake.lock` input `nixpkgs` |
| bwk: bwk-mitm and bench-bwk | `flake.lock` input `bwk`, the same revision in `bench-bwk/Cargo.toml`: the head of bwk-bitcoin/bwk PR #190, based on `bfa87e38`; bwk-mitm's own lock in `nix/bwk-mitm.Cargo.lock` (bwk is a library and tracks none) |
| bdk_wallet, bdk_electrum | exact versions in `bench-bdk/Cargo.toml`, `bench-bdk/Cargo.lock` |
| orchestrator and bench-bwk crates | `Cargo.lock` |
| BlueWallet source | `flake.lock` input `bluewallet` |
| BlueWallet node_modules | fixed-output hash in `nix/bluewallet.nix` (`npm ci` with its install scripts) |
| libnunchuk source | `flake.lock` input `libnunchuk`, its submodules by revision and hash in `nix/nunchuk.nix` |
| libnunchuk fixes | `nix/nunchuk.patch` |
| GDK | the `green_gdk` 0.78.2 wheel, by sha256 in `nix/gdk.nix` |

`nix/nunchuk.patch` fixes three things that keep libnunchuk from running
behind the proxy: a Liquid synchronizer that connects to `127.0.0.1:50001`
directly when no Liquid server is set, a race that can fire the ONLINE event
before a listener is registered, and a race that can write a request twice.
It does not change which requests libnunchuk sends, see
[METHODOLOGY.md](METHODOLOGY.md#nunchuk).

The BlueWallet node_modules hash covers the output of `npm ci`. If it ever
fails to match, the build prints the hash it got: a dependency served
different bytes, which is worth a look before updating the hash.

## Runtime

Every profile's chain and electrs index are built once per run, every client
syncs a wallet once per profile for the scenarios that reopen it, and runs
then go 10 at a time with their own copies (`--jobs`, half the CPUs by
default). On one desktop machine (20 threads), the whole matrix of both
tracks, `live-idle` included, took 11 minutes 53 s: 2 minutes for the chains
and the 32 synced wallets, the rest for 204 cells, `live-idle`'s 10 minutes
running next to them. The run before this pipeline took about 29 minutes in
two passes (17 minutes for the rest at 12 processes, 12 for `live-idle`), and
4 to 5 hours as a single process at 5 repeats.

A cell whose first run is under 10 s runs 3 times, a longer one once. A
client that misses a payment costs 35 s more per run, see
[METHODOLOGY.md](METHODOLOGY.md#missed-payments).
