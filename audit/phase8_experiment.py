"""Reproduce Phase 8 settlement, routing, and live recording comparisons."""

import argparse
import json
from pathlib import Path

import latticeroute as lr
from latticeroute.runner import run_suite
from latticeroute.suite import canonical, write_suite

from follow_experiment import checkpoint
from live_replay import ARCHIVE, replay
from market_experiment import instance, write_json
from orderbook_experiment import scale_cases
from prediction_experiment import run as prediction_benchmark
from stream_experiment import book_update, load_archive, metrics, replay_book
from synthetic_books import okx_archives

FIRST_BUDGET = 2048
TOTAL_BUDGET = 12_000


def inputs(latest):
    for name, case in scale_cases():
        _, snapshot, request = book_update(case)
        yield name, snapshot, request
    for name, snapshot in (("ethereum-2024", checkpoint(19_000_400)), ("ethereum-2026", latest)):
        case = instance(snapshot["market"], 2, 1, 2 * 10**18, {"fixed_per_pool": "300000"})
        request = case["problem"]["data"].copy()
        request.pop("market")
        request["limits"] = {"max_routes": 3, "max_pools": 6, "max_hops_per_route": 3}
        yield name, snapshot, request
    for capture in okx_archives()["captures"]:
        _, cases = replay_book(capture)
        data = cases[2]["problem"]["data"].copy()
        snapshot = {"revision": capture["instrument"], "market": data.pop("market")}
        yield f"synthetic-{capture['instrument']}", snapshot, data


def compare_budgets(name, snapshot, request):
    session = lr.MarketSearch(snapshot)
    first = metrics(snapshot, request, session.solve(request, max_quotes=FIRST_BUDGET))
    second_budget = TOTAL_BUDGET - first["quote_requests"]
    refined = metrics(snapshot, request, session.solve(request, max_quotes=second_budget))
    cold = metrics(snapshot, request, lr.MarketSearch(snapshot).solve(request, max_quotes=TOTAL_BUDGET))
    if first["score"] is not None and (refined["score"] is None or refined["score"] < first["score"]):
        raise ValueError(f"the higher combined budget lost a verified candidate for {name}")
    if first["quote_requests"] + refined["quote_requests"] > TOTAL_BUDGET:
        raise ValueError(f"the staged searches exceeded their total quote budget for {name}")
    return {"case": name, "first": first, "second_budget": second_budget, "refined": refined, "cold": cold}


def run(output, cli):
    output.mkdir()
    live_replay, latest = replay(load_archive(ARCHIVE))
    cases = list(inputs(latest))
    budgets = [compare_budgets(*case) for case in cases]
    documents = [{"version": 1, "problem": {"kind": "market", "data": {**request, "market": snapshot["market"]}}}
                 for _, snapshot, request in cases]
    write_suite(output / "suite", list(map(canonical, documents)), {"split": "phase8-market"})
    commands = {engine: [str(cli.resolve()), "solve", "--solver", engine]
                for engine in ("market-direct", "market-search")}
    timings = {}
    for limit in (10, 2000):
        report = run_suite(output / "suite", output / f"run-{limit}ms", commands, time_ms=limit, jobs=1)
        timings[str(limit)] = {key: report[key] for key in ("counts", "results_sha256")}
    summary = {"prediction": prediction_benchmark(output / "prediction"), "live_replay": live_replay,
               "quote_limits": {"first": FIRST_BUDGET, "combined": TOTAL_BUDGET},
               "retention": budgets, "subprocess_deadlines_ms": timings}
    write_json(output / "summary.json", summary)
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    args = parser.parse_args()
    print(json.dumps(run(args.output, args.cli), indent=2, sort_keys=True))
