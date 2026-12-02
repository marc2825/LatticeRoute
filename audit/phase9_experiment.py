"""Reproduce complete-set proposals, cooperative deadlines, and feed reconnects."""

import argparse
from collections import Counter
import json
from pathlib import Path
from statistics import median
import sys
from time import perf_counter_ns

import latticeroute as lr
from latticeroute.runner import compare, run_suite
from latticeroute.suite import canonical, write_suite

from follow_experiment import FIXTURES
from follow_okx import records, replay as replay_books
from live_replay import replay as replay_chain
from market_experiment import write_json
from phase8_experiment import inputs
from prediction_books import load as load_prediction_books, normalize
from prediction_experiment import cases as synthetic_cases, market_case, solve_reference
from search_experiment import net, ns
from stream_experiment import load_archive

CHAIN_ARCHIVE = FIXTURES / "ethereum-live-phase9-20261202.json.gz"


def prediction_cases():
    for data in normalize(load_prediction_books()):
        for funding in (25, 100):
            for fixed in (0, 100_000):
                case = market_case(2, data["market"]["pools"], funding * 1_000_000, fixed)
                problem = case["problem"]["data"]
                problem["condition"] = data["condition"]
                # Model a fixed bundle charge in collateral micros. No venue fee is charged.
                problem["charges"] = {"fixed_transaction": str(fixed), "gas": {
                    "price_numerator": "0", "price_denominator": "1",
                }}
                problem["settlement_gas"] = {"split_units": 0, "merge_units": 0, "redeem_units": 0}
                yield f"synthetic-board-{data['id']}-{funding}-{fixed}", case
    for label, case in synthetic_cases():
        problem = case["problem"]["data"]
        if problem["objective"]["kind"] == "arbitrage" and all(
            entry["data"]["book"]["fee_bps"] == 0 for entry in problem["market"]["pools"]
        ):
            yield label, case


def prediction_run(output, cli):
    output.mkdir()
    cases = list(prediction_cases())
    write_json(output / "cases.json", [name for name, _ in cases])
    write_suite(output / "suite", [canonical(case) for _, case in cases], {"split": "phase9-prediction"})
    commands = {"complete-set": [str(cli), "solve", "--solver", "prediction-complete-set"],
                "one-lot": [sys.executable, str(Path(__file__).resolve().with_name("prediction_experiment.py")),
                            "--propose", "one-lot"]}
    report = run_suite(output / "suite", output / "run", commands, time_ms=2000, jobs=1)
    matches = Counter()
    no_trade = Counter()
    for line in (output / "run/results.jsonl").read_bytes().splitlines():
        row = json.loads(line)
        name, case = cases[int(row["case"])]
        kind = "normalized" if name.startswith("synthetic-board-") else "constructed"
        expected, _ = solve_reference(case, single_lot=row["solver"] == "one-lot")
        if row["status"] != "verified" or int(row["score"]) != expected:
            raise ValueError(f"prediction plan differs from independent enumeration at {name}")
        matches[kind] += 1
        if row["solver"] == "complete-set" and row["steps_used"] == 0:
            no_trade[kind] += 1
    comparison = compare(output / "run", "complete-set", output / "run", "one-lot")
    write_json(output / "comparison.json", comparison)
    return {"cases": len(cases), "reference_matches": dict(matches), "native_no_trade": dict(no_trade),
            "counts": report["counts"], "comparison": comparison["counts"], "results_sha256": report["results_sha256"],
            "synthetic_fixture_metadata": [{k: row[k] for k in ("id", "skew_ms", "maximum_age_ms", "base_lot", "discarded_shares")}
                                for row in normalize(load_prediction_books())]}


def instance(snapshot, request):
    return {"version": 1, "problem": {"kind": "market", "data": {**request, "market": snapshot["market"]}}}


def verify_deadline_result(case, run):
    if run["best"] is None:
        return None
    submission = {"version": 1, "proposal": {"status": "candidate", "plan": {
        "kind": "costed", "data": run["best"]["plan"],
    }}}
    verdict = lr.judge(case, submission)
    if verdict["status"] != "verified" or verdict["score"] != run["best"]["score"]:
        raise ValueError("deadline result differs from the independent judge")
    return net(verdict["score"])


def deadline_rows(cases):
    for name, snapshot, request in cases:
        case = instance(snapshot, request)
        session = lr.MarketSearch(snapshot)
        previous = session.solve(request)["best"]
        stopped = session.solve_for(request, time_limit_ms=0)
        recovered = verify_deadline_result(case, stopped)
        if stopped["status"] != "time_limit" or stopped["stages"] != 0 or recovered != net(previous["evaluation"]["net"]):
            raise ValueError(f"expired search lost the retained candidate for {name}")
        for limit in (0, 1, 5):
            scores, durations, search, verify = [], [], [], []
            statuses = Counter()
            for _ in range(5):
                cold = lr.MarketSearch(snapshot)
                start = perf_counter_ns()
                run = cold.solve_for(request, time_limit_ms=limit)
                durations.append(perf_counter_ns() - start)
                statuses[run["status"]] += 1
                scores.append(verify_deadline_result(case, run))
                search.append(ns(run["search_and_build"]))
                verify.append(ns(run["verify"]))
                if run["stats"]["quote_requests"] > 12_000:
                    raise ValueError("timed search exceeded the common quote budget")
            yield {"case": name, "time_limit_ms": limit, "cold_scores": scores, "cold_statuses": dict(statuses),
                   "median_call_ns": median(durations), "median_search_build_ns": median(search),
                   "median_verify_ns": median(verify), "retained_at_zero_ms": recovered}


def run(output, cli):
    output.mkdir()
    cli = cli.resolve()
    ethereum, latest = replay_chain(load_archive(CHAIN_ARCHIVE))
    cases = list(inputs(latest))
    rows = list(deadline_rows(cases))
    write_suite(output / "suite", [canonical(instance(snapshot, request)) for _, snapshot, request in cases],
                {"split": "phase9-market"})
    command = [str(cli), "solve", "--solver", "market-search"]
    commands = {"full": command, "staged-4ms": [*command, "--time-limit-ms", "4"]}
    subprocesses = {}
    for limit in (10, 35):
        report = run_suite(output / "suite", output / f"run-{limit}ms", commands, time_ms=limit, jobs=1)
        subprocesses[str(limit)] = {key: report[key] for key in ("counts", "results_sha256")}
    log = records()
    result = {"prediction": prediction_run(output / "prediction", cli), "ethereum": ethereum,
              "okx": {str(tolerance): replay_books(log, max_future_ms=tolerance) for tolerance in (250, 1500)},
              "deadline_api": rows, "subprocess_deadlines": subprocesses}
    write_json(output / "summary.json", result)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    args = parser.parse_args()
    print(json.dumps(run(args.output, args.cli), indent=2, sort_keys=True))
