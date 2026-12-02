"""Verify sparse updates on adjacent archive blocks and replay branch changes offline."""

import argparse
from dataclasses import asdict
import json
from pathlib import Path
import sys
from time import perf_counter_ns

import latticeroute as lr
from latticeroute.follow import BlockHeader, MarketTracker
from latticeroute.suite import canonical, digest

FIXTURES = Path(__file__).parent / "snapshots"
ARCHIVE = FIXTURES / "ethereum-stream-20240113.json"
STARTS = (19_000_100, 19_000_400)
sys.path.insert(0, str(FIXTURES))
from eth_market import mixed_snapshot
from follow_eth import EthereumSource


def checkpoint(height):
    def read_model(version):
        return json.loads((FIXTURES / f"ethereum-{version}-{height}.json").read_bytes())
    return mixed_snapshot(read_model("v2"), read_model("v3"))


def capture(rpc):
    source = EthereumSource(rpc)
    streams = []
    for start in STARTS:
        head = source.by_number(start)
        before = checkpoint(start)
        if source.snapshot(head) != before:
            raise ValueError(f"archive checkpoint differs at {start}")
        tracker = MarketTracker(source, head, before)
        frames = []
        for height in range(start + 1, start + 5):
            block = source.by_number(height)
            calls = source.calls
            transition = tracker.sync(block)
            incremental = source.calls - calls
            current = tracker.snapshot
            calls = source.calls
            full = source.snapshot(block)
            if full != current:
                raise ValueError(f"log-selected update differs from a full reread at {height}")
            frames.append({
                "header": asdict(block),
                "delta": lr.market_diff(before, current),
                "snapshot_sha256": digest(canonical(full)),
                "updates": transition.updated_pools,
                "incremental_calls": dict(incremental),
                "full_state_calls": dict(source.calls - calls),
            })
            before = current
            print(f"verified {height} with {transition.updated_pools} changed pools", file=sys.stderr, flush=True)
        streams.append({"checkpoint": asdict(head), "frames": frames})
    return {"version": 1, "network": source.network, "provider": source.provider, "streams": streams}


class ArchivedSource:
    def __init__(self, network, checkpoint, frames):
        self.network = network
        self.headers = {checkpoint.hash: checkpoint}
        self.heights = {checkpoint.height: checkpoint.hash}
        self.deltas = {}
        for frame in frames:
            header = BlockHeader(**frame["header"])
            self.headers[header.hash] = header
            self.heights[header.height] = header.hash
            self.deltas[header.hash] = frame["delta"]

    def by_number(self, number):
        return self.headers[self.heights[max(self.heights) if number == "latest" else number]]

    def by_hash(self, block_hash):
        return self.headers[block_hash]

    def delta(self, header, previous):
        return self.deltas[header.hash]


def replay(data):
    if data["version"] != 1:
        raise ValueError("unsupported archive stream version")
    rows = []
    for stream in data["streams"]:
        head = BlockHeader(**stream["checkpoint"])
        source = ArchivedSource(data["network"], head, stream["frames"])
        tracker = MarketTracker(source, head, checkpoint(head.height))
        for frame in stream["frames"]:
            target = BlockHeader(**frame["header"])
            started = perf_counter_ns()
            transition = tracker.sync(target)
            elapsed = perf_counter_ns() - started
            if transition.removed or transition.added != (target,) or transition.updated_pools != frame["updates"]:
                raise ValueError("archived transition differs")
            payload = canonical(tracker.snapshot)
            if digest(payload) != frame["snapshot_sha256"]:
                raise ValueError(f"archived snapshot digest differs at {target.height}")
            rows.append({
                "height": target.height, "sync_ns": elapsed, "updated_pools": transition.updated_pools,
                "delta_bytes": len(canonical(frame["delta"])), "snapshot_bytes": len(payload),
                "incremental_calls": sum(frame["incremental_calls"].values()),
                "full_state_calls": sum(frame["full_state_calls"].values()),
            })
    return rows


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", action="store_true")
    parser.add_argument("--rpc", default="https://eth.drpc.org")
    args = parser.parse_args()
    data = capture(args.rpc) if args.capture else replay(json.loads(ARCHIVE.read_bytes()))
    print(json.dumps(data, indent=2, sort_keys=True))
