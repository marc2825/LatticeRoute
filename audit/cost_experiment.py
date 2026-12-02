"""Make offline execution-cost cases and summarize verified solver comparisons."""

import argparse
from collections import Counter
from copy import deepcopy
import json
import math
from pathlib import Path
from random import Random
from statistics import median

from cost_oracle import exact_net


DATASETS = ("small", "scale_100", "scale_1000", "scale_10000", "historical")


def pool(a, b, x, y, fee=30):
    return {"tokens": [a, b], "reserves": [str(x), str(y)], "fee_bps": fee}


def swap(src, dst, amount, exact=True):
    return {"kind": "swap", "token_in": src, "token_out": dst,
            "input": {"exact" if exact else "at_most": str(amount)}}


def arbitrage(token, amount):
    return {"kind": "arbitrage", "token": token, "capital": str(amount)}


def gas(price, unit=1):
    return {"base_units": 21000, "per_route_units": 5000, "per_swap_units": 42000,
            "per_pool_units": 9000, "price_numerator": str(price), "price_denominator": str(unit)}


def case(name, family, variant, n, pools, objective, charges, limits, funding, exact_nodes=None):
    paths, count, hops = limits
    return {
        "name": name, "family": family, "variant": variant, "exact_nodes": exact_nodes,
        "problem": {
            "problem": {"market": {"token_count": n, "pools": pools}, "objective": objective},
            "charges": charges,
            "limits": {"max_routes": paths, "max_pools": count, "max_hops_per_route": hops},
            "fee_funding": funding,
        },
    }


def small_cases():
    for i in range(8):
        pools = [pool(0, 1, 70 + i * 3, 100), pool(0, 1, 100, 105 + i * 4),
                 pool(0, 2, 125, 180), pool(2, 1, 100, 112)]
        cycles = [pool(0, 1, 120, 230 + i * 12), pool(1, 0, 150, 145),
                  pool(0, 2, 110, 152), pool(2, 0, 115, 105 + i * 3)]
        for label, charge in (("low", 1), ("high", 10)):
            for objective, market, limit, funding in (
                (swap(0, 1, 32 + i * 9, exact=i % 2 == 0), pools, (2, 4, 2),
                 {"kind": "separate", "budget": "50"}),
                (arbitrage(0, 25 + i * 2), cycles, (2, 4, 2), {"kind": "from_capital"}),
            ):
                name = f'{i}_{objective["kind"]}'
                charges = {"fixed_transaction": str(charge), "fixed_per_pool": str(charge),
                           "fixed_per_route": "1", "gas": gas(1, 100_000)}
                yield case(name, "small", label, 3, market, objective, charges, limit, funding, 200_000)
    # Mandatory input with insufficient fee funds distinguishes an absent plan from a zero score.
    yield case("unfunded", "small", "high", 2, [pool(0, 1, 100, 100)], swap(0, 1, 20),
               {"fixed_transaction": "5"}, (2, 2, 2), {"kind": "separate", "budget": "4"}, 100)


