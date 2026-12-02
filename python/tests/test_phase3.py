import json
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest

import latticeroute
from latticeroute.runner import MAX_STDOUT, compare, run_process, run_suite
from latticeroute.suite import (
    SEED_PARTITION, canonical, create_seed_file, evaluation_seeds, generate_suite, load_suite, write_suite,
)

DIRECT = Path(__file__).resolve().parents[2] / "examples" / "solvers" / "direct.py"


def example_instance():
    return {
        "version": 1,
        "problem": {"kind": "costed", "data": {
            "problem": {
                "market": {"token_count": 2, "pools": [{"tokens": [0, 1], "reserves": ["1000", "1000"], "fee_bps": 30}]},
                "objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"exact": "100"}},
            },
            "charges": {"fixed_transaction": "100"},
            "limits": {"max_routes": 1, "max_pools": 1, "max_hops_per_route": 1},
        }},
    }


class ApiTests(unittest.TestCase):
    def test_preserves_signed_scores_and_independent_verdict(self):
        instance = example_instance()
        result = latticeroute.solve(instance, "exact")
        self.assertEqual(result["proposal"]["status"], "candidate")
        verdict = latticeroute.judge(instance, result)
        self.assertEqual(verdict["status"], "verified")
        self.assertEqual(verdict["score"], {"negative": True, "magnitude": "0xa"})
        self.assertEqual(latticeroute.upper_bound(instance)["magnitude"], "0x384")
        result["proposal"]["plan"]["data"]["routes"][0]["swaps"][0]["amount_in"] = "101"
        verdict = latticeroute.judge(instance, result)
        self.assertEqual(verdict["status"], "rejected")
        self.assertNotIn("score", verdict)
        self.assertIn("hybrid", latticeroute.solvers())
        with self.assertRaisesRegex(ValueError, "version"):
            latticeroute.solve(dict(instance, version=99), "exact")

    @unittest.skipUnless(os.environ.get("LATTICEROUTE_TEST_CLI"), "set LATTICEROUTE_TEST_CLI to the Rust binary")
    def test_cli_matches_python_from_files_and_stdin(self):
        executable = os.environ["LATTICEROUTE_TEST_CLI"]
        instance = example_instance()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "instance.json"
            path.write_bytes(canonical(instance))
            raw = subprocess.check_output([executable, "solve", "--solver", "exact"], input=path.read_bytes())
            self.assertEqual(json.loads(raw), latticeroute.solve(instance, "exact"))
            judgment = subprocess.check_output([executable, "judge", str(path), "-"], input=raw)
            self.assertEqual(json.loads(judgment), latticeroute.judge(instance, json.loads(raw)))
            bound = subprocess.check_output([executable, "bound", str(path)])
            self.assertEqual(json.loads(bound), latticeroute.upper_bound(instance))


