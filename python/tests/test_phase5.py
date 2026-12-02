import json
from pathlib import Path
import sys
import unittest

import latticeroute as lr

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "audit"))
from market_experiment import instance, load_markets


class SearchTests(unittest.TestCase):
    def test_session_uses_current_snapshot_and_returns_a_rollback_delta(self):
        before, after = [entry[2] for entry in load_markets()]
        target = instance(after["market"], 1, 2, 250_000 * 10**6)
        order = target["problem"]["data"]
        order["limits"]["max_routes"] = 2
        order["limits"]["max_pools"] = 4
        request = {key: value for key, value in order.items() if key != "market"}
        search = lr.MarketSearch(before)
        self.assertIsNotNone(search.solve(request)["best"])
        delta = lr.market_diff(before, after)
        undo = search.apply(delta)
        self.assertEqual(search.revision, after["revision"])
        with self.assertRaisesRegex(ValueError, "does not match current revision"):
            search.apply(delta)
        run = search.solve(request)
        self.assertTrue(run["stats"]["warm_attempted"])
        best = run["best"]
        submission = {"version": 1, "proposal": {"status": "candidate", "plan": {"kind": "costed", "data": best["plan"]}}}
        verdict = lr.judge(target, submission)
        self.assertEqual(verdict["status"], "verified")
        self.assertEqual(verdict["evaluation"]["data"], best["evaluation"])
        search.apply(undo)
        self.assertEqual(search.revision, before["revision"])
        self.assertEqual(lr.market_apply(after, undo), before)

    def test_bundled_local_visualizer_demo_matches_the_native_verdict(self):
        raw = (ROOT / "web/dist/demo.js").read_text()
        demo = json.loads(raw.split("window.latticeDemo = ", 1)[1].rstrip().removesuffix(";"))
        self.assertEqual(lr.judge(demo["instance"], demo["submission"]), demo["judgment"])
        self.assertEqual(demo["judgment"]["evaluation"]["data"]["routes_used"], 2)
        for engine in ("market-search", "market-adaptive"):
            proposed = lr.solve(demo["instance"], engine)
            self.assertEqual(lr.judge(demo["instance"], proposed)["status"], "verified")
