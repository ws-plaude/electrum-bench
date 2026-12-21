# Bench runner for BlueWallet: hands the runner contract's arguments to
# bench-runner.test.ts and runs it with jest in BlueWallet's tree, at
# BLUEWALLET_DIR.

usage() {
  cat <<EOF
bench-bluewallet - sync a BlueWallet watch-only wallet and report its state

USAGE:
    bench-bluewallet --descriptor <vpub> --server <host:port> --datadir <dir> [OPTIONS]

OPTIONS:
    --expect-balance <sat>   log when the synced confirmed balance is not this
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    -h | --help)
      usage
      exit 0
      ;;
    --watch)
      echo "bench-bluewallet: --watch is not supported: the app has no live detection, it only syncs on launch, pull-to-refresh or its own push notifications" >&2
      exit 2
      ;;
    --descriptor | --server | --datadir | --expect-balance)
      value="${2:?bench-bluewallet: $1 requires a value}"
      ;;
    *)
      echo "bench-bluewallet: unknown argument: $1" >&2
      exit 2
      ;;
  esac
  case "$1" in
    --descriptor) export BENCH_DESCRIPTOR="$value" ;;
    --server) export BENCH_SERVER="$value" ;;
    --datadir) BENCH_DATADIR="$(realpath -m "$value")" && export BENCH_DATADIR ;;
    --expect-balance) export BENCH_EXPECT_BALANCE="$value" ;;
  esac
  shift 2
done

: "${BENCH_DATADIR:?bench-bluewallet: --datadir is required}"
mkdir -p "$BENCH_DATADIR"
cd "$BLUEWALLET_DIR"
# The jest cache goes in the datadir: the tree is read-only.
exec node node_modules/jest/bin/jest.js --ci --silent --runInBand --forceExit --no-watchman \
  --reporters=default --cacheDirectory="$BENCH_DATADIR/jest-cache" \
  --runTestsByPath tests/bench/bench-runner.test.ts
