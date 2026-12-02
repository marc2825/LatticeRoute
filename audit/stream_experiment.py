"""Verify sequenced book updates and measure route search after a market revision."""

import argparse
from copy import deepcopy
from fractions import Fraction
import gzip
import json
from pathlib import Path
from statistics import median
from time import perf_counter_ns

import latticeroute as lr
from latticeroute.depth import DepthGap, DepthUnavailable
from latticeroute.runner import run_suite
from latticeroute.suite import canonical, write_suite

from orderbook_experiment import scale_cases
from market_experiment import instance, quote_plan, write_json
from okx_depth import BASE_DECIMALS, QUOTE_DECIMALS, apply_message, open_feed
from reorg_experiment import ARCHIVE as FORK_ARCHIVE, replay as replay_fork
from search_experiment import integer, net, ns, write_lines
from synthetic_books import okx_archives
QUOTE_LIMITS = (128, 512, 2048, 12_000)


def load_archive(path):
    with gzip.open(path, "rt", encoding="utf-8") as file:
        return json.load(file)


def check_quotes(market, message):
    """Use the independent fresh snapshot and compute fills with rational arithmetic."""
    cases = []
    fee_bps = market["pools"][0]["data"]["book"]["fee_bps"]
    for side, label in ((0, "bids"), (1, "asks")):
        for count in (1, 5, 20):
            raw = message["data"][0][label][:count]
            values = [(Fraction(price), Fraction(size)) for price, size, _, _ in raw]
            base = sum(size for _, size in values) * 10**BASE_DECIMALS
            quote = sum(price * size for price, size in values) * 10**QUOTE_DECIMALS
            if base.denominator != 1 or quote.denominator != 1:
                raise ValueError("fresh snapshot is outside the integer denomination")
            amount, output = (int(base), int(quote)) if side == 0 else (int(quote), int(base))
            scale = 10_000 - fee_bps
            gross = (amount * 10_000 + scale - 1) // scale
            case = instance(market, side, 1 - side, gross)
            verdict = lr.judge(case, quote_plan(side, gross))
            if verdict["status"] != "verified" or net(verdict["score"]) != output:
                raise ValueError("reconstructed order book differs from the rational reference")
            cases.append(case)
    return cases


def replay_book(capture):
    if capture["version"] != 1:
        raise ValueError("unsupported book archive")
    instrument = capture["instrument"]
    primary, second = capture["streams"]
    feed = open_feed(instrument)
    first = {}
    updates = []
    for message in primary:
        start = perf_counter_ns()
        delta = apply_message(feed, instrument, message)
        elapsed = perf_counter_ns() - start
        first[feed.sequence] = feed.snapshot["market"]
        if message["action"] == "update" and delta is not None:
            updates.append(elapsed)

    recovering = open_feed(instrument)
    progressing = [frame for frame in primary[1:] if frame["data"][0]["prevSeqId"] != frame["data"][0]["seqId"]]
    apply_message(recovering, instrument, primary[0])
    apply_message(recovering, instrument, progressing[0])
    try:
        apply_message(recovering, instrument, progressing[2])
    except DepthGap:
        pass
    else:
        raise ValueError("the dropped update was accepted")
    try:
        recovering.snapshot
    except DepthUnavailable:
        pass
    else:
        raise ValueError("the stale book was exposed after a gap")

    matches = 0
    cases = None
    for index, message in enumerate(second):
        start = perf_counter_ns()
        apply_message(recovering, instrument, message)
        elapsed = perf_counter_ns() - start
        expected = first.get(recovering.sequence)
        if expected is not None:
            if recovering.snapshot["market"] != expected:
                raise ValueError(f"independent subscriptions disagree at {instrument} {recovering.sequence}")
            matches += 1
        if index == 0:
            if expected is None:
                raise ValueError("no independent reconstruction at the resynchronization sequence")
            cases = check_quotes(expected, message)
            resync_ns = elapsed
        elif message["data"][0]["prevSeqId"] != message["data"][0]["seqId"]:
            updates.append(elapsed)
    return {"instrument": instrument, "advancing_updates": len(updates), "matching_sequences": matches,
            "gap_rejected": True, "rational_quotes_matched": len(cases), "resync_ns": resync_ns,
            "median_apply_ns": median(updates)}, cases


def metrics(snapshot, request, run):
    row = {"status": run["status"], "search_build_ns": ns(run["search_and_build"]),
           "verify_ns": ns(run["verify"]), "score": None, **run["stats"]}
    if run["best"] is not None:
        problem = {"version": 1, "problem": {"kind": "market", "data": {**request, "market": snapshot["market"]}}}
        plan = {"kind": "costed", "data": run["best"]["plan"]}
        submission = {"version": 1, "proposal": {"status": "candidate", "plan": plan}}
        verdict = lr.judge(problem, submission)
        if verdict["status"] != "verified" or verdict["evaluation"]["data"] != run["best"]["evaluation"]:
            raise ValueError("candidate differs from independent post-update replay")
        row["score"] = net(verdict["score"])
    return row


def book_update(case):
    data = case["problem"]["data"]
    before = {"revision": "base", "market": data["market"]}
    after = deepcopy(before)
    after["revision"] = "updated"
    book = after["market"]["pools"][-1]["data"]["book"]
    book["bids"][0]["lots"] = str(integer(book["bids"][0]["lots"]) // 2)
    request = {key: value for key, value in data.items() if key != "market"}
    return before, after, request


def search_budgets(cases):
    for name, case in cases:
        before, after, request = book_update(case)
        delta = lr.market_diff(before, after)
        for budget in QUOTE_LIMITS:
            warm = lr.MarketSearch(before)
            warm.solve(request, max_quotes=budget)
            warm.apply(delta)
            cold = lr.MarketSearch(after)
            row = {"case": name, "max_quotes": budget,
                   "warm": metrics(after, request, warm.solve(request, max_quotes=budget)),
                   "cold": metrics(after, request, cold.solve(request, max_quotes=budget))}
            yield row


def run(destination, cli):
    captures = okx_archives()
    if captures["version"] != 1:
        raise ValueError("unsupported capture list")
    books, market_cases = [], []
    for capture in captures["captures"]:
        result, cases = replay_book(capture)
        books.append(result)
        market_cases.extend(cases)
    scaling = list(scale_cases())
    budgets = list(search_budgets(scaling))
    fork = replay_fork(load_archive(FORK_ARCHIVE))
    destination.mkdir()
    write_lines(destination / "quote-budget-results.jsonl", budgets)
    write_suite(destination / "suite", [canonical(case) for case in market_cases + [c for _, c in scaling]],
                {"split": "phase7"})
    commands = {name: [str(cli.resolve()), "solve", "--solver", name] for name in ("market-direct", "market-search")}
    timed = {}
    for limit in (10, 2000):
        report = run_suite(destination / "suite", destination / f"run-{limit}ms", commands, time_ms=limit, jobs=1)
        timed[str(limit)] = {key: report[key] for key in ("counts", "results_sha256")}
    summary = {"book_streams": books, "fork": fork, "quote_budgets": budgets, "subprocess_deadlines_ms": timed}
    write_json(destination / "summary.json", summary)
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    args = parser.parse_args()
    print(json.dumps(run(args.output, args.cli), indent=2, sort_keys=True))