def scaled_cases(size):
    n = round(2 * math.sqrt(size))
    for seed in (202602, 202603, 202604):
        rng = Random(seed)
        pools = [pool(i, i + 1, 1_000_000, 1_000_000) for i in range(n - 1)]
        for _ in range(size - len(pools)):
            a, b = rng.sample(range(n), 2)
            amount = rng.randrange(50_000, 10_000_000)
            pools.append(pool(a, b, amount, amount * rng.randrange(960, 1041) // 1000))
        shifted = deepcopy(pools)
        for p in shifted[:5]:
            p["reserves"][1] = str(int(p["reserves"][1]) * 105 // 100)
        for state, market in (("base", pools), ("shifted", shifted)):
            for label, fixed, unit_price in (("low", 80, 1), ("high", 900, 40)):
                charges = {"fixed_transaction": str(fixed), "fixed_per_pool": str(fixed),
                           "fixed_per_route": str(fixed // 2), "gas": gas(unit_price, 10_000)}
                for objective, funding in (
                    (swap(0, 1, 850_000), {"kind": "separate", "budget": "200000"}),
                    (arbitrage(0, 200_000), {"kind": "from_capital"}),
                ):
                    suffix = f'{seed}_{objective["kind"]}'
                    yield case(suffix, f"scale_{size}", f"{state}_{label}", n, market,
                               objective, charges, (3, 8, 4), funding)


def historical_cases():
    source = Path(__file__).parent / "snapshots"
    for block in (19_000_100, 19_000_400):
        fixture = json.loads((source / f"ethereum-v2-{block}.json").read_text())
        if fixture["chain_id"] != 1 or fixture["block"] != block:
            raise ValueError(f"Unexpected chain or block in snapshot {block}")
        for p in fixture["pools"]:
            raw = p["raw_get_reserves"]
            if [int(raw[i:i + 64], 16) for i in (2, 66)] != list(map(int, p["reserves"])):
                raise ValueError(f"Reserve ABI differs from decoded reserves for {p['address']}")
        market = [pool(*p["tokens"], *p["reserves"], p["fee_bps"]) for p in fixture["pools"]]
        wei = int(fixture["base_fee_per_gas_wei"]) + 2_000_000_000
        usdc, weth = map(int, fixture["pools"][0]["reserves"])
        for i, amount in enumerate((5 * 10**15, 15 * 10**16, 10 * 10**18, 400 * 10**18)):
            yield case(f"swap_{i}", "historical", str(block), 3, market,
                       swap(2, 1, amount, exact=i != 0), {"gas": gas(wei * usdc, weth)},
                       (3, 4, 3), {"kind": "separate", "budget": str(1000 * 10**6)})
        for amount in (1, 100, 1000):
            yield case(f"arbitrage_{amount}", "historical", str(block), 3, market,
                       arbitrage(2, amount * 10**18), {"gas": gas(wei)}, (3, 4, 3),
                       {"kind": "from_capital"})


def prepare(root):
    for name in DATASETS:
        if name == "small":
            cases = small_cases()
        elif name == "historical":
            cases = historical_cases()
        else:
            cases = scaled_cases(int(name.split("_")[1]))
        (root / (name + ".json")).write_text(json.dumps(list(cases), separators=(",", ":")) + "\n")


def signed(value):
    magnitude = int(value["magnitude"], 0)
    return -magnitude if value["negative"] else magnitude


def net(r):
    return signed(r["net"]) if r is not None else None


def comparison(results, baseline):
    paired = [(net(r["cost_aware"]["best"]), net(r[baseline].get("best"))) for r in results]
    values = [(a, b) for a, b in paired if a is not None and b is not None]
    return {"paired": len(values), "wins": sum(a > b for a, b in values),
            "ties": sum(a == b for a, b in values), "losses": sum(a < b for a, b in values),
            "cost_aware_only": sum(a is not None and b is None for a, b in paired)}


def summarize(rows):
    exact_status = Counter(r["exact"]["status"] for r in rows if r["exact"])
    cost_aware = [r["cost_aware"] for r in rows]
    exact_comparable = exact_matches = 0
    exact_gaps = []
    numerical_inversions = 0
    net_to_gross_estimate = []
    net_to_integer_bound = []
    for row, run in zip(rows, cost_aware):
        value = net(run["best"])
        if value is None:
            continue
        integer_bound = signed(run["integer_upper_bound"])
        assert value <= integer_bound, row["name"]
        if integer_bound > 0:
            net_to_integer_bound.append(value / integer_bound)
        if row["exact"] and row["exact"]["status"] == "optimal":
            exact_value = net(row["exact"]["best"])
            assert value <= exact_value, row["name"]
            exact_comparable += 1
            exact_matches += value == exact_value
            if exact_value > 0:
                exact_gaps.append((exact_value - value) / exact_value * 10_000)
        if run["net_dual_estimate"]:
            numerical_inversions += value > run["net_dual_estimate"]["estimate"]
        if run["gross_dual"] and run["gross_dual"]["estimate"] > 0:
            net_to_gross_estimate.append(value / run["gross_dual"]["estimate"])
    scored = [r["best"] for r in cost_aware if r["best"] is not None]
    return {
        "cases": len(rows),
        "cost_aware_status": Counter(r["status"] for r in cost_aware),
        "verified": len(scored),
        "no_trade": sum(r["routes"] == 0 for r in scored),
        "negative_scores": sum(net(r) < 0 for r in scored),
        "pool_median": median(r["pools"] for r in scored) if scored else None,
        "route_median": median(r["routes"] for r in scored) if scored else None,
        "gas_units_median": median(int(r["charges"]["gas_units"], 0) for r in scored) if scored else None,
        "phase1_status": Counter(r["phase1"]["status"] for r in rows),
        "gross_repriced_status": Counter(r["gross_repriced"]["status"] for r in rows),
        "vs_phase1": comparison(rows, "phase1"),
        "vs_gross_repriced": comparison(rows, "gross_repriced"),
        "exact_status": exact_status,
        "exact_comparable": exact_comparable,
        "exact_matches": exact_matches,
        "exact_gap_bps_max_positive_optima": max(exact_gaps, default=None),
        "net_over_gross_dual_median": median(net_to_gross_estimate) if net_to_gross_estimate else None,
        "net_over_integer_bound_median": median(net_to_integer_bound) if net_to_integer_bound else None,
        "net_estimate_below_verified": numerical_inversions,
        **{f"{k}_median": median(r[k] for r in cost_aware)
           for k in ("dual_us", "search_and_build_us", "verify_us", "total_us")},
    }


def report(root):
    datasets = {}
    for name in DATASETS:
        rows = [json.loads(line) for line in (root / (name + ".jsonl")).read_text().splitlines()]
        datasets[name] = {
            "process_peak_rss_kib": int((root / (name + ".rss")).read_text()),
            "overall": summarize(rows),
            "groups": {
                f"{variant}_{kind}": summarize([r for r in rows if r["variant"] == variant and r["objective"] == kind])
                for variant, kind in sorted({(r["variant"], r["objective"]) for r in rows})
            },
        }
        if name == "small":
            cases = json.loads((root / "small.json").read_text())
            for case, row in zip(cases, rows, strict=True):
                expect = exact_net(case)
                actual = row["exact"]
                status = "infeasible" if expect is None else "optimal"
                if actual["status"] != status or net(actual["best"]) != expect:
                    raise ValueError(f"Integer reference differs for {case['name']} ({case['variant']})")
            datasets[name]["independent_integer_matches"] = len(cases)
    print(json.dumps(datasets, indent=2, allow_nan=False))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("command", choices=("prepare", "report"))
    cli.add_argument("output", type=Path)
    args = cli.parse_args()
    {"prepare": prepare, "report": report}[args.command](args.output)
