from copy import deepcopy
from dataclasses import asdict
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

import latticeroute as lr
from latticeroute.follow import MarketTracker

from test_phase6 import BranchSource
from live_replay import ARCHIVE, pack, replay
from orderbook_experiment import scale_cases
from phase8_experiment import compare_budgets
from prediction_experiment import cases, solve_reference
from search_experiment import net
from stream_experiment import book_update, load_archive


class PredictionTests(unittest.TestCase):
    def test_reference_quantities_and_redemptions_pass_the_common_judge(self):
        for name, case in cases():
            with self.subTest(case=name):
                expected, submission = solve_reference(case)
                judgment = lr.judge(case, submission)
                self.assertEqual(judgment["status"], "verified")
                self.assertEqual(judgment["evaluation"]["kind"], "prediction")
                self.assertEqual(net(judgment["score"]), expected)
                self.assertLessEqual(expected, net(lr.upper_bound(case)))

    def test_invalid_ordering_cannot_report_a_score(self):
        _, case = next(cases())
        _, plan = solve_reference(case)
        steps = plan["proposal"]["plan"]["data"]["steps"]
        self.assertEqual(steps[-1]["kind"], "merge")
        steps.insert(0, steps.pop())
        verdict = lr.judge(case, plan)
        self.assertEqual(verdict["status"], "rejected")
        self.assertNotIn("score", verdict)

    @unittest.skipUnless(os.environ.get("LATTICEROUTE_TEST_CLI"), "build the Rust CLI to test CLI parity")
    def test_prediction_cli_judge_matches_the_python_wheel(self):
        _, case = next(cases())
        _, submission = solve_reference(case)
        binary = os.environ["LATTICEROUTE_TEST_CLI"]
        with TemporaryDirectory() as directory:
            path = Path(directory) / "prediction.json"
            path.write_text(json.dumps(case))
            checked = subprocess.check_output([binary, "judge", str(path), "-"], input=json.dumps(submission).encode())
            self.assertEqual(json.loads(checked), lr.judge(case, submission))
            bound = subprocess.check_output([binary, "bound", str(path)])
            self.assertEqual(json.loads(bound), lr.upper_bound(case))


class RoutingBudgetTests(unittest.TestCase):
    def test_phase7_regression_keeps_its_smaller_budget_candidate(self):
        for name, case in scale_cases():
            _, snapshot, request = book_update(case)
            row = compare_budgets(name, snapshot, request)
            with self.subTest(case=name):
                self.assertGreater(row["first"]["score"], row["cold"]["score"])
                self.assertGreaterEqual(row["refined"]["score"], row["first"]["score"])
                self.assertLessEqual(row["first"]["quote_requests"] + row["refined"]["quote_requests"], 12_000)


class LiveRecordingTests(unittest.TestCase):
    def test_can_replay_a_multi_block_fork_using_recorded_forward_deltas(self):
        source = BranchSource()
        tracker = MarketTracker(source, source.root, source.states["root"])
        records = [{"type": "checkpoint", "head": asdict(tracker.head), "snapshot": tracker.snapshot}]
        transition = tracker.sync(record_deltas=True)
        records.append({"type": "transition", **asdict(transition), "snapshot": tracker.snapshot})
        source.switch()
        transition = tracker.sync(record_deltas=True)
        self.assertEqual(len(transition.deltas), 3)
        records.append({"type": "transition", **asdict(transition), "snapshot": tracker.snapshot})
        data = pack(records, network=source.network, provider="controlled")
        stats, final = replay(data)
        self.assertEqual(stats["reorganizations"], 1)
        self.assertEqual(final, source.states["b3"])
        incomplete = deepcopy(records)
        del incomplete[2]["deltas"]
        with self.assertRaisesRegex(ValueError, "multi-block branches"):
            pack(incomplete, network=source.network, provider="controlled")

    def test_archived_live_recording_matches_all_canonical_snapshots(self):
        result, snapshot = replay(load_archive(ARCHIVE))
        self.assertEqual(result["state_matches"], 36)
        self.assertEqual(result["reorganizations"], 0)
        self.assertEqual(snapshot["revision"].split(":")[0], "ethereum")
