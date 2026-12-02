"""Compare bounded complete-set plans with an independent integer enumerator."""

import argparse
import json
from pathlib import Path
import sys

from latticeroute.runner import compare, run_suite
from latticeroute.suite import canonical, write_suite

from market_experiment import write_json
from orderbook_experiment import book
from search_experiment import integer


def step(kind, **data):
    return {"kind": kind, "data": data}


def candidate(steps):
    return {"version": 1, "proposal": {"status": "candidate",
            "plan": {"kind": "prediction", "data": {"steps": steps}}}}


def market_case(count, pools, capital, fixed):
    return {"version": 1, "problem": {"kind": "prediction", "data": {
        "market": {"token_count": count + 1, "pools": pools},
        "condition": {"collateral": 0, "outcomes": list(range(1, count + 1)),
                      "outstanding": ["100"] * count, "locked_collateral": "100"},
        "objective": {"kind": "arbitrage", "token": 0, "capital": str(capital)},
        "limits": {"max_steps": count + 1, "max_pools": count},
        "charges": {"fixed_transaction": str(fixed), "gas": {"base_units": 2, "per_swap_units": 1,
                    "price_numerator": "1", "price_denominator": "10"}},
        "settlement_gas": {"split_units": 5, "merge_units": 3, "redeem_units": 2},
        "fee_funding": {"kind": "from_capital"},
    }}}


def cases():
    for count in (2, 3):
        for direction in ("buy", "sell"):
            for depth in (2, 4):
                for fixed in (0, 4):
                    pools = []
                    for index in range(count):
                        price = ((2 if count == 3 else 3) if direction == "buy" else (5 if count == 3 else 6)) + index
                        bid = price - 1 if direction == "buy" else price
                        ask = price if direction == "buy" else price + 1
                        fee = 25 if direction == "buy" and depth == 4 else 0
                        venue = book(10, fee, [(bid, depth), (bid - 1, 2)] if bid > 1 else [(bid, depth)],
                                     [(ask, depth), (ask + 3, 2)])
                        venue["data"]["tokens"] = [index + 1, 0]
                        pools.append(venue)
                    label = f"complete-{count}-{direction}-{depth}-{fixed}"
                    yield label, market_case(count, pools, 40, fixed)
    for index, (payouts, token, quantity, fixed) in enumerate([
        ([2, 1, 0], 1, 5, 0), ([2, 1, 0], 2, 5, 0), ([2, 1, 0], 3, 5, 0),
        ([1, 2, 4], 3, 13, 1), ([1, 1, 1], 1, 1, 1), ([1, 7, 0], 2, 66, 3),
    ]):
        case = market_case(3, [], 0, fixed)
        problem = case["problem"]["data"]
        problem["condition"]["payout_numerators"] = list(map(str, payouts))
        problem["objective"] = {"kind": "swap", "token_in": token, "token_out": 0, "input": {"exact": str(quantity)}}
        del problem["fee_funding"]
        yield f"resolved-{index}", case


def ceiling(amount, denominator):
    return (amount + denominator - 1) // denominator


def execution_cost(problem, pools, swaps, action):
    charges = problem["charges"]
    gas = charges["gas"]
    units = (gas.get("base_units", 0) + pools * gas.get("per_pool_units", 0)
             + swaps * gas.get("per_swap_units", 0) + gas.get("per_route_units", 0)
             + problem["settlement_gas"][f"{action}_units"])
    return (integer(charges.get("fixed_transaction", "0")) + pools * integer(charges.get("fixed_per_pool", "0"))
            + integer(charges.get("fixed_per_route", "0"))
            + ceiling(units * integer(gas["price_numerator"]), integer(gas["price_denominator"])))


def quote_levels(levels, lots):
    value = 0
    for level in levels:
        used = min(lots, integer(level["lots"]))
        value += used * integer(level["price"])
        lots -= used
        if lots == 0:
            return value
    raise ValueError("reference exceeds displayed depth")


