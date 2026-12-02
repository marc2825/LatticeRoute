from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

import latticeroute as lr
from latticeroute.depth import DepthUnavailable
from latticeroute.follow import MarketTracker

from test_phase6 import BranchSource, ORDER
from follow_okx import BookGroup, records, replay
from phase9_experiment import instance, prediction_cases, verify_deadline_result
from prediction_books import load, normalize
from prediction_experiment import solve_reference
from search_experiment import net, ns


class CompleteSetTests(unittest.TestCase):
    def test_normalized_and_constructed_synthetic_books_match_independent_lot_enumeration(self):
        for label, case in prediction_cases():
            with self.subTest(case=label):
                expected, _ = solve_reference(case)
                proposal = lr.solve(case, "prediction-complete-set")
                verdict = lr.judge(case, proposal)
                self.assertEqual(verdict["status"], "verified")
                self.assertEqual(net(verdict["score"]), expected)

    def test_prediction_pair_rejects_stale_or_unsynchronized_books(self):
        archive = load()
        cases = list(normalize(archive))
        self.assertEqual(len(cases), 4)
        self.assertTrue(all(row["skew_ms"] == 0 and row["base_lot"] == 5_000_000 for row in cases))
        with self.assertRaisesRegex(ValueError, "timestamps outside"):
            list(normalize(archive, max_age_ms=10_000))
        archive["books"][0]["timestamp"] = str(int(archive["books"][0]["timestamp"]) - 1500)
        with self.assertRaisesRegex(ValueError, "timestamps outside"):
            list(normalize(archive))


class DeadlineTests(unittest.TestCase):
    def test_tracker_returns_no_late_candidate_and_keeps_verified_incumbents(self):
        source = BranchSource()
        before = source.states["root"]
        tracker = MarketTracker(source, source.root, before)
        run = tracker.solve_for(ORDER, time_limit_ms=0)
        self.assertEqual(run["status"], "time_limit")
        self.assertIsNone(run["best"])
        ordinary = tracker.solve(ORDER)["best"]
        run = tracker.solve_for(ORDER, time_limit_ms=0)
        result = verify_deadline_result(instance(before, ORDER), run)
        self.assertEqual(result, net(ordinary["evaluation"]["net"]))
        self.assertTrue(run["stats"]["incumbent_reused"])
        self.assertEqual(run["verify"], {"secs": 0, "nanos": 0})
        tracker.sync()
        self.assertIsNone(tracker.solve_for(ORDER, time_limit_ms=0)["best"])

    @unittest.skipUnless(os.environ.get("LATTICEROUTE_TEST_CLI"), "build the Rust CLI to test its deadline option")
    def test_cli_deadline_emits_only_a_verified_proposal_or_no_candidate(self):
        case = instance(BranchSource().states["root"], ORDER)
        with TemporaryDirectory() as directory:
            path = Path(directory) / "case.json"
            path.write_text(json.dumps(case))
            command = [os.environ["LATTICEROUTE_TEST_CLI"], "solve", "--solver", "market-search", "--input", str(path)]
            expired = subprocess.run([*command, "--time-limit-ms", "0", "--timings"],
                                     capture_output=True, check=True)
            none = json.loads(expired.stdout)
            self.assertEqual(none["proposal"]["status"], "no_candidate")
            expired_timing = json.loads(expired.stderr)
            self.assertEqual(expired_timing["status"], "time_limit")
            self.assertEqual(expired_timing["quote_requests"], 0)
            timed = subprocess.run([*command, "--time-limit-ms", "2000", "--timings"],
                                   capture_output=True, check=True)
            proposal = json.loads(timed.stdout)
            self.assertEqual(lr.judge(case, proposal)["status"], "verified")
            profile = json.loads(timed.stderr)
            components = ("input_read", "input_parse", "setup", "search_and_build", "verify", "output_write")
            self.assertGreaterEqual(ns(profile["total"]), sum(ns(profile[key]) for key in components))


class ReconnectTests(unittest.TestCase):
    def test_reconnect_requires_two_fresh_books_and_detects_clock_offset(self):
        log = records()
        strict = replay(log)
        tolerant = replay(log, max_future_ms=1500)
        self.assertEqual(tolerant["connections"], 2)
        self.assertEqual(tolerant["aligned_generations"], 2)
        self.assertGreater(tolerant["outcomes"]["aligned"], strict["outcomes"]["aligned"])
        self.assertGreater(strict["outcomes"]["book timestamps are outside the freshness window"], 0)
        self.assertGreater(tolerant["outcomes"]["book timestamps are too far apart"], 0)
        self.assertIsNotNone(tolerant["forced_disconnect_to_aligned_ms"])

    def test_old_connection_and_stale_market_cannot_be_combined(self):
        group = BookGroup(max_future_ms=1500)
        log = records()[1:]
        previous = next(event for event in log if event["type"] == "book" and event["generation"] == 1)
        for record in log:
            group.apply(record)
            if record["type"] == "connect" and record["generation"] == 2:
                with self.assertRaisesRegex(ValueError, "inactive connection"):
                    group.apply(previous)
                with self.assertRaises(DepthUnavailable):
                    group.snapshot(now_ms=record["received_ms"])
                with self.assertRaises(DepthUnavailable):
                    group.feeds["ETH-USDT"].solve_for(ORDER, time_limit_ms=0)
            if record["generation"] == 2 and len(group.timestamps) == 2:
                snapshot = group.snapshot(now_ms=record["received_ms"])
                self.assertEqual([pool["data"]["tokens"] for pool in snapshot["market"]["pools"]], [[0, 2], [1, 2]])
                with self.assertRaises(DepthUnavailable):
                    group.snapshot(now_ms=record["received_ms"] + 5000)
                broken = deepcopy(record)
                del broken["frame"]["arg"]
                with self.assertRaises(KeyError):
                    group.apply(broken)
                with self.assertRaises(DepthUnavailable):
                    group.snapshot(now_ms=record["received_ms"])
                return
        self.fail("the recorder never obtained both resubscribed snapshots")
