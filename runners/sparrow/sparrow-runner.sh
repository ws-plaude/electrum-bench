# Bench runner for Sparrow: drives its terminal UI (`-t`) through tmux on a
# private Xvfb display, see orchestrator/src/runner.rs for the contract.

usage() {
    cat <<EOF
sparrow-runner - sync a watch-only Sparrow wallet and report its state

USAGE:
    sparrow-runner --descriptor <d> --server <host:port> --datadir <dir>
                   [--expect-balance <sat>] [--watch <secs>]
EOF
}

WALLET=bench
CONNECT_TIMEOUT_S=120
SCREEN_TIMEOUT_S=60
SYNC_TIMEOUT_S=600
QUIT_TIMEOUT_S=30
# Labels and Sparrow's own log lines unchanged this long: the sync is done.
QUIET_MS=2000
BACKOFF_MIN_MS=5
BACKOFF_MAX_MS=200

descriptor=""
server=""
datadir=""
expect_balance=""
watch_secs=""
while [ $# -gt 0 ]; do
    case "$1" in
        --descriptor) descriptor="$2"; shift 2 ;;
        --server) server="$2"; shift 2 ;;
        --datadir) datadir="$2"; shift 2 ;;
        --expect-balance) expect_balance="$2"; shift 2 ;;
        --watch) watch_secs="$2"; shift 2 ;;
        -h | --help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done
if [ -z "$descriptor" ] || [ -z "$server" ] || [ -z "$datadir" ]; then
    usage >&2
    exit 2
fi

datadir=$(realpath "$datadir")
config="$datadir/regtest/config"
log="$datadir/.sparrow/sparrow.log"
tmux_socket="sparrow-runner-$$"
started_ms=$(date +%s%3N)
xvfb_pid=""
sparrow_pid=""

now_ms() { date +%s%3N; }

fail() {
    echo "error: $*" >&2
    screen >&2 || true
    exit 1
}

backoff_reset() { delay_ms=$BACKOFF_MIN_MS; }

backoff_snooze() {
    sleep "$((delay_ms / 1000)).$(printf '%03d' $((delay_ms % 1000)))"
    delay_ms=$((delay_ms * 2 > BACKOFF_MAX_MS ? BACKOFF_MAX_MS : delay_ms * 2))
}

keys() { tmux -L "$tmux_socket" send-keys -t sparrow "$@"; }

screen() { tmux -L "$tmux_socket" capture-pane -p -t sparrow; }

running() { tmux -L "$tmux_socket" has-session -t sparrow 2>/dev/null; }

# Waits for `regex` on the screen.
wait_screen() {
    local regex="$1" timeout_s="$2"
    local deadline=$(($(now_ms) + timeout_s * 1000))
    backoff_reset
    until grep -qE -- "$regex" <<<"$(screen 2>/dev/null)"; do
        running || fail "sparrow exited while waiting for: $regex"
        [ "$(now_ms)" -lt "$deadline" ] || fail "timeout waiting for: $regex"
        backoff_snooze
    done
}

cleanup() {
    if [ -n "$sparrow_pid" ] && kill -0 "$sparrow_pid" 2>/dev/null; then
        kill -9 -- "-$sparrow_pid" 2>/dev/null || true
    fi
    tmux -L "$tmux_socket" kill-server 2>/dev/null || true
    if [ -n "$xvfb_pid" ]; then
        kill "$xvfb_pid" 2>/dev/null || true
    fi
}
trap cleanup EXIT

# The config is merged on every start: Sparrow rewrites it on exit, and the
# proxy port changes per run. verifyTransactions off: no header sync nor
# merkle proofs, as for every client of the main track. includeMempoolOutputs
# on: the Balance label then holds the mempool total, so confirmed is
# Balance minus Mempool.
write_config() {
    mkdir -p "$(dirname "$config")"
    local current="{}"
    [ -f "$config" ] && current=$(cat "$config")
    jq --arg server "tcp://$server" '. + {
        mode: "ONLINE",
        bitcoinUnit: "SATOSHIS",
        serverType: "ELECTRUM_SERVER",
        electrumServer: $server,
        useProxy: false,
        checkNewVersions: false,
        feeRatesSource: "ELECTRUM_SERVER",
        exchangeSource: "NONE",
        connectToBroadcast: false,
        connectToResolve: false,
        usePayNym: false,
        loadRecentWallets: true,
        verifyTransactions: false,
        includeMempoolOutputs: true
    }' <<<"$current" >"$config.tmp"
    mv "$config.tmp" "$config"
}

# JavaFX needs a display even in terminal mode, Xvfb picks a free one.
start_xvfb() {
    local displayfd="$datadir/xvfb.display"
    : >"$displayfd"
    Xvfb -displayfd 3 -screen 0 640x480x24 -nolisten tcp 3>"$displayfd" \
        >>"$datadir/xvfb.log" 2>&1 &
    xvfb_pid=$!
    backoff_reset
    until [ -s "$displayfd" ]; do
        kill -0 "$xvfb_pid" 2>/dev/null || fail "Xvfb exited, see $datadir/xvfb.log"
        backoff_snooze
    done
    display=":$(head -n1 "$displayfd")"
}

