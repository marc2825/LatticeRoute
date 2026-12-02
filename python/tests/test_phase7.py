from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from latticeroute.depth import DepthGap, DepthUnavailable
from latticeroute.follow import BlockHeader, HistoryUnavailable, MarketTracker

from capture_eth_v2 import read
from test_phase6 import BranchSource, ORDER
from follow_experiment import checkpoint
from follow_eth import EthereumSource, RpcError, track
from okx_depth import open_feed
from stream_experiment import FORK_ARCHIVE, load_archive, replay_book, replay_fork
from synthetic_books import okx_archives


class CheckpointTests(unittest.TestCase):
    def test_file_restores_a_trimmed_and_validated_history(self):
        source = BranchSource()
        tracker = MarketTracker(source, source.root, source.states["root"], history=1)
        tracker.sync()
        with TemporaryDirectory() as directory:
            path = Path(directory) / "state.json"
            tracker.save(path)
            source.switch()
            restored = MarketTracker.load(source, path)
            self.assertEqual(restored.snapshot, source.states["a2"])
            with self.assertRaises(HistoryUnavailable):
                restored.sync()
            self.assertEqual(restored.solve(ORDER)["best"]["evaluation"]["gross"]["score"], {"output": "0x28"})

    def test_replace_failure_preserves_the_previous_checkpoint(self):
        source = BranchSource()
        tracker = MarketTracker(source, source.root, source.states["root"])
        with TemporaryDirectory() as directory:
            path = Path(directory) / "state.json"
            tracker.save(path)
            tracker.sync()
            with patch("latticeroute.follow.os.replace", side_effect=OSError("temporary failure")):
                with self.assertRaises(OSError):
                    tracker.save(path)
            self.assertEqual(MarketTracker.load(source, path).head, source.root)
            self.assertEqual(list(path.parent.iterdir()), [path])
            tracker.save(path)
            self.assertEqual(MarketTracker.load(source, path).head, source.a2)

    def test_rejects_wrong_network_checksum_and_invalid_inverse(self):
        source = BranchSource()
        tracker = MarketTracker(source, source.root, source.states["root"])
        tracker.sync()
        with TemporaryDirectory() as directory:
            path = Path(directory) / "state.json"
            tracker.save(path)
            other = BranchSource()
            other.network = "another"
            with self.assertRaisesRegex(ValueError, "different networks"):
                MarketTracker.load(other, path)
            with self.assertRaisesRegex(ValueError, "another network"):
                tracker.sync(source=other)
            saved = json.loads(path.read_bytes())
            state = saved["state"]
            state["entries"][-1]["undo"]["updates"][0]["change"]["balances"][1] = "0x0"
            path.write_text(json.dumps(saved))
            with self.assertRaisesRegex(ValueError, "checksum"):
                MarketTracker.load(source, path)
            payload = json.dumps(state, sort_keys=True, separators=(",", ":")).encode()
            saved["sha256"] = sha256(payload).hexdigest()
            path.write_text(json.dumps(saved))
            with self.assertRaisesRegex(ValueError, "funded balance"):
                MarketTracker.load(source, path)

    def test_reopens_and_recovers_an_observed_fork_with_a_modeled_orphan(self):
        summary = replay_fork(load_archive(FORK_ARCHIVE), repetitions=1)
        self.assertEqual(summary["execution_height"], 25_261_942)
        self.assertTrue(summary["canonical_state_matched"])
        self.assertTrue(summary["modeled_orphan_market"])


