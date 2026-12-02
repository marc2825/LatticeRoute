"""Benchmark mixed routing, adaptive selection and revision-aware quote reuse offline."""

import argparse
from collections import Counter
from copy import deepcopy
import json
from pathlib import Path
from statistics import median
from time import perf_counter_ns

import latticeroute as lr
from latticeroute.runner import compare, run_suite
from latticeroute.suite import canonical, write_suite

from cost_experiment import gas, pool, scaled_cases
from market_experiment import instance, load_markets, write_json

SOLVERS = ("market-direct", "market-search", "market-adaptive")


def integer(value):
    return int(value, 16 if value.startswith("0x") else 10)


def net(value):
    return integer(value["magnitude"]) * (-1 if value["negative"] else 1)


def ns(duration):
    return 10**9 * duration["secs"] + duration["nanos"]


def concentrated(liquidity):
    return {"kind": "concentrated", "data": {
        "tokens": [0, 1], "fee_ppm": 0, "tick_spacing": 200,
        "state": {"tick": 0, "sqrt_price_x96": str(1 << 96), "liquidity": str(liquidity),
                  "balances": [str(2 * liquidity)] * 2},
        "window": {"first_word": -1, "last_word": 0, "ticks": []},
    }}


def tiny_cases():
    for reserve in (10, 14, 18):
        market = {"token_count": 2, "pools": [
            {"kind": "constant_product", "data": pool(0, 1, reserve, reserve, fee=0)},
            concentrated(10),
        ]}
        for capital in (8, 12, 16):
            for charge in (0, 2):
                case = instance(market, 0, 1, capital, {"fixed_per_route": str(charge)})
                case["problem"]["data"]["limits"] = {"max_routes": 2, "max_pools": 2, "max_hops_per_route": 1}
                yield f"tiny-{reserve}-{capital}-{charge}", case
    market = {"token_count": 2, "pools": [
        {"kind": "constant_product", "data": pool(0, 1, 1000, 2000, fee=0)}, concentrated(1000),
    ]}
    for fee in (8, 100):
        case = instance(market, 0, 1, 100, {"fixed_transaction": str(fee)})
        order = case["problem"]["data"]
        order["limits"] = {"max_routes": 2, "max_pools": 2, "max_hops_per_route": 2}
        order["objective"] = {"kind": "arbitrage", "token": 0, "capital": "100"}
        order["fee_funding"] = {"kind": "from_capital"}
        yield f"cycle-{fee}", case


def reference(case):
    size = integer(case["problem"]["data"]["objective"]["input"]["exact"])
    best = None
    for first in range(2):
        splits = [[(first, size)]]
        splits += [[(first, amount), (second, size - amount)] for second in range(2) for amount in range(1, size)]
        for parts in splits:
            routes = [{"swaps": [{"pool": index, "token_in": 0, "amount_in": str(amount)}]} for index, amount in parts]
            submission = {"version": 1, "proposal": {"status": "candidate", "plan": {"kind": "costed", "data": {"routes": routes}}}}
            judgment = lr.judge(case, submission)
            if judgment["status"] == "verified":
                score = net(judgment["score"])
                best = score if best is None else max(best, score)
    return best


def historical_cases(datasets):
    for v2, v3, snapshot in datasets:
        market = snapshot["market"]
        block = v3["block"]
        reserves = {token: list(map(int, p["reserves"])) for token, p in ((1, v2["pools"][0]), (0, v2["pools"][2]))}
        gas_wei = int(v3["base_fee_per_gas_wei"]) + 2_000_000_000

        def schedule(settlement):
            if settlement == 2:
                return gas(gas_wei)
            quote, weth = reserves[settlement]
            return gas(gas_wei * quote, weth)

        for sample in v3["pools"][0]["quotes"]:
            source = sample["token_in"]
            target = 2 if source == 1 else 1
            case = instance(market, source, target, int(sample["amount_in"]), {"gas": schedule(target)})
            case["problem"]["data"]["limits"] = {"max_routes": 3, "max_pools": 6, "max_hops_per_route": 3}
            yield f"block-{block}-{source}-{sample['amount_in']}", case
        for token, capital in ((0, 100_000 * 10**18), (1, 100_000 * 10**6), (2, 100 * 10**18)):
            case = instance(market, 1, 2, 0, {"gas": schedule(token)})
            order = case["problem"]["data"]
            order["limits"] = {"max_routes": 3, "max_pools": 6, "max_hops_per_route": 3}
            order["objective"] = {"kind": "arbitrage", "token": token, "capital": str(capital)}
            order["fee_funding"] = {"kind": "from_capital"}
            yield f"block-{block}-cycle-{token}", case


def scaling_cases():
    for size in (100, 1000, 10_000):
        old = next(scaled_cases(size))["problem"]
        market = old["problem"]["market"]
        pools = [{"kind": "constant_product", "data": entry} for entry in market["pools"]]
        for model in ("constant_product", "mixed"):
            entries = pools if model == "constant_product" else [concentrated(1_000_000), *pools[1:]]
            case = {"version": 1, "problem": {"kind": "market", "data": {
                "market": {"token_count": market["token_count"], "pools": entries},
                "objective": old["problem"]["objective"], "limits": old["limits"],
                "charges": old["charges"], "fee_funding": old["fee_funding"],
            }}}
            yield f"scale-{size}-{model}", case


