"""Independent integer enumeration for the Phase 2 small benchmark cases."""

from itertools import product


def exact_net(case):
    envelope = case["problem"]
    problem = envelope["problem"]
    pools = problem["market"]["pools"]
    limits = envelope["limits"]
    objective = problem["objective"]
    arbitrage = objective["kind"] == "arbitrage"
    if arbitrage:
        source = target = objective["token"]
        capital = int(objective["capital"])
        exact_input = False
    else:
        source, target = objective["token_in"], objective["token_out"]
        mode, amount = next(iter(objective["input"].items()))
        capital, exact_input = int(amount), mode == "exact"
    funding = envelope["fee_funding"]
    fees_from_capital = funding["kind"] == "from_capital"
    fees_available = capital if fees_from_capital else int(funding["budget"])
    starting_reserves = [list(map(int, p["reserves"])) for p in pools]
    best = None if exact_input and capital else 0
    routes = list(paths(pools, source, target, limits["max_hops_per_route"]))

    def search_sizes(order, index, cash, received, reserves, start, fee):
        nonlocal best
        last = index + 1 == len(order)
        amounts = (cash,) if last and exact_input else range(1, cash + 1)
        for amount in amounts:
            if amount == 0:
                continue
            updated = [r.copy() for r in reserves]
            output = replay_route(pools, order[index], updated, amount)
            if output == 0:
                continue
            if arbitrage:
                ending_cash, ending_received = cash - amount + output, 0
            else:
                ending_cash, ending_received = cash - amount, received + output
            if last:
                score = (ending_cash - start if arbitrage else ending_received) - fee
                if best is None or score > best:
                    best = score
            else:
                search_sizes(order, index + 1, ending_cash, ending_received, updated, start, fee)

    for count in range(1, limits["max_routes"] + 1):
        for order in product(routes, repeat=count):
            used = {i for route in order for i, _ in route}
            if len(used) > limits["max_pools"]:
                continue
            fee = total_charge(envelope["charges"], order, len(used))
            if fee <= fees_available:
                start = capital - fee if fees_from_capital else capital
                search_sizes(order, 0, start, 0, starting_reserves, start, fee)
    return best


def paths(pools, source, target, max_hops):
    def extend(token, route, tokens, used):
        if len(route) == max_hops:
            return
        for index, pool in enumerate(pools):
            if index in used or token not in pool["tokens"]:
                continue
            side = pool["tokens"].index(token)
            dest = pool["tokens"][1 - side]
            candidate = route + [(index, side)]
            if dest == target:
                yield candidate
            elif dest not in tokens:
                yield from extend(dest, candidate, tokens | {dest}, used | {index})

    return extend(source, [], {source}, set())


def replay_route(pools, route, reserves, amount):
    for index, side in route:
        incoming, outgoing = reserves[index][side], reserves[index][1 - side]
        effective = amount * (10_000 - pools[index]["fee_bps"])
        output = effective * outgoing // (10_000 * incoming + effective)
        if output == 0:
            return 0
        reserves[index][side] += amount
        reserves[index][1 - side] -= output
        amount = output
    return amount


def total_charge(charges, order, pools):
    fee = (int(charges.get("fixed_transaction", 0))
           + len(order) * int(charges.get("fixed_per_route", 0))
           + pools * int(charges.get("fixed_per_pool", 0)))
    if "gas" in charges:
        gas = charges["gas"]
        units = (gas.get("base_units", 0) + pools * gas.get("per_pool_units", 0)
                 + len(order) * gas.get("per_route_units", 0)
                 + sum(map(len, order)) * gas.get("per_swap_units", 0))
        fee += -(-units * int(gas["price_numerator"]) // int(gas["price_denominator"]))
    return fee