def solve_reference(case, *, single_lot=False):
    """Enumerate quantities in the benchmark's one-book-per-outcome plan family."""
    problem = case["problem"]["data"]
    objective = problem["objective"]
    outcomes = problem["condition"]["outcomes"]
    if objective["kind"] == "swap":
        payouts = list(map(integer, problem["condition"]["payout_numerators"]))
        token = objective["token_in"]
        payout = integer(objective["input"]["exact"]) * payouts[outcomes.index(token)] // sum(payouts)
        return payout - execution_cost(problem, 0, 0, "redeem"), candidate([step("redeem", outcomes=[token])])

    capital = integer(objective["capital"])
    books = [pool["data"]["book"] for pool in problem["market"]["pools"]]
    lot = integer(books[0]["base_lot"])
    best = 0, candidate([])
    for action, side in (("merge", "asks"), ("split", "bids")):
        if action == "split" and any(entry["fee_bps"] for entry in books):
            continue  # The generated fee-charging books are for the buy-and-merge family.
        cost = execution_cost(problem, len(books), len(books), action)
        available = capital - cost
        depth = min(sum(integer(level["lots"]) for level in entry[side]) for entry in books)
        for lots in range(1, (min(1, depth) if single_lot else depth) + 1):
            quantity = lots * lot
            quotes = [quote_levels(entry[side], lots) for entry in books]
            if action == "merge":
                gross_inputs = [ceiling(quote * 10_000, 10_000 - entry["fee_bps"])
                                for quote, entry in zip(quotes, books, strict=True)]
                if available < sum(gross_inputs):
                    break
                net = quantity - sum(gross_inputs) - cost
                legs = [step("swap", pool=i, token_in=0, amount_in=str(spend), min_amount_out=str(quantity))
                        for i, spend in enumerate(gross_inputs)]
                steps = legs + [step("merge", amount=str(quantity))]
            else:
                if available < quantity:
                    break
                net = sum(quotes) - quantity - cost
                legs = [step("swap", pool=i, token_in=token, amount_in=str(quantity), min_amount_out=str(quotes[i]))
                        for i, token in enumerate(outcomes)]
                steps = [step("split", amount=str(quantity))] + legs
            if net > best[0]:
                best = net, candidate(steps)
    return best


def run(output):
    benchmarks = list(cases())
    output.mkdir()
    write_suite(output / "suite", [canonical(case) for _, case in benchmarks], {"split": "phase8-prediction"})
    commands = {mode: [sys.executable, str(Path(__file__).resolve()), "--propose", mode]
                for mode in ("enumerate", "one-lot")}
    report = run_suite(output / "suite", output / "run", commands, time_ms=2000, jobs=1)
    reference_matches = 0
    for line in (output / "run" / "results.jsonl").read_bytes().splitlines():
        row = json.loads(line)
        _, case = benchmarks[int(row["case"])]
        expected, plan = solve_reference(case, single_lot=row["solver"] == "one-lot")
        if (row["status"] != "verified" or int(row["score"]) != expected
            or row["steps_used"] != len(plan["proposal"]["plan"]["data"]["steps"])):
            raise ValueError(f"independent prediction replay differs for case {row['case']}")
        reference_matches += 1
    paired = compare(output / "run", "enumerate", output / "run", "one-lot")
    write_json(output / "comparison.json", paired)
    return {"cases": len(benchmarks), "reference_matches": reference_matches, "counts": report["counts"],
            "comparison": paired["counts"], "results_sha256": report["results_sha256"]}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--propose", choices=("enumerate", "one-lot"))
    args = parser.parse_args()
    if args.propose:
        _, result = solve_reference(json.load(sys.stdin), single_lot=args.propose == "one-lot")
    elif args.output is not None:
        result = run(args.output)
    else:
        parser.error("provide an output directory or --propose")
    print(json.dumps(result, indent=2, sort_keys=True))
