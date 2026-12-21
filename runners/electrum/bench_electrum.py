"""Bench runner for Electrum (spesmilo): syncs one watch-only wallet in an
`electrum --regtest daemon` and prints its state as JSON lines, following the
runner contract of the orchestrator."""

import argparse
import ast
import base64
import http.client
import json
import os
import subprocess
import sys
import threading
import time
from decimal import Decimal

ELECTRUM = "electrum"
WALLET = "bench"
DIR_NAME = "electrum"
RPC_USER = "bench"
RPC_PASSWORD = "bench"
GAP_LIMIT = 20
SAT_PER_BTC = Decimal(100_000_000)
BACKOFF_START_SECS = 0.005
BACKOFF_MAX_SECS = 0.2
DAEMON_START_TIMEOUT_SECS = 60
DAEMON_STOP_TIMEOUT_SECS = 60


class Backoff:
    """Exponential backoff between polls, reset once something changed."""

    def __init__(self):
        self.delay = BACKOFF_START_SECS

    def snooze(self):
        time.sleep(self.delay)
        self.delay = min(self.delay * 2, BACKOFF_MAX_SECS)

    def reset(self):
        self.delay = BACKOFF_START_SECS


def parse_args():
    parser = argparse.ArgumentParser(
        prog="bench-electrum",
        description="sync an Electrum watch-only wallet and report its state",
    )
    parser.add_argument("--descriptor", required=True, help="the account vpub")
    parser.add_argument("--server", required=True, help="host:port, plaintext")
    parser.add_argument("--datadir", required=True)
    parser.add_argument("--expect-balance", type=int)
    parser.add_argument("--watch", type=int, metavar="SECS")
    return parser.parse_args()


class Electrum:
    def __init__(self, datadir):
        self.dir = os.path.join(datadir, DIR_NAME)
        self.wallet = os.path.join(self.dir, "regtest", "wallets", WALLET)
        self.lockfile = os.path.join(self.dir, "regtest", "daemon")
        # Electrum must never read or write the user's own config.
        self.env = dict(os.environ, HOME=datadir)
        self.daemon = None
        self.rpc_addr = None

    def command(self, *args):
        subprocess.run(
            [ELECTRUM, "--regtest", "-D", self.dir, *args],
            env=self.env,
            check=True,
            stdout=sys.stderr,
        )

    def restore(self, vpub):
        """Creates the watch-only wallet and its config, offline. The change
        gap limit is raised from Electrum's default of 10 to the 20 every
        other client uses, through the wallet's own `gap_limit_for_change`
        key: the `restore` command has no option for it."""
        self.command("--offline", "setconfig", "oneserver", "true")
        self.command("--offline", "setconfig", "auto_connect", "false")
        self.command("--offline", "restore", "-w", self.wallet, vpub)
        with open(self.wallet) as f:
            db = json.load(f)
        db["gap_limit_for_change"] = GAP_LIMIT
        with open(self.wallet, "w") as f:
            json.dump(db, f)

    def start(self, server):
        self.daemon = subprocess.Popen(
            [
                ELECTRUM, "--regtest", "-D", self.dir, "daemon",
                "--server", f"{server}:t", "--oneserver",
                "--rpcsock", "tcp",
                "--rpcuser", RPC_USER, "--rpcpassword", RPC_PASSWORD,
            ],
            env=self.env,
            stdin=subprocess.DEVNULL,
            stdout=sys.stderr,
        )
        self.rpc_addr = self.wait_rpc_addr()
        self.rpc("load_wallet", wallet_path=self.wallet)

    def wait_rpc_addr(self):
        """The daemon writes its RPC address into its lockfile once it
        listens."""
        deadline = time.monotonic() + DAEMON_START_TIMEOUT_SECS
        backoff = Backoff()
        while True:
            if self.daemon.poll() is not None:
                raise RuntimeError(f"the daemon exited with {self.daemon.returncode}")
            try:
                with open(self.lockfile) as f:
                    _, addr, _ = ast.literal_eval(f.read())
                return addr
            except (FileNotFoundError, SyntaxError, ValueError):
                pass
            if time.monotonic() > deadline:
                raise RuntimeError("the daemon did not start its RPC server")
            backoff.snooze()

    def rpc(self, method, **params):
        host, port = self.rpc_addr
        conn = http.client.HTTPConnection(host, port)
        auth = base64.b64encode(f"{RPC_USER}:{RPC_PASSWORD}".encode()).decode()
        body = json.dumps({"jsonrpc": "2.0", "id": 0, "method": method, "params": params})
        conn.request(
            "POST", "/", body,
            {"Authorization": f"Basic {auth}", "Content-Type": "application/json"},
        )
        reply = json.loads(conn.getresponse().read())
        conn.close()
        if reply.get("error"):
            raise RuntimeError(f"{method}: {reply['error']}")
        return reply["result"]

    def state(self):
        """(confirmed balance, tx count) once the wallet is synchronized,
        else None."""
        if not self.rpc("is_synchronized", wallet_path=self.wallet):
            return None
        balance = self.rpc("getbalance", wallet_path=self.wallet)
        history = self.rpc("onchain_history", wallet_path=self.wallet)
        confirmed = int(Decimal(balance["confirmed"]) * SAT_PER_BTC)
        return confirmed, len(history)

    def kill(self):
        if self.daemon is not None and self.daemon.poll() is None:
            self.daemon.kill()
            self.daemon.wait()

    def stop(self):
        self.rpc("stop")
        self.daemon.wait(DAEMON_STOP_TIMEOUT_SECS)
        if self.daemon.returncode != 0:
            raise RuntimeError(f"the daemon exited with {self.daemon.returncode}")


def wait_stdin_closed(closed):
    # Raw reads: a buffered stdin left blocked aborts the interpreter's exit.
    while os.read(sys.stdin.fileno(), 4096):
        pass
    closed.set()


def run(args):
    start = time.monotonic()
    electrum = Electrum(args.datadir)
    if not os.path.exists(electrum.wallet):
        electrum.restore(args.descriptor)
    closed = threading.Event()
    threading.Thread(target=wait_stdin_closed, args=(closed,), daemon=True).start()
    try:
        electrum.start(args.server)
        report_states(electrum, args, start, closed)
        electrum.stop()
    finally:
        electrum.kill()


def report_states(electrum, args, start, closed):
    """Prints the first state matching the expected balance, then every
    change of it under `--watch`, until stdin is closed."""
    watch_end = None
    reported = None
    backoff = Backoff()
    while not closed.is_set():
        if watch_end is not None and time.monotonic() > watch_end:
            break
        state = electrum.state()
        if reported is None:
            report = state is not None and args.expect_balance in (None, state[0])
        else:
            report = state is not None and state != reported
        if not report:
            backoff.snooze()
            continue
        reported = state
        backoff.reset()
        line = {
            "balance": state[0],
            "tx_count": state[1],
            "elapsed_ms": int((time.monotonic() - start) * 1000),
        }
        print(json.dumps(line), flush=True)
        if args.watch is None:
            closed.wait()
        elif watch_end is None:
            watch_end = time.monotonic() + args.watch


def main():
    args = parse_args()
    try:
        run(args)
    except (RuntimeError, OSError, subprocess.CalledProcessError) as e:
        print(f"bench-electrum: {e}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
