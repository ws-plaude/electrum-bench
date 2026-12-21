# electrum-bench

Measures how Electrum wallets sync the same wallet: every request, byte and
round-trip they exchange with an Electrum server, counted by
[bwk-mitm](https://github.com/ws-plaude/bwk/tree/990d12c17a909b15c09c8422654ea3c164113853/mitm)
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
off, `bwk-headers` aside), bwk has the lowest bytes up, bytes down, calls and round-trips in all
26 cells it is compared in (8 scenarios over 1 to 4 wallet sizes), and the
lowest sync time in 18: in the other 8, `bwk-headers`, the same bwk with its
header scanner on, is faster by at most 62 ms. Kept open, it costs the least
of all clients on both wallet sizes of `live-idle`: a ping a minute and
nothing per empty block, about 5 kB an hour, but it does not follow the tip.
`bwk-headers`, which does, costs about 16 kB an hour, the least of the
clients that follow it: a ping a minute on each of its 3 connections and a
252 byte header notification per block.
Every cell where a client sends less than bwk is one where that client takes
its shortcut: bdk on reopen up to `small`, nunchuk in `restart-gap` up to
`medium`, Electrum on calls on a reopened `large` (up to 10 fewer).

On the headers track (bwk with its header scanner against Electrum), the
Electrum shortcut leaves 5 cells to compare, `initial-empty` and
`restart-blocks`: bwk has the lowest of every measure in all 5. In the other
cells Electrum sends up to 11 fewer calls (446 to 457) and 156 fewer bytes
down on `large`, watching up to 24 fewer addresses, and bwk has the lowest
bytes up, round-trips and sync time. Kept open, bwk costs about a tenth of
what Electrum does.

Everything is pinned by the flake, so the same revision gives the same bytes
and calls on any machine. The published numbers are in [REPORT.md](REPORT.md),
how they are measured in [METHODOLOGY.md](METHODOLOGY.md).

## Requirements

- Nix with flakes (`experimental-features = nix-command flakes`).
- x86_64-linux: GDK ships its Python wheel for that platform only. Elsewhere
  the bench builds without `bench-gdk`, and the `gdk` cells fail.
- Linux in any case: the orchestrator reads the proxy's `/proc/<pid>/io`.
- The first build fetches the pinned sources and builds libnunchuk from
  source, which takes a while.

## Reproduce

```sh
# the main track, every client, scenario and profile, 5 repeats per cell
nix run .#bench -- --all

# the headers track: bwk with its header scanner against Electrum
nix run .#bench -- --track headers --all

# one cell, or any subset: each of --client, --scenario and --profile can be repeated
nix run .#bench -- --client bwk --scenario restart-idle --profile medium

# the wallet kept open 10 minutes, every client of both tracks, once per cell
nix run .#bench -- --scenario live-idle --repeat 1
nix run .#bench -- --track headers --scenario live-idle --repeat 1

# REPORT.md and results/<rev>/summary.csv from the results of this revision
nix run .#bench -- report
```

`nix run .#bench -- --help` lists every option. `--repeat <n>` changes the
number of runs per cell, `--results <dir>` where they go, `--idle-secs <n>`
how long `live-idle` keeps the wallet open.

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
    matrix.json      run date and repeats
    <client>/<scenario>/<profile>/
      run-N.json     bwk-mitm's report and the client's state lines, per repeat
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

Each run starts a fresh bitcoind and electrs on a copy of the profile's chain,
so a good part of the time goes into the stack, not the clients. On one
desktop machine (16 threads), one repeat of the main track takes about 10
minutes on each of `empty`, `small` and `medium` and 25 on `large`; the
default 5 repeats take 4 to 5 hours. The headers track has two clients and
takes about a quarter of that. A client that misses a payment costs up to a
minute more per run, see [METHODOLOGY.md](METHODOLOGY.md#missed-payments).
`live-idle` runs in real time: its cells run in parallel with the rest, each
repeat about 11 minutes; a pass of both tracks at 1 repeat took 12 minutes.
