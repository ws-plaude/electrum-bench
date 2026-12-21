{
  lib,
  stdenv,
  runCommand,
  makeWrapper,
  bitcoind,
  electrs,
  bwk-mitm,
  workspace,
  bench-electrum,
  bench-bdk,
  bench-gdk,
  sparrow-runner,
  bench-bluewallet,
  bench-nunchuk,
  rev,
}:
# The orchestrator with every program it drives on its PATH, and the flake
# revision its results are filed under.
runCommand "electrum-bench" { nativeBuildInputs = [ makeWrapper ]; } ''
  makeWrapper ${workspace}/bin/electrum-bench $out/bin/electrum-bench \
    --set ELECTRUM_BENCH_REV ${rev} \
    --prefix PATH : ${
      lib.makeBinPath (
        [
          bitcoind
          electrs
          bwk-mitm
          workspace
          bench-electrum
          bench-bdk
          sparrow-runner
          bench-bluewallet
          bench-nunchuk
        ]
        ++ lib.optional (lib.meta.availableOn stdenv.hostPlatform bench-gdk) bench-gdk
      )
    }
''
