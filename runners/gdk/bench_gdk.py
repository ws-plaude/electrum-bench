"""Bench runner for Blockstream GDK: syncs a watch-only singlesig session
against an Electrum server and prints its state as JSON lines, following the
runner contract of the orchestrator."""

import argparse
import dataclasses
import json
import os
import sys
import threading
import time

import green_gdk as gdk

NETWORK = "electrum-localtest"
MULTIPATH = "<0;1>"
SYNCED = "synced"
PAGE = 100
GAP_LIMIT = 20
# Queued next to the session notifications to end the run.
STOP = {"event": "stop"}


def parse_args():
    p = argparse.ArgumentParser(
        prog="bench-gdk",
        description="sync a GDK watch-only session and report its state",
    )
    p.add_argument("--descriptor", required=True,
                   help="multipath descriptor, <0;1> for receive and change")
    p.add_argument("--server", required=True, help="host:port")
    p.add_argument("--datadir", required=True)
    p.add_argument("--expect-balance", type=int,
                   help="wait for this confirmed balance before reporting")
    p.add_argument("--watch", type=float,
                   help="keep reporting every state change for this long")
    a = p.parse_args()
    if a.descriptor.count(MULTIPATH) != 1:
        p.error(f"--descriptor must hold one {MULTIPATH}")
    return a


@dataclasses.dataclass(frozen=True)
class State:
    balance: int
    tx_count: int


def read_state(session, subaccount):
    # num_confs 1: the contract's balance is the confirmed one.
    balance = session.get_balance(
        {"subaccount": subaccount, "num_confs": 1}).resolve()["btc"]
    tx_count, first = 0, 0
    while True:
        page = session.get_transactions(
            {"subaccount": subaccount, "first": first, "count": PAGE}
        ).resolve()["transactions"]
        tx_count += len(page)
        if len(page) < PAGE:
            return State(balance, tx_count)
        first += PAGE


def wait_stdin(events):
    sys.stdin.buffer.read()
    events.put(STOP)


def wait_watch(events, secs):
    time.sleep(secs)
    events.put(STOP)


def may_change_state(event):
    kind = event.get("event")
    if kind == "subaccount":
        return event["subaccount"].get("event_type") == SYNCED
    return kind in ("block", "transaction")


def run(a):
    start = time.monotonic()
    os.makedirs(a.datadir, exist_ok=True)
    gdk.init({"datadir": a.datadir, "log_level": "none"})

    session = gdk.Session({
        "name": NETWORK,
        "electrum_url": a.server,
        "electrum_tls": False,
        "use_tor": False,
        # No header chain nor merkle proof, as every client of the main track.
        "spv_enabled": False,
        # GDK default already, set as the gap every client uses.
        "gap_limit": GAP_LIMIT,
    })
    events = session.notifications
    threading.Thread(target=wait_stdin, args=(events,), daemon=True).start()
    descriptors = [a.descriptor.replace(MULTIPATH, keychain)
                   for keychain in ("0", "1")]
    session.login_user({}, {"core_descriptors": descriptors}).resolve()
    # A p2wpkh descriptor pair logs into a single subaccount.
    [subaccount] = session.get_subaccounts(
        {"refresh": False}).resolve()["subaccounts"]
    pointer = subaccount["pointer"]

    synced = False
    reported = None
    while True:
        event = events.get()
        if event is STOP:
            break
        if not may_change_state(event):
            continue
        # Before its first sync the session holds the state read from disk.
        synced = synced or event.get("event") == "subaccount"
        if not synced:
            continue
        current = read_state(session, pointer)
        if reported is None:
            report = (a.expect_balance is None
                      or a.expect_balance == current.balance)
        else:
            report = a.watch is not None and current != reported
        if not report:
            continue
        if reported is None and a.watch is not None:
            threading.Thread(target=wait_watch, args=(events, a.watch),
                             daemon=True).start()
        reported = current
        print(json.dumps({
            "balance": current.balance,
            "tx_count": current.tx_count,
            "elapsed_ms": int((time.monotonic() - start) * 1000),
        }), flush=True)
    session.destroy()


if __name__ == "__main__":
    run(parse_args())
