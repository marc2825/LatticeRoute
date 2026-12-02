"""Stress-test complete-set plans with simulated price-dependent fees per lot."""

from copy import deepcopy
from decimal import Decimal, ROUND_HALF_UP, localcontext

import latticeroute as lr

from orderbook_experiment import book
from phase9_experiment import prediction_cases
from prediction_experiment import execution_cost, market_case
from search_experiment import integer, net

QUANTUM = 10  # collateral micros
RATES_BPS = (0, 100, 500, 700)


def integer_fee(lot, price, rate_bps):
    denominator = 10_000 * lot * QUANTUM
    numerator = rate_bps * price * (lot - price)
    return ((numerator + denominator // 2) // denominator) * QUANTUM


def adjusted_books(case, rate_bps):
    adjusted = deepcopy(case)
    for pool in adjusted["problem"]["data"]["market"]["pools"]:
        depth = pool["data"]["book"]
        lot = integer(depth["base_lot"])
        for side, sign in (("asks", 1), ("bids", -1)):
            for level in depth[side]:
                price = integer(level["price"])
                if not 0 < price < lot:
                    raise ValueError("the experiment needs a price strictly between 0 and 1")
                level["price"] = str(price + sign * integer_fee(lot, price, rate_bps))
    return adjusted


def decimal_fee(lot, price, rate_bps):
    with localcontext() as ctx:
        ctx.prec = 50
        probability = Decimal(price) / lot
        collateral_fee = Decimal(lot) * (Decimal(rate_bps) / 10_000) * probability * (1 - probability)
        return int((collateral_fee / QUANTUM).quantize(Decimal(1), rounding=ROUND_HALF_UP)) * QUANTUM


def reference_fills(problem, action, rate_bps):
    """Enumerate affordable, equal-lot plans from the unmodified bids and asks."""
    side = "asks" if action == "merge" else "bids"
    books = [pool["data"]["book"] for pool in problem["market"]["pools"]]
    lot = integer(books[0]["base_lot"])
    capital = integer(problem["objective"]["capital"])
    cost = execution_cost(problem, len(books), len(books), action)
    remaining = capital - cost
    # Truncate the independent prefixes to the most lots that initial funding can support.
    depth = min(sum(integer(level["lots"]) for level in entry[side]) for entry in books)
    if action == "split":
        depth = min(depth, remaining // lot)
    else:
        first_price = sum(integer(entry[side][0]["price"]) for entry in books if entry[side])
        if depth > 0:
            depth = min(depth, remaining // first_price)
    if depth <= 0:
        return {}
    prices = []
    fees = []
    for entry in books:
        value_prefix, fee_prefix = [0], [0]
        for level in entry[side]:
            price = integer(level["price"])
            fee = decimal_fee(lot, price, rate_bps)
            for _ in range(min(integer(level["lots"]), depth + 1 - len(value_prefix))):
                value_prefix.append(value_prefix[-1] + price)
                fee_prefix.append(fee_prefix[-1] + fee)
            if len(value_prefix) > depth:
                break
        prices.append(value_prefix)
        fees.append(fee_prefix)
    results = {}
    for lots in range(1, depth + 1):
        quantity = lots * lot
        gross = sum(prefix[lots] for prefix in prices)
        fee = sum(prefix[lots] for prefix in fees)
        if action == "merge" and gross + fee > remaining:
            break
        delta = quantity - gross if action == "merge" else gross - quantity
        results[action, quantity] = (delta - fee - cost, fee)
    return results


def cases():
    for label, case in prediction_cases():
        if label.startswith("synthetic-board-"):
            yield label, case
    for label, quotes in [
        ("narrow-buy", [(480_000, 490_000), (480_000, 490_000)]),
        ("narrow-sell", [(510_000, 520_000), (510_000, 520_000)]),
        ("edge-buy", [(10_000, 20_000), (950_000, 960_000)]),
        ("wide-buy", [(440_000, 450_000), (440_000, 450_000)]),
    ]:
        pools = []
        for outcome, (bid, ask) in enumerate(quotes, 1):
            pool = book(1_000_000, 0, [(bid, 3), (bid - 5000, 5)], [(ask, 3), (ask + 5000, 5)])
            pool["data"]["tokens"] = [outcome, 0]
            pools.append(pool)
        case = market_case(2, pools, 10_000_000, 20_000)
        condition = case["problem"]["data"]["condition"]
        condition["outstanding"] = ["8000000", "8000000"]
        condition["locked_collateral"] = "8000000"
        yield label, case


def run():
    rows = []
    for label, case in cases():
        selection = None
        problem = case["problem"]["data"]
        for rate in RATES_BPS:
            priced = adjusted_books(case, rate)
            proposal = lr.solve(priced, "prediction-complete-set")
            verdict = lr.judge(priced, proposal)
            if verdict["status"] != "verified":
                raise ValueError(f"fee-adjusted candidate rejected at {label}")
            score = net(verdict["score"])
            steps = proposal["proposal"]["plan"]["data"]["steps"]
            plan = next(
                ((step["kind"], integer(step["data"]["amount"])) for step in steps
                 if step["kind"] in ("merge", "split")),
                ("none", 0),
            )
            fills = {("none", 0): (0, 0)}
            for action in ("merge", "split"):
                fills.update(reference_fills(problem, action, rate))
            if score != max(value[0] for value in fills.values()) or fills[plan][0] != score:
                raise ValueError(f"fee-adjusted score differs from independent enumeration at {label}")
            if rate == 0:
                selection = plan
            original = fills.get(selection)
            rows.append({
                "case": label, "fee_rate_bps": rate, "action": plan[0], "outcome_quantity": plan[1],
                "net_collateral_micros": score, "modeled_fee_micros": fills[plan][1],
                "fee_blind_quantity_feasible": original is not None,
                "fee_blind_plan_net_micros": original[0] if original is not None else None,
            })
    return rows
