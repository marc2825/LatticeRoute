"""Replay an observed Ethereum fork with archived canonical states and a modeled orphan state."""

import argparse
from copy import deepcopy
from dataclasses import asdict
import gzip
import json
from pathlib import Path
from statistics import median
from subprocess import check_output
from tempfile import TemporaryDirectory
from time import perf_counter_ns

import latticeroute as lr
from latticeroute.follow import BlockHeader, MarketTracker

from follow_experiment import FIXTURES
from follow_eth import EthereumSource, RpcError
from capture_eth_v2 import RPC

FORKY_URL = "https://forky.mainnet.ethpandaops.io/api/v1/frames/0ac1047c-f394-4c12-bcf3-dd1077bfff78"
ARCHIVE = FIXTURES / "ethereum-fork-25261942.json.gz"


def capture(rpc):
    raw = check_output(["curl", "--fail", "--silent", "--show-error", "--proto", "=https",
                        "--max-time", "20", FORKY_URL])
    frame = json.loads(raw)["data"]["frame"]
    metadata = frame["metadata"]
    labels = dict(label.split("=", 1) for label in metadata["labels"])
    nodes = {node["block_root"]: node for node in frame["data"]["fork_choice_nodes"]}
    discarded = nodes[labels["xatu_reorg_event_old_head_block"]]
    base = nodes[discarded["parent_root"]]
    source = EthereumSource(rpc)
    ancestor = source.by_hash(base["execution_block_hash"])
    head = source.by_number(ancestor.height + 1)
    adopted, = (node for node in nodes.values() if node["execution_block_hash"] == head.hash)
    if head.parent_hash != ancestor.hash or adopted["parent_root"] != base["block_root"]:
        raise ValueError("canonical execution header does not confirm a sibling fork")
    orphan = BlockHeader(head.height, discarded["execution_block_hash"], ancestor.hash)
    try:
        found = source.by_hash(orphan.hash)
    except RpcError:
        orphan_header_available = False
    else:
        if found != orphan:
            raise ValueError("orphan execution header differs from the observed sibling")
        orphan_header_available = True
    return {
        "version": 1, "network": source.network, "forky": FORKY_URL, "rpc": source.provider,
        "observation": {"metadata": metadata, "nodes": [base, discarded, adopted]},
        "orphan_rpc_header_available": orphan_header_available,
        "headers": {"ancestor": asdict(ancestor), "orphan": asdict(orphan), "head": asdict(head)},
        "ancestor_market": source.snapshot(ancestor), "canonical_market": source.snapshot(head),
    }


class BranchReplay:
    def __init__(self, data):
        self.network = data["network"]
        self.ancestor = BlockHeader(**data["headers"]["ancestor"])
        self.orphan = BlockHeader(**data["headers"]["orphan"])
        self.adopted = BlockHeader(**data["headers"]["head"])
        self.head = self.orphan
        self.ancestor_market = data["ancestor_market"]
        self.adopted_market = data["canonical_market"]
        self.orphan_scenario = deepcopy(self.ancestor_market)
        self.orphan_scenario["revision"] = f"{self.network}:{self.orphan.hash}"
        # Perturb one reserve for an executable rollback test. The orphan market was unavailable.
        reserve = self.orphan_scenario["market"]["pools"][0]["data"]["reserves"]
        reserve[0] = hex(int(reserve[0], 16) * 2)

    def by_number(self, number):
        if number == "latest" or number == self.head.height:
            return self.head
        if number == self.ancestor.height:
            return self.ancestor
        raise ValueError("height is outside the observed fork")

    def by_hash(self, block_hash):
        return {header.hash: header for header in (self.ancestor, self.orphan, self.adopted)}[block_hash]

    def delta(self, header, previous):
        if previous != self.ancestor_market:
            raise ValueError("inverse replay did not restore the archived ancestor market")
        target = self.orphan_scenario if header == self.orphan else self.adopted_market
        return lr.market_diff(previous, target)


def replay(data, *, repetitions=12):
    if data["version"] != 1 or repetitions <= 0:
        raise ValueError("unsupported fork archive or repetition count")
    source = BranchReplay(data)
    nodes = data["observation"]["nodes"]
    if ([node["execution_block_hash"] for node in nodes] != [h.hash for h in (source.ancestor, source.orphan, source.adopted)]
        or any(node["parent_root"] != nodes[0]["block_root"] for node in nodes[1:])
        or source.orphan.height != source.adopted.height):
        raise ValueError("recorded fork nodes disagree with the execution headers")
    loads, reversions = [], []
    with TemporaryDirectory() as temp:
        path = Path(temp) / "checkpoint.json"
        tracker = MarketTracker(source, source.ancestor, source.ancestor_market)
        tracker.sync()
        tracker.save(path)
        source.head = source.adopted
        for _ in range(repetitions):
            start = perf_counter_ns()
            restored = MarketTracker.load(source, path)
            loaded = perf_counter_ns()
            result = restored.sync()
            reverted = perf_counter_ns()
            if (result.removed, result.added) != ((source.orphan,), (source.adopted,)) or restored.snapshot != source.adopted_market:
                raise ValueError("restored fork did not converge to the archived canonical state")
            loads.append(loaded - start)
            reversions.append(reverted - loaded)
    return {"execution_height": source.adopted.height, "discarded_blocks": 1, "adopted_blocks": 1,
            "modeled_orphan_market": True, "canonical_state_matched": True, "repetitions": repetitions,
            "median_load_ns": median(loads), "median_offline_fork_sync_ns": median(reversions)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", action="store_true")
    parser.add_argument("--rpc", default=RPC)
    args = parser.parse_args()
    if args.capture:
        result = capture(args.rpc)
    else:
        with gzip.open(ARCHIVE, "rt", encoding="utf-8") as file:
            result = replay(json.load(file))
    print(json.dumps(result, indent=2, sort_keys=True))
