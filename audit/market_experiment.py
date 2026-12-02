"""Verify archived V3 quotes and prepare paired historical and synthetic market cases."""

import argparse
from copy import deepcopy
import json
from pathlib import Path
from statistics import median

from cost_experiment import gas, swap
from snapshots.capture_eth_v2 import BLOCKS
from snapshots.eth_market import abi_words, mixed_snapshot, ordered_pools

FIXTURES = Path(__file__).parent / "snapshots"


def load_markets():
    result = []
    layout = None
    for block in BLOCKS:
        v2 = json.loads((FIXTURES / f"ethereum-v2-{block}.json").read_bytes())
        v3 = json.loads((FIXTURES / f"ethereum-v3-{block}.json").read_bytes())
        snapshot = mixed_snapshot(v2, v3)
        current_layout = ([p["address"] for p in ordered_pools(v2)], [p["address"] for p in ordered_pools(v3)])
        if layout is not None and layout != current_layout:
            raise ValueError("snapshot pool identities changed")
        layout = current_layout
        result.append((v2, v3, snapshot))
    return result


def instance(market, token_in, token_out, amount, charges=None):
    return {"version": 1, "problem": {"kind": "market", "data": {
        "market": market,
        "objective": swap(token_in, token_out, amount),
        "limits": {"max_routes": 1, "max_pools": 1, "max_hops_per_route": 1},
        "charges": charges or {},
    }}}


def quote_plan(token, amount):
    return {"version": 1, "proposal": {"status": "candidate", "plan": {"kind": "costed", "data": {
        "routes": [{"swaps": [{"pool": 0, "token_in": token, "amount_in": str(amount)}]}],
    }}}}


def verify_quotes(judge, datasets):
    rows = []
    for v2, v3, snapshot in datasets:
        for index, upstream in enumerate(ordered_pools(v3), start=len(v2["pools"])):
            pool = snapshot["market"]["pools"][index]
            market = {"token_count": snapshot["market"]["token_count"], "pools": [pool]}
            for order in upstream["quotes"]:
                source = order["token_in"]
                target = next(token for token in pool["data"]["tokens"] if token != source)
                amount = int(order["amount_in"])
                label = f"{v3['block']}/{upstream['address']}/{source}/{amount}"
                verdict = judge(instance(market, source, target, amount), quote_plan(source, amount))
                if verdict["status"] != "verified":
                    raise ValueError(f"{label}: {verdict}")
                state = verdict["evaluation"]["data"]
                gross = state["gross"]
                expected, price, crossed, _ = abi_words(order["raw"], 4)
                actual = int(gross["score"]["output"], 16)
                end_price = int(state["concentrated_states"][0]["state"]["sqrt_price_x96"], 16)
                if (actual, end_price) != (expected, price):
                    raise ValueError(f"{label}: replay {(actual, end_price)} != QuoterV2 {(expected, price)}")
                rows.append({
                    "case": label, "reference_output": str(expected), "sqrt_price_x96_after": str(price),
                    "latticeroute_ticks_crossed": state["initialized_ticks_crossed"],
                    "quoter_counter": crossed,
                })
    return rows