class SuiteTests(unittest.TestCase):
    def test_repeatable_generation_and_private_seed_partition(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            options = dict(count=3, tokens=8, objective="mixed", costed=True)
            first = generate_suite(root / "first", seed=42, seed_file=None, **options)
            second = generate_suite(root / "second", seed=42, seed_file=None, **options)
            self.assertEqual(first, second)
            with self.assertRaisesRegex(ValueError, "below"):
                generate_suite(root / "wrong", seed=SEED_PARTITION, seed_file=None, **options)
            seeds = root / "evaluation.json"
            create_seed_file(seeds, 3)
            self.assertEqual(stat.S_IMODE(seeds.stat().st_mode) & 0o077, 0)
            self.assertTrue(all(seed >= SEED_PARTITION for seed in evaluation_seeds(seeds, 3)))
            evaluation = generate_suite(root / "evaluation", seed=None, seed_file=seeds, **options)
            self.assertEqual(evaluation, generate_suite(root / "repeat", seed=None, seed_file=seeds, **options))
            self.assertEqual(evaluation["source"]["split"], "evaluation")
            self.assertNotIn("seed", evaluation["source"])
            self.assertNotEqual(first["cases"], evaluation["cases"])
            self.assertEqual(set(json.loads(load_suite(root / "evaluation")[1][0].payload)), {"version", "problem"})
            (root / "first" / "instances" / "0000.json").write_bytes(b"{}")
            with self.assertRaisesRegex(ValueError, "suite hash"):
                load_suite(root / "first")


@unittest.skipUnless(sys.platform == "linux", "benchmark runner uses Linux process accounting")
class RunnerTests(unittest.TestCase):
    def test_deadline_cleans_up_process_group(self):
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "child-survived"
            child = (
                "import time\nfrom pathlib import Path\n"
                f"time.sleep(0.7)\nPath({str(marker)!r}).touch()\n"
            )
            parent = (
                "import subprocess, sys, time\n"
                f"subprocess.Popen([sys.executable, '-c', {child!r}])\n"
                "print('started', file=sys.stderr, flush=True)\ntime.sleep(10)\n"
            )
            result = run_process([sys.executable, "-c", parent], b"", limit_ns=300_000_000)
            self.assertEqual(result.status, "timeout")
            self.assertEqual(result.exit_code, -signal.SIGKILL)
            self.assertIn("started", result.stderr)
            self.assertIsNone(result.peak_rss_kib)
            time.sleep(0.7)
            self.assertFalse(marker.exists())

    def test_output_limit_and_process_failure(self):
        command = [sys.executable, "-c", f"import sys\nsys.stdout.write('a' * {MAX_STDOUT + 1})"]
        result = run_process(command, b"", 2_000_000_000)
        self.assertEqual(result.status, "output_limit")
        self.assertEqual(result.stdout, b"")
        error = run_process([sys.executable, "-c", "raise SystemExit(4)"], b"", 2_000_000_000)
        self.assertEqual((error.status, error.exit_code), ("process_error", 4))

    def test_rss_reflects_solver_allocation(self):
        light = run_process([sys.executable, "-c", "pass"], b"", 2_000_000_000)
        heavy = run_process([sys.executable, "-c", "allocation = b'X' * (24 << 20)"], b"", 2_000_000_000)
        self.assertEqual((light.status, heavy.status), ("ok", "ok"))
        self.assertGreater(heavy.peak_rss_kib - light.peak_rss_kib, 16 * 1024)

    def test_parallel_results_never_score_infeasible_or_missing_plans(self):
        instance = example_instance()
        bad = latticeroute.solve(instance, "exact")
        bad["proposal"]["plan"]["data"]["routes"][0]["swaps"][0]["amount_in"] = "101"
        forged = json.loads(json.dumps(bad))
        forged["proposal"]["score"] = "99999999999"
        no_candidate = {"version": 1, "proposal": {"status": "no_candidate"}}

        def plugin(value):
            return [sys.executable, "-c", f"print({json.dumps(value)!r})"]

        solvers = {
            "direct": [sys.executable, str(DIRECT)], "bad": plugin(bad),
            "forged": plugin(forged), "absent": plugin(no_candidate),
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            suite, run = root / "suite", root / "run"
            write_suite(suite, [canonical(instance)], {"split": "custom"})
            run_suite(suite, run, solvers, time_ms=2000, jobs=3)
            rows = {row["solver"]: row for line in (run / "results.jsonl").read_text().splitlines() if (row := json.loads(line))}
            self.assertEqual(rows["direct"]["score"], "-10")
            self.assertEqual(rows["direct"]["integer_gap"], "910")
            for name, status in [("bad", "rejected"), ("forged", "invalid_response"), ("absent", "no_candidate")]:
                self.assertEqual(rows[name]["status"], status)
                self.assertNotIn("score", rows[name])
                self.assertNotIn("integer_gap", rows[name])
            report = compare(run, "direct", run, "bad")
            self.assertEqual(report["counts"]["left_only"], 1)
            self.assertIsNone(report["cases"][0]["left_minus_right"])

            other_suite, other_run = root / "other-suite", root / "other-run"
            write_suite(other_suite, [canonical(latticeroute.generate(12))], {"split": "custom"})
            run_suite(other_suite, other_run, {"direct": solvers["direct"]}, time_ms=2000, jobs=1)
            with self.assertRaisesRegex(ValueError, "same ordered instance hashes"):
                compare(run, "direct", other_run, "direct")


if __name__ == "__main__":
    unittest.main()
