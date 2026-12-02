"""Verify archived book fills and compare routed orders under the existing judge."""

import argparse
from fractions import Fraction
import json
from pathlib import Path
from statistics import median

import latticeroute as lr
from latticeroute.runner import compare, run_suite
from latticeroute.suite import canonical, write_suite

from cost_experiment import pool
from follow_experiment import ARCHIVE as ETH_ARCHIVE, replay
from kraken_book import decode_archive
from market_experiment import instance, quote_plan, write_json
from search_experiment import concentrated, integer, net, reference, scaling_cases
from synthetic_books import kraken_archive
ENGINES = ("market-direct", "market-search", "market-adaptive")


def exactly(value):
    if value.denominator != 1:
        raise ValueError("fraction is not representable in the selected units")
    return value.numerator


def archived_quotes(archive):
    decoded = decode_archive(archive)
    rows = []
    cases = []
    for index, (raw, snapshot) in enumerate(zip(archive["captures"], decoded["snapshots"], strict=True)):
        market = snapshot["market"]
        info = market["pools"][0]["data"]
        source = raw["response"]["result"]["XETHZUSD"]
        custody = list(map(integer, info["balances"]))
        for origin, name in ((0, "bids"), (1, "asks")):
            depth = source[name]
            for count in (1, 3, 10, len(depth)):
                base = sum(Fraction(size) for _, size, _ in depth[:count])
                quote = sum(Fraction(price) * Fraction(size) for price, size, _ in depth[:count])
                movements = [exactly(value * 10**decoded[key]) for value, key in ((base, "base_decimals"), (quote, "quote_decimals"))]
                fee = info["book"]["fee_bps"]
                gross = (movements[origin] * 10_000 + (10_000 - fee) - 1) // (10_000 - fee)
                target = 1 - origin
                label = f"synthetic-l2-{index}-{name}-{count}"
                case = instance(market, origin, target, gross)
                verdict = lr.judge(case, quote_plan(origin, gross))
                if verdict["status"] != "verified" or net(verdict["score"]) != movements[target]:
                    raise ValueError(f"integer replay disagrees with the rational book reference for {label}")
                result = verdict["evaluation"]["data"]
                cursor = result["order_book_states"][0][name]
                expected = custody.copy()
                expected[origin] += gross
                expected[target] -= movements[target]
                if (cursor["level"] != count or integer(cursor["consumed_lots"]) != 0
                    or list(map(integer, result["gross"]["final_reserves"][0])) != expected
                    or integer(result["gross"]["fee_numerators"][origin]) != (gross - movements[origin]) * 10_000):
                    raise ValueError(f"depth, custody or fees differ for {label}")
                cases.append((label, case))
                rows.append({"case": label, "output": str(movements[target]), "gross_input": str(gross),
                             "fee": str(gross - movements[origin]), "levels": count})
    before, after = decoded["snapshots"]
    delta = lr.market_diff(before, after)
    if lr.market_apply(before, delta) != after:
        raise ValueError("archived order-book update did not rebuild the second capture")
    request = {"objective": {"kind": "swap", "token_in": 0, "token_out": 1, "input": {"at_most": "1000"}},
               "limits": {"max_routes": 2, "max_pools": 1, "max_hops_per_route": 1}}
    session = lr.MarketSearch(before)
    session.solve(request)
    undo = session.apply(delta)
    warm = session.solve(request)["best"]
    cold = lr.MarketSearch(after).solve(request)["best"]
    if warm is None or cold is None or warm["evaluation"] != cold["evaluation"]:
        raise ValueError("stale book data after an update")
    session.apply(undo)
    if session.revision != before["revision"] or lr.market_apply(after, undo) != before:
        raise ValueError("book rollback differs from the first capture")
    sides = [update["change"][side] for update in delta["updates"] for side in ("bids", "asks") if side in update["change"]]
    return cases, rows, {
        "base_decimals": decoded["base_decimals"], "quote_decimals": decoded["quote_decimals"],
        "level_edits": sum(len(side["levels"]) for side in sides if side["kind"] == "edit"),
        "side_replacements": sum(side["kind"] == "replace" for side in sides),
        "delta_bytes": len(canonical(delta)), "snapshot_bytes": len(canonical(after)),
        "captures": len(decoded["snapshots"]), "verified_quotes": len(rows),
    }


def book(lot, fee, bids, asks):
    base = sum(size * lot for _, size in asks)
    quote = sum(price * size for price, size in bids)

    def levels(rows):
        return [{"price": str(price), "lots": str(size)} for price, size in rows]

    return {"kind": "order_book", "data": {"tokens": [0, 1], "balances": [str(base), str(quote)],
            "book": {"base_lot": str(lot), "fee_bps": fee, "bids": levels(bids), "asks": levels(asks)}}}