def compare_after_update(before, after, cases):
    delta = lr.market_diff(before, after)
    for label, case in cases:
        request = {key: value for key, value in case["problem"]["data"].items() if key != "market"}
        session = lr.MarketSearch(before)
        old = session.solve(request)
        started = perf_counter_ns()
        undo = session.apply(delta)
        apply_ns = perf_counter_ns() - started
        warm = session.solve(request)
        cold = lr.MarketSearch(after).solve(request)
        session.apply(undo)
        restored = session.solve(request)
        if session.revision != before["revision"] or lr.market_apply(after, undo) != before:
            raise ValueError(f"rollback did not restore the snapshot for {label}")
        yield {
            "case": label, "delta_pools": len(delta["updates"]), "apply_wall_ns": apply_ns,
            "rollback_same_score": result_score(restored) == result_score(old),
            **{key: {
                "score": result_score(run), "search_wall_ns": ns(run["search_and_build"]),
                "verify_wall_ns": ns(run["verify"]), **run["stats"],
            } for key, run in (("cold", cold), ("warm", warm))},
        }


def result_score(run):
    return net(run["best"]["evaluation"]["net"]) if run["best"] else None


def write_lines(path, rows):
    with path.open("wb") as handle:
        for row in rows:
            handle.write(canonical(row))


def run(output, executable):
    datasets = load_markets()
    historical = list(historical_cases(datasets))
    tiny = list(tiny_cases())
    scale = list(scaling_cases())
    cases = historical + tiny + scale
    output.mkdir()
    write_json(output / "cases.json", [name for name, _ in cases])
    write_suite(output / "suite", [canonical(case) for _, case in cases], {"split": "phase5"})
    commands = {name: [str(executable.resolve()), "solve", "--solver", name] for name in SOLVERS}
    result = run_suite(output / "suite", output / "run", commands, time_ms=2000, jobs=1)
    pairs = {name: compare(output / "run", name, output / "run", "market-direct") for name in SOLVERS[1:]}
    for name, comparison in pairs.items():
        write_json(output / f"{name}-vs-direct.json", comparison)

    rows = [json.loads(line) for line in (output / "run/results.jsonl").read_bytes().splitlines()]
    logged = {(cases[int(row["case"])][0], row["solver"]): row for row in rows}
    exact = []
    for name, case in tiny:
        if not name.startswith("tiny-"):
            continue
        optimum = reference(case)
        row = logged[name, "market-search"]
        scoring = int(row["score"]) if row["status"] == "verified" else None
        if scoring is not None and (optimum is None or scoring > optimum):
            raise ValueError(f"independent exact enumeration disagrees for {name}")
        exact.append({"case": name, "optimum": optimum, "score": scoring,
                      "gap": optimum - scoring if optimum is not None and scoring is not None else None})
    write_lines(output / "exact.jsonl", exact)
    before, after = [dataset[2] for dataset in datasets]
    sparse = deepcopy(before)
    sparse["revision"] = "scenario-sparse"
    reserves = sparse["market"]["pools"][0]["data"]["reserves"]
    reserve = integer(reserves[0])
    reserves[0] = hex(reserve + reserve // 100)
    updates = {
        "archived": list(compare_after_update(before, after, historical[len(historical) // 2:])),
        "sparse": list(compare_after_update(before, sparse, historical[:len(historical) // 2])),
    }
    for name, cases_after in updates.items():
        write_lines(output / f"{name}-updates.jsonl", cases_after)

    summary = {
        "subprocess_attempts": len(rows), "cases": len(cases), "counts": result["counts"],
        "comparisons": {name: comparison["counts"] for name, comparison in pairs.items()},
        "exact": {"cases": len(exact), "matching": sum(row["gap"] == 0 for row in exact),
                  "max_gap": max((row["gap"] for row in exact if row["gap"] is not None), default=None)},
        "historical_comparison": Counter(row["outcome"] for row in pairs["market-search"]["cases"][:len(historical)]),
        "scaling": {name: {solver: {
            field: logged[name, solver].get(field) for field in ("status", "score", "solver_wall_ns", "judge_wall_ns", "peak_rss_kib")
        } for solver in SOLVERS} for name, _ in scale},
        "updates": {name: {"cases": len(items), "changed_pools": items[0]["delta_pools"],
            "score_outcomes": Counter(pair_outcome(item["cold"]["score"], item["warm"]["score"]) for item in items),
            "rollback_same_score": sum(item["rollback_same_score"] for item in items),
            "median_apply_wall_ns": median(item["apply_wall_ns"] for item in items),
            **{mode: {"median_search_wall_ns": median(item[mode]["search_wall_ns"] for item in items),
                      "quote_requests": sum(item[mode]["quote_requests"] for item in items),
                      "cache_hits": sum(item[mode]["cache_hits"] for item in items),
                      "warm_feasible": sum(item[mode]["warm_feasible"] for item in items)}
               for mode in ("cold", "warm")},
        } for name, items in updates.items()},
        "results_sha256": result["results_sha256"],
    }
    write_json(output / "summary.json", summary)
    print(json.dumps(summary, indent=2, sort_keys=True))


def pair_outcome(cold, warm):
    if cold == warm:
        return "same"
    if warm is None or (cold is not None and warm < cold):
        return "warm_lower"
    return "warm_higher"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    args = parser.parse_args()
    run(args.output, args.cli)
