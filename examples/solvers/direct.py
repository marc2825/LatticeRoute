"""Example external solver using only Python's standard library."""

import json
import sys

MAX_AMOUNT = (1 << 256) - 1


def amount(value):
    if isinstance(value, str):
        return int(value, 16 if value.lower().startswith("0x") else 10)
    return int(value)


def direct_cost(problem):
    charges = problem.get("charges", {})
    fixed = sum(amount(charges.get(key, 0)) for key in ("fixed_transaction", "fixed_per_pool", "fixed_per_route"))
    gas = charges.get("gas")
    if gas is None:
        return fixed
    units = sum(gas.get(key, 0) for key in ("base_units", "per_pool_units", "per_route_units", "per_swap_units"))
    denominator = amount(gas["price_denominator"])
    return fixed + (units * amount(gas["price_numerator"]) + denominator - 1) // denominator


def solve(instance):
    kind = instance["problem"]["kind"]
    payload = instance["problem"]["data"]
    costed = kind in {"costed", "market"}
    problem = payload["problem"] if kind == "costed" else payload
    objective = problem["objective"]

    def candidate(swaps):
        plan = {"swaps": swaps}
        data = {"routes": [plan] if swaps else []} if costed else plan
        return {"status": "candidate", "plan": {"kind": "costed" if costed else "standard", "data": data}}

    if objective["kind"] == "arbitrage":
        return candidate([])
    mode, value = next(iter(objective["input"].items()))
    budget = amount(value)
    if not budget:
        return candidate([])
    empty = candidate([]) if mode == "at_most" else {"status": "no_candidate"}
    cost = 0
    if costed:
        limits = payload["limits"]
        if min(limits["max_routes"], limits["max_pools"], limits["max_hops_per_route"]) == 0:
            return empty
        cost = direct_cost(payload)
        if cost > amount(payload.get("fee_funding", {}).get("budget", MAX_AMOUNT)):
            return empty

    token_in = objective["token_in"]
    token_out = objective["token_out"]
    best_score = 0 if mode == "at_most" else None
    best = empty
    for pool_id, pool in enumerate(problem["market"]["pools"]):
        if kind == "market":
            if pool["kind"] != "constant_product":
                continue
            pool = pool["data"]
        if set(pool["tokens"]) != {token_in, token_out}:
            continue
        side = pool["tokens"].index(token_in)
        reserve_in = amount(pool["reserves"][side])
        reserve_out = amount(pool["reserves"][1 - side])
        spend = min(budget, MAX_AMOUNT - reserve_in)
        if not spend or (mode == "exact" and spend != budget):
            continue
        effective = spend * (10_000 - pool["fee_bps"])
        out = effective * reserve_out // (10_000 * reserve_in + effective)
        if out and (best_score is None or out - cost > best_score):
            best_score = out - cost
            best = candidate([{"pool": pool_id, "token_in": token_in, "amount_in": str(spend)}])
    return best


if __name__ == "__main__":
    instance = json.load(sys.stdin)
    if instance["version"] != 1:
        raise SystemExit("unsupported LatticeRoute protocol version")
    print(json.dumps({"version": 1, "proposal": solve(instance)}))