def write_json(path, value):
    path.write_text(json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n")


def prepare(destination):
    import latticeroute

    datasets = load_markets()
    before, after = [item[2] for item in datasets]
    delta = latticeroute.market_diff(before, after)
    applied = latticeroute.market_apply(before, delta)
    if applied != after:
        raise ValueError("delta did not rebuild the captured market")
    datasets[1] = (*datasets[1][:2], applied)
    references = verify_quotes(latticeroute.judge, datasets)
    cases = []
    for v2, v3, snapshot in datasets:
        actual = snapshot["market"]
        flat = deepcopy(actual)
        for pool in flat["pools"]:
            if pool["kind"] == "concentrated":
                pool["data"]["window"]["ticks"] = []
        by_address = {pool["address"]: pool for pool in v2["pools"]}
        reserve_usdc, reserve_weth = map(int, by_address["0xb4e16d0168e52d35cacd2c6185b44281ec28c9dc"]["reserves"])
        wei = int(v3["base_fee_per_gas_wei"]) + 2_000_000_000
        for item in v3["pools"][0]["quotes"]:
            source = item["token_in"]
            target = 2 if source == 1 else 1
            amount = int(item["amount_in"])
            schedule = gas(wei * reserve_usdc, reserve_weth) if target == 1 else gas(wei)
            name = f"{v3['block']}-{source}-{amount}"
            for family, market in (("historical", actual), ("synthetic_flat", flat)):
                cases.append({"name": name, "family": family,
                              "instance": instance(market, source, target, amount, {"gas": schedule})})

    destination.mkdir()
    for filename, data in (("before", before), ("after", after), ("delta", delta),
                           ("references", references), ("cases", cases)):
        write_json(destination / f"{filename}.json", data)
    instances = destination / "instances"
    instances.mkdir()
    for index, case in enumerate(cases):
        write_json(instances / f"{index:03d}.json", case["instance"])
    print(f"{len(references)} quotes match QuoterV2, {len(cases)} paired market instances")


def report(directory):
    cases = json.loads((directory / "cases.json").read_bytes())
    native = [json.loads(row) for row in (directory / "native.jsonl").read_bytes().splitlines()]
    processes = [json.loads(row) for row in (directory / "run" / "results.jsonl").read_bytes().splitlines()]
    manifest = json.loads((directory / "run" / "run.json").read_bytes())
    references = json.loads((directory / "references.json").read_bytes())
    delta = json.loads((directory / "delta.json").read_bytes())
    groups = {"historical": [], "synthetic_flat": []}
    for index, (case, rust, run) in enumerate(zip(cases, native, processes, strict=True)):
        if (case["name"], case["family"]) != (rust["name"], rust["family"]) or run["case"] != f"{index:04d}":
            raise ValueError("benchmark case order shifted")
        if rust["status"] != run["status"]:
            raise ValueError("native and subprocess solver status differ")
        if rust["status"] == "verified":
            net = int(rust["net"]["magnitude"], 16) * (-1 if rust["net"]["negative"] else 1)
            if net != int(run["score"]) or rust["ticks_crossed"] != run["initialized_ticks_crossed"]:
                raise ValueError("native and subprocess verdict differ")
        groups[case["family"]].append((rust, run))

    stats = {}
    for family, rows in groups.items():
        verified = [rust for rust, _ in rows if rust["status"] == "verified"]
        stats[family] = {
            "cases": len(rows), "verified": len(verified), "repetitions_per_case": native[0]["repetitions"],
            "median_native_solve_ns": median(rust["solve_ns_median"] for rust, _ in rows),
            "median_native_judge_ns": median(rust["judge_ns_median"] for rust in verified),
            "median_subprocess_solve_ns": median(run["solver_wall_ns"] for _, run in rows),
            "median_subprocess_judge_ns": median(run["judge_wall_ns"] for _, run in rows if run["judge_wall_ns"] is not None),
            "median_solver_peak_rss_kib": median(run["peak_rss_kib"] for _, run in rows if run["peak_rss_kib"] is not None),
            "total_initialized_ticks_crossed": sum(rust["ticks_crossed"] for rust in verified),
        }
    comparisons = {"both_verified": 0, "historical_more": 0, "same_output": 0, "synthetic_more": 0, "different_pool": 0}
    largest = 0.0
    for (historical, _), (synthetic, _) in zip(groups["historical"], groups["synthetic_flat"], strict=True):
        if historical["name"] != synthetic["name"]:
            raise ValueError("historical and synthetic order pairing shifted")
        if historical["status"] == synthetic["status"] == "verified":
            real = int(historical["gross"]["output"], 16)
            flat = int(synthetic["gross"]["output"], 16)
            comparisons["both_verified"] += 1
            comparisons["different_pool"] += historical["pool"] != synthetic["pool"]
            comparisons["historical_more" if real > flat else "synthetic_more" if real < flat else "same_output"] += 1
            largest = max(largest, abs(real - flat) * 10_000 / real)
    windows = [update["change"]["window"] for update in delta["updates"] if "window" in update["change"]]
    return {
        "blocks": list(BLOCKS),
        "reference_quotes": len(references),
        "reference_max_ticks_crossed": max(row["latticeroute_ticks_crossed"] for row in references),
        "delta": {
            "updated_pools": len(delta["updates"]),
            "tick_upserts": sum(len(window.get("upsert", [])) for window in windows),
            "tick_removals": sum(len(window.get("remove", [])) for window in windows),
            "window_replacements": sum(window["kind"] == "replace" for window in windows),
            "snapshot_json_bytes": (directory / "after.json").stat().st_size,
            "delta_json_bytes": (directory / "delta.json").stat().st_size,
        },
        "paired_outputs": {**comparisons, "max_absolute_difference_bps_of_historical": round(largest, 4)},
        "performance": stats,
        "subprocess_settings": {"time_limit_ms": manifest["time_limit_ms"], "jobs": manifest["jobs"], "platform": manifest["platform"]},
        "results_sha256": manifest["results_sha256"],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("prepare", "report"))
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    if options.command == "prepare":
        prepare(options.output)
    else:
        print(json.dumps(report(options.output), indent=2, sort_keys=True))
