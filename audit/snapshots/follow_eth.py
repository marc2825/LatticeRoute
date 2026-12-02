"""Read-only follower for the six Ethereum pools used by the phase 4 fixtures."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict
import json
from pathlib import Path
import re
from subprocess import CalledProcessError
import sys
from threading import Lock
import time

from latticeroute import market_diff
from latticeroute.follow import BlockHeader, CanonicalChanged, MarketTracker

from capture_eth_v2 import PAIRS, RPC, TOKENS, RpcError, capture_pair, read, rpc_source
from capture_eth_v3 import POOLS, capture_balances, capture_state, encode
from eth_market import abi_words, decode_v2_pool, decode_v3_pool

V2 = {pair[1]: pair for pair in PAIRS}
V3 = dict(POOLS)
ADDRESSES = (*sorted(V2), *sorted(V3))
TOKEN_ADDRESSES = [entry[1] for entry in TOKENS]
RPC_FAILURES = (RpcError, CalledProcessError)


def hash32(value):
    if not isinstance(value, str) or not re.fullmatch(r"0x[0-9a-fA-F]{64}", value):
        raise ValueError("invalid Ethereum block hash")
    return value.lower()


def decode_header(raw):
    if not isinstance(raw, dict):
        raise ValueError("Ethereum source did not return the requested header")
    return BlockHeader(int(raw["number"], 16), hash32(raw["hash"]), hash32(raw["parentHash"]))


class EthereumSource:
    network = "ethereum:1"

    def __init__(self, rpc=RPC, *, radius=1, verify_every=0, pool_workers=4):
        if radius < 0 or type(verify_every) is not int or verify_every < 0:
            raise ValueError("tick-word radius and verification interval must be nonnegative")
        if type(pool_workers) is not int or pool_workers < 1:
            raise ValueError("pool_workers must be a positive integer")
        self.provider = rpc_source(rpc)
        self._rpc = rpc
        self._radius = radius
        self._verify_every = verify_every
        self._pool_workers = pool_workers
        self._identified = False
        self._counts = Counter()
        self._lock = Lock()

    @property
    def calls(self):
        with self._lock:
            return self._counts.copy()

    def _read(self, method, params):
        with self._lock:
            if not self._identified:
                self._counts["eth_chainId"] += 1
                if int(read("eth_chainId", [], self._rpc), 16) != 1:
                    raise ValueError("expected Ethereum mainnet")
                self._identified = True
            self._counts[method] += 1
        return read(method, params, self._rpc)

    def by_number(self, number):
        selector = hex(number) if isinstance(number, int) else number
        raw = self._read("eth_getBlockByNumber", [selector, False])
        if raw is None:
            raise CanonicalChanged(f"no canonical block at {number}")
        header = decode_header(raw)
        if isinstance(number, int) and header.height != number:
            raise ValueError("source returned another block height")
        return header

    def by_hash(self, block_hash):
        raw = self._read("eth_getBlockByHash", [hash32(block_hash), False])
        if raw is None:
            raise RpcError(f"source has no block with hash {block_hash}")
        header = decode_header(raw)
        if header.hash != block_hash:
            raise ValueError("source returned another block hash")
        return header

    def snapshot(self, header):
        return self._snapshot(header, None, set(ADDRESSES))

    def delta(self, header, previous):
        if previous["revision"] != f"{self.network}:{header.parent_hash}":
            raise ValueError("snapshot is outside the requested block's parent")
        old = previous["market"]
        if old["token_count"] != len(TOKENS) or len(old["pools"]) != len(ADDRESSES):
            raise ValueError("snapshot has another pool layout")
        try:
            dirty = self._dirty_pools(header)
            current = self._snapshot(header, old["pools"], dirty)
            if self._verify_every and header.height % self._verify_every == 0 and current != self.snapshot(header):
                raise ValueError(f"log-selected state differs from a full reread at {header.height}")
        except RpcError as error:
            if self.by_number(header.height) != header:
                raise CanonicalChanged(f"canonical block changed at height {header.height}") from error
            raise
        return market_diff(previous, current)

    def _dirty_pools(self, header):
        records = self._read("eth_getLogs", [{"blockHash": header.hash, "address": list(ADDRESSES)}])
        if not isinstance(records, list):
            raise ValueError("source logs must be a list")
        dirty = set()
        for record in records:
            address = record["address"].lower()
            if (record.get("removed") or hash32(record["blockHash"]) != header.hash
                or int(record["blockNumber"], 16) != header.height or address not in ADDRESSES):
                raise CanonicalChanged("pool logs disagree with the requested block")
            dirty.add(address)
        return dirty

    def _snapshot(self, header, previous, dirty):
        block = {"blockHash": header.hash, "requireCanonical": True}

        def call(address, selector, *args):
            data = "0x" + selector + "".join(map(encode, args))
            return self._read("eth_call", [{"to": address, "data": data}, block]).lower()

        def pool(item):
            index, address = item
            if address in V2:
                if address in dirty:
                    return decode_v2_pool(capture_pair(call, *V2[address]))
                return previous[index]
            if address in dirty:
                return decode_v3_pool(capture_state(call, address, V3[address], self._radius), TOKEN_ADDRESSES)
            # Direct token transfers can change custody without a log from the pool.
            original = previous[index]
            balances = [hex(abi_words(raw, 1)[0]) for raw in capture_balances(call, address)]
            current = {**original["data"]["state"], "balances": balances}
            return {**original, "data": {**original["data"], "state": current}}

        with ThreadPoolExecutor(max_workers=self._pool_workers) as workers:
            pools = list(workers.map(pool, enumerate(ADDRESSES)))
        return {"revision": f"{self.network}:{header.hash}",
                "market": {"token_count": len(TOKENS), "pools": pools}}


def track(source, start=None, *, end=None, poll=None, history=64, batch=8, state=None, fallback=None,
          record_deltas=False):
    active, standby = source, fallback

    def read_with_fallback(action):
        nonlocal active, standby
        try:
            return action(active)
        except RPC_FAILURES:
            if standby is None:
                raise
            result = action(standby)
            active, standby = standby, active
            return result

    def initialize(provider):
        header = provider.by_number(start)
        snapshot = provider.snapshot(header)
        if provider.by_number(header.height) != header:
            raise CanonicalChanged(f"canonical block changed at height {header.height}")
        return MarketTracker(source, header, snapshot, history=history)

    def advance(provider):
        limit = provider.by_number("latest" if end is None else end)
        head = tracker.head
        if provider is not active and limit.height <= head.height and limit != head:
            raise RpcError("backup source does not confirm the checkpoint or a newer head")
        target = provider.by_number(head.height + batch) if limit.height > head.height + batch else limit
        return tracker.sync(target, source=provider, record_deltas=record_deltas), limit

    if fallback is not None and fallback.network != source.network:
        raise ValueError("backup source is on another network")
    tracker = None
    if state is not None:
        try:
            tracker = MarketTracker.load(source, state)
        except FileNotFoundError:
            pass
    announce_resume = tracker is not None
    if tracker is None:
        if start is None:
            raise ValueError("provide a starting block when there is no checkpoint")
        tracker = read_with_fallback(initialize)
        if state is not None:
            tracker.save(state)
        yield {"type": "checkpoint", "head": asdict(tracker.head), "snapshot": tracker.snapshot}
    if end is not None and end < tracker.head.height:
        raise ValueError("terminal block predates the checkpoint")

    while announce_resume or end is None or tracker.head.height < end:
        try:
            transition, limit = read_with_fallback(advance)
        except (CanonicalChanged, *RPC_FAILURES):
            if poll is None:
                raise
            print("Retrying after an Ethereum RPC failure or canonical head change", file=sys.stderr)
        else:
            if transition.head != transition.previous:
                if state is not None:
                    tracker.save(state)
                record = {"type": "transition", **asdict(transition), "snapshot": tracker.snapshot}
                if not record_deltas:
                    record.pop("deltas")
                yield record
            elif announce_resume:
                yield {"type": "checkpoint", "head": asdict(tracker.head), "snapshot": tracker.snapshot}
            announce_resume = False
            if transition.head.height < limit.height:
                continue
        if poll is not None:
            time.sleep(poll)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("start", type=int, nargs="?")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--to-block", type=int)
    mode.add_argument("--poll", type=float, metavar="SECONDS")
    parser.add_argument("--rpc", default=RPC)
    parser.add_argument("--fallback-rpc")
    parser.add_argument("--state", type=Path, help="load and atomically update this local checkpoint")
    parser.add_argument("--verify-every", type=int, default=0, metavar="BLOCKS")
    parser.add_argument("--record-deltas", action="store_true", help="include a checked forward delta for each adopted block")
    parser.add_argument("--history", type=int, default=64)
    parser.add_argument("--batch", type=int, default=8)
    args = parser.parse_args()
    if ((args.start is None and args.state is None) or (args.start is not None and args.start < 0)
        or args.batch <= 0 or args.history < 0 or args.verify_every < 0
        or (args.to_block is not None and (args.to_block < 0 or (args.start is not None and args.to_block < args.start)))
        or (args.poll is not None and not 0 < args.poll < float("inf"))):
        parser.error("supply a valid block range or poll interval and nonnegative history")
    primary = EthereumSource(args.rpc, verify_every=args.verify_every)
    backup = EthereumSource(args.fallback_rpc, verify_every=args.verify_every) if args.fallback_rpc else None
    for record in track(primary, args.start, end=args.to_block, poll=args.poll,
                        history=args.history, batch=args.batch, state=args.state, fallback=backup,
                        record_deltas=args.record_deltas):
        print(json.dumps(record, separators=(",", ":")), flush=True)
