import json
from pathlib import Path
import sys
import unittest

import latticeroute as lr
from latticeroute.follow import BlockHeader, CanonicalChanged, HistoryUnavailable, MarketTracker

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "audit"))
from follow_experiment import ARCHIVE, replay
from orderbook_experiment import archived_quotes
from synthetic_books import kraken_archive


class BranchSource:
    network = "test"

    def __init__(self):
        self.root = BlockHeader(100, "root", "before")
        self.a1 = BlockHeader(101, "a1", "root")
        self.a2 = BlockHeader(102, "a2", "a1")
        self.b1 = BlockHeader(101, "b1", "root")
        self.b2 = BlockHeader(102, "b2", "b1")
        self.b3 = BlockHeader(103, "b3", "b2")
        headers = [self.root, self.a1, self.a2, self.b1, self.b2, self.b3]
        self.headers = {header.hash: header for header in headers}
        self.states = {header.hash: self.state(header.hash, price) for header, price in zip(headers, [10, 9, 8, 12, 13, 14])}
        self.canonical = [self.root, self.a1, self.a2]
        self.invalid = None
        self.change_head_during_update = False

    @staticmethod
    def state(block_hash, price):
        return {"revision": f"test:{block_hash}", "market": {"token_count": 2, "pools": [
            {"kind": "order_book", "data": {"tokens": [0, 1], "balances": ["0x64", "0x900"],
             "book": {"base_lot": "0x1", "fee_bps": 0, "bids": [{"price": hex(price), "lots": "0x64"}],
                      "asks": [{"price": "0x20", "lots": "0x64"}]}}},
        ]}}

    def switch(self):
        self.canonical = [self.root, self.b1, self.b2, self.b3]

    def by_hash(self, block_hash):
        return self.headers[block_hash]

    def by_number(self, number):
        if number == "latest":
            return self.canonical[-1]
        return self.canonical[number - self.root.height]

    def delta(self, header, previous):
        delta = lr.market_diff(self.states[header.parent_hash], self.states[header.hash])
        if header.hash == self.invalid:
            delta["updates"][0]["change"]["balances"][1] = "0x0"
        if self.change_head_during_update:
            self.switch()
        return delta


ORDER = {
    "objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"exact": "0x5"}},
    "limits": {"max_routes": 1, "max_pools": 1, "max_hops_per_route": 1},
}


class FollowTests(unittest.TestCase):
    def setUp(self):
        self.source = BranchSource()

    def tracker(self, **options):
        return MarketTracker(self.source, self.source.root, self.source.states["root"], **options)

    def test_detects_a_new_parent_chain_and_reprices_the_book(self):
        tracker = self.tracker()
        first = tracker.sync()
        self.assertEqual(first.added, (self.source.a1, self.source.a2))
        self.assertEqual(tracker.solve(ORDER)["best"]["evaluation"]["gross"]["score"], {"output": "0x28"})
        self.source.switch()
        result = tracker.sync()
        self.assertEqual(result.ancestor, self.source.root)
        self.assertEqual(result.removed, (self.source.a2, self.source.a1))
        self.assertEqual(result.added, (self.source.b1, self.source.b2, self.source.b3))
        self.assertEqual(tracker.snapshot, self.source.states["b3"])
        run = tracker.solve(ORDER)
        self.assertTrue(run["stats"]["warm_feasible"])
        self.assertEqual(run["best"]["evaluation"]["gross"]["score"], {"output": "0x46"})
        self.assertEqual(tracker.sync().updated_pools, 0)

    def test_invalid_second_delta_leaves_snapshot_history_and_solver_unmodified(self):
        tracker = self.tracker()
        tracker.sync()
        old = tracker.snapshot
        before = tracker.solve(ORDER)["best"]["evaluation"]
        self.source.switch()
        self.source.invalid = "b2"
        with self.assertRaisesRegex(ValueError, "funded balance"):
            tracker.sync()
        self.assertEqual(tracker.snapshot, old)
        self.assertEqual(tracker.head, self.source.a2)
        self.assertEqual(tracker.solve(ORDER)["best"]["evaluation"], before)
        self.source.invalid = None
        self.assertEqual(tracker.sync().removed, (self.source.a2, self.source.a1))

    def test_rechecks_canonical_target_before_commit(self):
        tracker = self.tracker()
        self.source.change_head_during_update = True
        with self.assertRaises(CanonicalChanged):
            tracker.sync(self.source.a2)
        self.assertEqual(tracker.head, self.source.root)
        self.assertEqual(tracker.snapshot, self.source.states["root"])
        self.assertEqual(tracker.sync().head, self.source.b3)

    def test_reorg_beyond_journal_leaves_checkpoint_usable(self):
        tracker = self.tracker(history=1)
        tracker.sync()
        self.source.switch()
        with self.assertRaises(HistoryUnavailable):
            tracker.sync()
        self.assertEqual(tracker.head, self.source.a2)
        self.assertEqual(tracker.snapshot, self.source.states["a2"])

    def test_follows_a_temporarily_shorter_canonical_branch(self):
        with self.assertRaises(ValueError):
            self.tracker(history=1.5)
        tracker = self.tracker()
        tracker.sync()
        self.source.canonical = [self.source.root, self.source.b1]
        transition = tracker.sync()
        self.assertEqual(transition.removed, (self.source.a2, self.source.a1))
        self.assertEqual(transition.added, (self.source.b1,))
        self.assertEqual(tracker.snapshot, self.source.states["b1"])

    def test_archived_sparse_updates_reproduce_all_full_reads(self):
        data = json.loads(ARCHIVE.read_bytes())
        rows = replay(data)
        self.assertEqual(len(rows), 8)
        self.assertTrue(any(row["updated_pools"] == 0 for row in rows))
        self.assertEqual([row["height"] for row in rows], list(range(19000101, 19000105)) + list(range(19000401, 19000405)))
        self.assertTrue(all(row["delta_bytes"] < row["snapshot_bytes"] for row in rows))

    def test_synthetic_depth_fills_and_replacement(self):
        _, quotes, stats = archived_quotes(kraken_archive())
        self.assertEqual(len(quotes), 16)
        self.assertEqual(stats["side_replacements"], 2)
        self.assertEqual(stats["level_edits"], 0)