class EthereumFollowTests(unittest.TestCase):
    def test_rpc_errors_report_status_without_url_path_or_response_body(self):
        url = "https://example.invalid/local-endpoint"
        failed = CompletedProcess(["curl", url], 22, b"", b"returned error: 429 local-endpoint")
        replied = CompletedProcess(
            ["curl", url], 0, b'{"id":1,"error":{"message":"local-endpoint"}}', b"",
        )
        for response, expected in ((failed, "HTTP 429"), (replied, "no RPC result")):
            with self.subTest(expected=expected), patch("capture_eth_v2.subprocess.run", return_value=response):
                with self.assertRaisesRegex(RpcError, expected) as caught:
                    read("eth_chainId", [], url)
                self.assertIn("https://example.invalid", str(caught.exception))
                self.assertNotIn("local-endpoint", str(caught.exception))

    def test_fallback_retries_the_whole_staged_branch_then_persists_it(self):
        primary, fallback = BranchSource(), BranchSource()
        primary.snapshot = lambda header: primary.states[header.hash]
        primary_attempts, fallback_attempts = [], []
        first_delta, second_delta = primary.delta, fallback.delta

        def primary_delta(header, previous):
            primary_attempts.append(header)
            if header == primary.a2:
                raise RpcError("RPC rate limited")
            return first_delta(header, previous)

        def fallback_delta(header, previous):
            fallback_attempts.append(header)
            return second_delta(header, previous)

        primary.delta, fallback.delta = primary_delta, fallback_delta
        with TemporaryDirectory() as directory:
            state = Path(directory) / "state.json"
            records = list(track(primary, 100, end=102, state=state, fallback=fallback))
            self.assertEqual(primary_attempts, [primary.a1, primary.a2])
            self.assertEqual(fallback_attempts, [fallback.a1, fallback.a2])
            self.assertEqual([entry["type"] for entry in records], ["checkpoint", "transition"])
            self.assertEqual(records[-1]["snapshot"], fallback.states["a2"])
            fallback.switch()
            resumed, = list(track(fallback, end=103, state=state))
            self.assertEqual([block["hash"] for block in resumed["removed"]], ["a2", "a1"])
            self.assertEqual(resumed["snapshot"], fallback.states["b3"])
            self.assertEqual(MarketTracker.load(fallback, state).head, fallback.b3)

    def test_lagging_fallback_leaves_the_checkpoint_in_place(self):
        primary, fallback = BranchSource(), BranchSource()
        tracker = MarketTracker(primary, primary.root, primary.states["root"])
        tracker.sync()
        fallback.canonical = [fallback.root, fallback.a1]
        with TemporaryDirectory() as directory:
            state = Path(directory) / "state.json"
            tracker.save(state)
            saved = state.read_bytes()
            with patch.object(primary, "by_number", side_effect=RpcError("unavailable")):
                with self.assertRaisesRegex(RpcError, "newer head"):
                    next(track(primary, state=state, fallback=fallback))
            self.assertEqual(state.read_bytes(), saved)

    def test_full_read_detects_a_dropped_pool_event(self):
        old = checkpoint(19_000_100)
        header = BlockHeader(19_000_101, "child", old["revision"].split(":")[-1])
        after = {**old, "revision": "ethereum:1:child"}
        full_read = deepcopy(after)
        full_read["market"]["pools"][0]["data"]["reserves"][0] = "0x64"
        source = EthereumSource(verify_every=1)
        with (patch.object(source, "_dirty_pools", return_value=set()),
              patch.object(source, "_snapshot", side_effect=[after, full_read])):
            with self.assertRaisesRegex(ValueError, "differs from a full reread"):
                source.delta(header, old)


class DepthFeedTests(unittest.TestCase):
    def test_heartbeat_gap_sequence_reset_and_crossed_levels(self):
        feed = open_feed("ETH-USDT")
        feed.replace(10, [(10, 10)], [(12, 10)])
        before = feed.snapshot
        self.assertIsNone(feed.update(10, 10, [], []))
        self.assertEqual(feed.snapshot, before)
        with self.assertRaises(DepthGap):
            feed.update(10, 5, [], [])
        with self.assertRaises(DepthUnavailable):
            feed.solve(ORDER)
        feed.replace(5, [(10, 10)], [(12, 10)])
        delta = feed.update(5, 8, [(10, 0), (11, 6)], [])
        self.assertEqual(delta["updates"][0]["pool"], 0)
        self.assertEqual(feed.solve(ORDER)["best"]["evaluation"]["gross"]["score"], {"output": "0x2c"})
        with self.assertRaisesRegex(ValueError, "uncrossed"):
            feed.update(8, 9, [(12, 1)], [])
        with self.assertRaises(DepthUnavailable):
            feed.snapshot

    def test_two_synthetic_feeds_reconstruct_an_independent_book_and_recover_a_gap(self):
        for book in okx_archives()["captures"]:
            row, _ = replay_book(book)
            self.assertEqual(row["matching_sequences"], 7)
            self.assertEqual(row["rational_quotes_matched"], 6)
            self.assertTrue(row["gap_rejected"])
