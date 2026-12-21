{
  lib,
  runCommand,
  makeWrapper,
  python3,
  electrum,
}:
# The Electrum runner, driving the nixpkgs Electrum daemon.
runCommand "bench-electrum" { nativeBuildInputs = [ makeWrapper ]; } ''
  install -Dm644 ${../runners/electrum/bench_electrum.py} $out/share/bench-electrum/bench_electrum.py
  makeWrapper ${python3}/bin/python3 $out/bin/bench-electrum \
    --add-flags "-I $out/share/bench-electrum/bench_electrum.py" \
    --prefix PATH : ${lib.makeBinPath [ electrum ]}
''