# user.home pins the log and the instance lock, which ignore -d; Lanterna
# looks for /bin/stty unless told otherwise.
start_sparrow() {
    local java_options="-Duser.home=$datadir"
    java_options+=" -Dcom.googlecode.lanterna.terminal.UnixTerminal.sttyCommand=$(command -v stty)"
    tmux -L "$tmux_socket" -f /dev/null new-session -d -s sparrow -x 200 -y 50 \
        "DISPLAY=$display JDK_JAVA_OPTIONS='$java_options' exec sparrow-desktop -t -l DEBUG -n regtest -d '$datadir' 2>>'$datadir/stderr.log'"
    sparrow_pid=$(tmux -L "$tmux_socket" display-message -p -t sparrow '#{pane_pid}')
}

create_wallet() {
    keys Down Enter
    wait_screen 'Enter a name for the wallet' "$SCREEN_TIMEOUT_S"
    keys -l "$WALLET"
    keys Tab Enter
    wait_screen 'Watch Only' "$SCREEN_TIMEOUT_S"
    keys Down Enter
    wait_screen 'Output descriptor or xpub' "$SCREEN_TIMEOUT_S"
    keys -l "$descriptor"
    keys Tab Tab Enter
    wait_screen 'Add a password to the wallet' "$SCREEN_TIMEOUT_S"
    echo "account discovery done at $(($(now_ms) - started_ms)) ms" >&2
    keys Tab Enter
}

# Prints "<confirmed> <tx_count>" from the Transactions screen, or nothing
# while the wallet history is loading.
read_state() {
    local text balance mempool txs
    text=$(screen)
    grep -q 'Loading wallet history' <<<"$text" && return 0
    balance=$(grep -m1 -oE 'Balance +-?[0-9,]+ sats' <<<"$text" | grep -oE -- '-?[0-9,]+' | tr -d ,) || true
    mempool=$(grep -m1 -oE 'Mempool +-?[0-9,]+ sats' <<<"$text" | grep -oE -- '-?[0-9,]+' | tr -d ,) || true
    txs=$(grep -m1 -oE 'Transactions +[0-9]+' <<<"$text" | grep -oE '[0-9]+') || true
    if [ -n "$balance" ] && [ -n "$mempool" ] && [ -n "$txs" ]; then
        echo "$((balance - mempool)) $txs"
    fi
}

# Sparrow's own log lines, the pool and JDK debug noise left out.
log_lines() { grep -c ' c\.s\.s\.' "$log" 2>/dev/null || true; }

print_state() {
    local state="$1" at_ms="$2"
    printf '{"balance": %s, "tx_count": %s, "elapsed_ms": %s}\n' \
        "${state% *}" "${state#* }" "$((at_ms - started_ms))"
}

# Waits until the history is loaded, with the expected balance when one is
# given, and nothing has changed for QUIET_MS. Sets `state` and `changed_ms`.
# Exits when stdin closes first: the orchestrator gave up on that balance.
wait_synced() {
    local deadline=$(($(now_ms) + SYNC_TIMEOUT_S * 1000))
    local current lines last_lines=""
    state=""
    changed_ms=$(now_ms)
    backoff_reset
    while :; do
        stdin_closed && exit 0
        running || fail "sparrow exited while syncing"
        [ "$(now_ms)" -lt "$deadline" ] || fail "timeout waiting for the sync, last state: $state"
        current=$(read_state)
        lines=$(log_lines)
        if [ "$current" != "$state" ] || [ "$lines" != "$last_lines" ]; then
            state="$current"
            last_lines="$lines"
            changed_ms=$(now_ms)
            backoff_reset
        elif [ -n "$state" ] \
            && { [ -z "$expect_balance" ] || [ "${state% *}" = "$expect_balance" ]; } \
            && [ $(($(now_ms) - changed_ms)) -ge "$QUIET_MS" ]; then
            return 0
        fi
        backoff_snooze
    done
}

stdin_closed() { read -r -t 0 && ! read -r _; }

# Prints a line on every state change until stdin closes or the watch ends.
watch() {
    local deadline=$(($(now_ms) + watch_secs * 1000))
    local current
    backoff_reset
    while ! stdin_closed && [ "$(now_ms)" -lt "$deadline" ]; do
        running || fail "sparrow exited while watching"
        current=$(read_state)
        if [ -n "$current" ] && [ "$current" != "$state" ]; then
            state="$current"
            print_state "$state" "$(now_ms)"
            backoff_reset
        fi
        backoff_snooze
    done
}

# Back to the main menu and Quit, so the wallet and the config are flushed:
# the JVM ignores SIGTERM.
quit() {
    keys Tab Enter
    wait_screen 'Receive' "$SCREEN_TIMEOUT_S"
    keys Tab Enter
    wait_screen 'Quit' "$SCREEN_TIMEOUT_S"
    keys Down Down Enter
    local deadline=$(($(now_ms) + QUIT_TIMEOUT_S * 1000))
    backoff_reset
    while running; do
        [ "$(now_ms)" -lt "$deadline" ] || fail "sparrow did not quit"
        backoff_snooze
    done
}

mkdir -p "$datadir"
fresh=1
[ -e "$datadir/regtest/wallets/$WALLET.mv.db" ] && fresh=0
write_config
start_xvfb
start_sparrow
wait_screen 'Connected at [0-9]+' "$CONNECT_TIMEOUT_S"
keys Enter
wait_screen 'Create Wallet\.\.\.' "$SCREEN_TIMEOUT_S"
if [ "$fresh" = 1 ]; then
    create_wallet
else
    keys Enter
fi
wait_screen 'Transactions' "$SCREEN_TIMEOUT_S"
keys Enter
wait_screen 'Balance' "$SCREEN_TIMEOUT_S"
wait_synced
print_state "$state" "$changed_ms"
if [ -n "$watch_secs" ]; then
    watch
else
    cat >/dev/null
fi
quit
