"""Pack read-only follower output and reproduce market transitions offline."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import asdict
import gzip
import json
from math import isfinite
from pathlib import Path
from statistics import median
from subprocess import CalledProcessError
from time import monotonic, perf_counter_ns, sleep

import latticeroute as lr
from latticeroute.follow import BlockHeader, MarketTracker
from latticeroute.suite import canonical, digest

from follow_experiment import EthereumSource

ARCHIVE = Path(__file__).parent / "snapshots" / "ethereum-live-20261202.json.gz"


def pack(records, *, network, provider, observed_seconds=None):
    rows = iter(records)
    first = next(rows, None)
    if first is None or first.get("type") != "checkpoint":
        raise ValueError("begin the recording with a full follower checkpoint")
    snapshots = {first["head"]["hash"]: first["snapshot"]}
    frames = []
    for record in rows:
        if record["type"] != "transition":
            raise ValueError("expected a single uninterrupted follower log")
        snapshot = snapshots[record["ancestor"]["hash"]]
        added = record["added"]
        deltas = record.get("deltas")
        if deltas is None:
            if len(added) > 1:
                raise ValueError("multi-block branches require --record-deltas")
            deltas = [lr.market_diff(snapshot, record["snapshot"])] if added else []
        for block, delta in zip(added, deltas, strict=True):
            snapshot = lr.market_apply(snapshot, delta)
            if snapshot["revision"] != f"{network}:{block['hash']}":
                raise ValueError("delta revision disagrees with recorded block")
            snapshots[block["hash"]] = snapshot
        if snapshot != record["snapshot"]:
            raise ValueError("forward diffs did not reproduce the recorded market")
        frames.append({key: record[key] for key in ("previous", "head", "ancestor", "removed", "added", "updated_pools")}
                      | {"deltas": deltas, "snapshot_sha256": digest(canonical(snapshot))})
    data = {"version": 1, "network": network, "provider": provider, "observed_seconds": observed_seconds,
            "checkpoint": first["head"], "snapshot": first["snapshot"], "frames": frames}
    replay(data)  # Verify the recorded branches independently of the full snapshots above.
    return data


class RecordedSource:
    def __init__(self, network, checkpoint):
        self.network = network
        self.target = checkpoint
        self.headers = {checkpoint.hash: checkpoint}
        self.deltas = {}

    def select(self, frame):
        self.target = BlockHeader(**frame["head"])
        self.deltas = {}
        for raw, delta in zip(frame["added"], frame["deltas"], strict=True):
            header = BlockHeader(**raw)
            if self.headers.setdefault(header.hash, header) != header:
                raise ValueError("recording contains conflicting headers for the same block")
            self.deltas[header.hash] = delta

    def by_number(self, number):
        if number not in (self.target.height, "latest"):
            raise ValueError("unexpected canonical height during replay")
        return self.target

    def by_hash(self, block_hash):
        return self.headers[block_hash]

    def delta(self, block, previous):
        return self.deltas[block.hash]


def replay(data):
    if data["version"] != 1:
        raise ValueError("unsupported follower log version")
    checkpoint = BlockHeader(**data["checkpoint"])
    source = RecordedSource(data["network"], checkpoint)
    history = sum(len(frame["added"]) for frame in data["frames"])
    tracker = MarketTracker(source, checkpoint, data["snapshot"], history=history)
    rows = []
    for frame in data["frames"]:
        source.select(frame)
        started = perf_counter_ns()
        result = tracker.sync()
        elapsed = perf_counter_ns() - started
        for field in ("previous", "head", "ancestor", "removed", "added"):
            value = frame[field]
            expected = tuple(BlockHeader(**row) for row in value) if field in ("removed", "added") else BlockHeader(**value)
            if getattr(result, field) != expected:
                raise ValueError(f"recorded transition differs in {field}")
        payload = canonical(tracker.snapshot)
        if result.updated_pools != frame["updated_pools"] or digest(payload) != frame["snapshot_sha256"]:
            raise ValueError("replayed market differs from the capture")
        rows.append({"height": result.head.height, "sync_ns": elapsed, "removed": len(result.removed),
                     "market_bytes": len(payload), "delta_bytes": sum(len(canonical(delta)) for delta in frame["deltas"])})
    stats = {"first_block": checkpoint.height, "last_block": tracker.head.height,
             "transitions": len(rows), "reorganizations": sum(row["removed"] > 0 for row in rows),
             "state_matches": len(rows), "observed_seconds": data["observed_seconds"],
             "median_sync_ns": median([row["sync_ns"] for row in rows]) if rows else None,
             "delta_bytes": sum(row["delta_bytes"] for row in rows),
             "full_snapshot_bytes": sum(row["market_bytes"] for row in rows)}
    return stats, tracker.snapshot


def verify_rpc(data, endpoints):
    first = data["checkpoint"], digest(canonical(data["snapshot"]))
    latest = data["frames"][-1] if data["frames"] else None
    checks = [first, (latest["head"], latest["snapshot_sha256"])] if latest else [first]

    def verify(endpoint):
        source = EthereumSource(endpoint, pool_workers=1)
        rows = []
        for expected, fingerprint in checks:
            start = perf_counter_ns()
            block = source.by_number(expected["height"])
            market = source.snapshot(block)
            elapsed = perf_counter_ns() - start
            if asdict(block) != expected or digest(canonical(market)) != fingerprint:
                raise ValueError(f"{source.provider} disagrees with the recording at {block.height}")
            rows.append({"height": block.height, "snapshot_sha256": fingerprint, "elapsed_ns": elapsed})
        return {"provider": source.provider, "checks": rows}

    with ThreadPoolExecutor(max_workers=len(endpoints)) as workers:
        return list(workers.map(verify, endpoints))


def observe_rpc(endpoints, samples, interval):
    """Compare independently observed heads and headers at the lower height."""
    if len(endpoints) != 2 or samples < 1 or not isfinite(interval) or interval < 0:
        raise ValueError("provide two RPC endpoints, a positive sample count, and a nonnegative interval")
    sources = [EthereumSource(endpoint) for endpoint in endpoints]
    providers = [source.provider for source in sources]
    if len(set(providers)) != len(providers):
        raise ValueError("the two providers must have distinct hostnames")

    def measure(source, height):
        started = perf_counter_ns()
        try:
            header = source.by_number(height)
        except (CalledProcessError, KeyError, TypeError, ValueError) as error:
            return {"error": type(error).__name__, "elapsed_ns": perf_counter_ns() - started}
        return {"header": asdict(header), "elapsed_ns": perf_counter_ns() - started}

    rows = []
    started = monotonic()
    with ThreadPoolExecutor(max_workers=2) as workers:
        for index in range(samples):
            before = monotonic()
            latest = list(workers.map(measure, sources, ["latest", "latest"]))
            row = {"elapsed_ms": round((before - started) * 1000), "latest": latest}
            if all("header" in item for item in latest):
                first, second = (item["header"] for item in latest)
                if first["height"] < second["height"]:
                    comparable = [latest[0], measure(sources[1], first["height"])]
                elif second["height"] < first["height"]:
                    comparable = [measure(sources[0], second["height"]), latest[1]]
                else:
                    comparable = latest
                row["height_difference"] = first["height"] - second["height"]
                row["common_height"] = min(first["height"], second["height"])
                row["common_headers"] = comparable
                row["common_match"] = (comparable[0]["header"] == comparable[1]["header"]
                                       if all("header" in item for item in comparable) else None)
            rows.append(row)
            if index + 1 < samples:
                sleep(max(0, interval - (monotonic() - before)))
    compared = [row for row in rows if "common_match" in row]
    return {
        "providers": providers,
        "interval_seconds": interval,
        "elapsed_seconds": round(monotonic() - started, 3),
        "paired_heads": len(compared),
        "equal_height": sum(row["height_difference"] == 0 for row in compared),
        "common_matches": sum(row["common_match"] is True for row in compared),
        "common_mismatches": sum(row["common_match"] is False for row in compared),
        "rows": rows,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    pack_options = modes.add_parser("pack")
    pack_options.add_argument("input", type=Path)
    pack_options.add_argument("output", type=Path)
    pack_options.add_argument("--provider", required=True)
    pack_options.add_argument("--observed-seconds", type=int)
    replay_options = modes.add_parser("replay")
    replay_options.add_argument("archive", type=Path, nargs="?", default=ARCHIVE)
    rpc_options = modes.add_parser("verify-rpc")
    rpc_options.add_argument("archive", type=Path, nargs="?", default=ARCHIVE)
    rpc_options.add_argument("--rpc", action="append", required=True)
    observe_options = modes.add_parser("observe-rpc")
    observe_options.add_argument("--rpc", action="append", required=True)
    observe_options.add_argument("--samples", type=int, default=24)
    observe_options.add_argument("--interval", type=float, default=20)
    args = parser.parse_args()
    if args.mode == "pack":
        with args.input.open() as handle:
            data = pack(map(json.loads, handle), network="ethereum:1", provider=args.provider,
                        observed_seconds=args.observed_seconds)
        with args.output.open("xb") as handle:
            handle.write(gzip.compress(canonical(data), mtime=0))
    elif args.mode == "observe-rpc":
        print(json.dumps(observe_rpc(args.rpc, args.samples, args.interval), indent=2, sort_keys=True))
    else:
        with gzip.open(args.archive, "rt") as handle:
            data = json.load(handle)
        result = replay(data)[0] if args.mode == "replay" else verify_rpc(data, args.rpc)
        print(json.dumps(result, indent=2, sort_keys=True))
