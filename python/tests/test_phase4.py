from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import latticeroute

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "audit"))
from market_experiment import instance, load_markets, verify_quotes
from snapshots.eth_market import mixed_snapshot


class MarketTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.datasets = load_markets()

    def test_matches_deployed_quoter_and_crosses_initialized_ticks(self):
        rows = verify_quotes(latticeroute.judge, self.datasets)
        self.assertEqual(len(rows), 32)
        self.assertTrue(any(row["latticeroute_ticks_crossed"] >= 5 for row in rows))

    def test_rejects_inconsistent_header_and_incomplete_tick_capture(self):
        v2, v3, _ = self.datasets[0]
        missing = deepcopy(v3)
        missing["pools"][0]["tick_words"][1]["bitmap"] = "0x" + "0" * 64
        with self.assertRaisesRegex(ValueError, "TickLens"):
            mixed_snapshot(v2, missing)
        different_block = dict(v3, hash="0x" + "0" * 64)
        with self.assertRaisesRegex(ValueError, "snapshot headers"):
            mixed_snapshot(v2, different_block)

    def test_external_solver_can_submit_constant_product_route_in_mixed_market(self):
        market = self.datasets[0][2]["market"]
        problem = instance(market, 1, 2, 100 * 10**6)
        script = Path(__file__).resolve().parents[2] / "examples" / "solvers" / "direct.py"
        raw = subprocess.check_output([sys.executable, script], input=json.dumps(problem).encode())
        candidate = json.loads(raw)
        pool = candidate["proposal"]["plan"]["data"]["routes"][0]["swaps"][0]["pool"]
        self.assertEqual(market["pools"][pool]["kind"], "constant_product")
        self.assertEqual(latticeroute.judge(problem, candidate)["status"], "verified")

    def test_snapshot_delta_reapplies_offline_and_rejects_stale_base(self):
        before, after = [item[2] for item in self.datasets]
        delta = latticeroute.market_diff(before, after)
        self.assertEqual(latticeroute.market_apply(before, delta), after)
        with self.assertRaisesRegex(ValueError, "does not match current revision"):
            latticeroute.market_apply(after, delta)
        executable = os.environ.get("LATTICEROUTE_TEST_CLI")
        if executable:
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                base_path, after_path = root / "before.json", root / "after.json"
                base_path.write_text(json.dumps(before))
                after_path.write_text(json.dumps(after))
                raw = subprocess.check_output([executable, "market-diff", base_path, after_path])
                self.assertEqual(json.loads(raw), delta)
                patched = subprocess.check_output([executable, "market-apply", base_path, "-"], input=raw)
                self.assertEqual(json.loads(patched), after)