def simulation_cases():
    for lot in (2, 3):
        for size in (8, 12, 16):
            for cost in (0, 2):
                market = {"token_count": 2, "pools": [
                    book(lot, 0, [(9, 1), (6, 2), (5, 3)], [(11, 10)]),
                    {"kind": "constant_product", "data": pool(0, 1, 10, 40, fee=0)},
                ]}
                case = instance(market, 0, 1, size, {"fixed_per_route": str(cost)})
                case["problem"]["data"]["limits"] = {"max_routes": 2, "max_pools": 2, "max_hops_per_route": 1}
                yield f"tiny-{lot}-{size}-{cost}", case
    for size in (9, 21, 41, 81):
        for cost in (0, 4):
            cl = concentrated(1000)
            cl["data"]["tokens"] = [1, 2]
            market = {"token_count": 3, "pools": [
                book(2, 100, [(10, 3), (9, 7), (7, 20)], [(11, 20), (13, 30)]),
                cl,
                {"kind": "constant_product", "data": pool(0, 2, 100, 120, fee=0)},
            ]}
            case = instance(market, 0, 2, size, {"fixed_per_pool": str(cost)})
            case["problem"]["data"]["limits"] = {"max_routes": 2, "max_pools": 3, "max_hops_per_route": 2}
            yield f"mixed-{size}-{cost}", case


def scale_cases():
    for name, case in scaling_cases():
        if name not in {"scale-1000-mixed", "scale-10000-mixed"}:
            continue
        pools = case["problem"]["data"]["market"]["pools"]
        pools[-1] = book(1, 10, [(1, 300_000)], [(2, 300_000)])
        yield name + "-book", case


def scale_metrics(case, row):
    metrics = {key: row.get(key) for key in (
        "status", "score", "integer_gap", "solver_wall_ns", "judge_wall_ns", "peak_rss_kib",
        "pools_used", "routes_used", "execution_charges",
    )}
    if row["status"] == "verified":
        pools = case["problem"]["data"]["market"]["pools"]
        routes = row["submission"]["proposal"]["plan"]["data"]["routes"]
        metrics["order_books_used"] = len({
            swap["pool"] for route in routes for swap in route["swaps"] if pools[swap["pool"]]["kind"] == "order_book"
        })
    return metrics


def run(directory, binary):
    archives = replay(json.loads(ETH_ARCHIVE.read_bytes()))
    recorded, oracles, book_stats = archived_quotes(kraken_archive())
    cases = recorded + list(simulation_cases()) + list(scale_cases())
    directory.mkdir()
    write_json(directory / "book-reference.json", oracles)
    write_json(directory / "archive-replay.json", archives)
    write_json(directory / "cases.json", [name for name, _ in cases])
    write_suite(directory / "suite", [canonical(case) for _, case in cases], {"split": "phase6"})
    commands = {name: [str(binary.resolve()), "solve", "--solver", name] for name in ENGINES}
    results = run_suite(directory / "suite", directory / "run", commands, time_ms=2000, jobs=1)
    comparisons = {engine: compare(directory / "run", engine, directory / "run", ENGINES[0]) for engine in ENGINES[1:]}
    for engine, report in comparisons.items():
        write_json(directory / f"{engine}-vs-direct.json", report)
    scored = {}
    for line in (directory / "run/results.jsonl").read_bytes().splitlines():
        row = json.loads(line)
        scored[cases[int(row["case"])][0], row["solver"]] = row
    exact = []
    for name, case in cases:
        if name.startswith("tiny-"):
            optimum = reference(case)
            score = scored[name, "market-search"].get("score")
            gap = None if score is None or optimum is None else optimum - int(score)
            if gap is not None and gap < 0:
                raise ValueError("route score exceeds the exact enumeration")
            exact.append({"case": name, "optimum": optimum, "gap": gap})
    write_json(directory / "exact.json", exact)
    summary = {
        "cases": len(cases), "attempts": len(scored), "counts": results["counts"],
        "book": book_stats,
        "exact": {"cases": len(exact), "matches": sum(row["gap"] == 0 for row in exact),
                  "max_gap": max((row["gap"] for row in exact if row["gap"] is not None), default=None)},
        "ethereum": {"blocks": len(archives), "incremental_calls": sum(row["incremental_calls"] for row in archives),
                     "full_state_calls": sum(row["full_state_calls"] for row in archives),
                     "delta_bytes": sum(row["delta_bytes"] for row in archives),
                     "snapshot_bytes": sum(row["snapshot_bytes"] for row in archives),
                     "median_offline_sync_ns": median(row["sync_ns"] for row in archives)},
        "comparisons": {engine: report["counts"] for engine, report in comparisons.items()},
        "scaling": {name: {engine: scale_metrics(case, scored[name, engine]) for engine in ENGINES}
                    for name, case in cases if name.startswith("scale-")},
        "results_sha256": results["results_sha256"],
    }
    write_json(directory / "summary.json", summary)
    print(json.dumps(summary, indent=2, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    args = parser.parse_args()
    run(args.output, args.cli)
