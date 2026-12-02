"""Offline decoding of captured Ethereum snapshots to LatticeRoute state."""

import argparse
import json
from pathlib import Path
import re


def abi_words(data, count=None):
    if not isinstance(data, str) or not re.fullmatch(r"0x(?:[0-9a-fA-F]{64})*", data):
        raise ValueError("invalid ABI words")
    words = [int(data[index:index + 64], 16) for index in range(2, len(data), 64)]
    if count is not None and len(words) != count:
        raise ValueError(f"expected {count} ABI words, got {len(words)}")
    return words


def quantity(word, bits):
    if not 0 <= word < 1 << bits:
        raise ValueError(f"ABI value exceeds uint{bits}")
    return word


def signed(word, bits):
    value = word - (1 << 256) if word >> 255 else word
    if not -(1 << (bits - 1)) <= value < (1 << (bits - 1)):
        raise ValueError(f"ABI value exceeds int{bits}")
    return value


def decode_v3_pool(raw, addresses):
    tokens = [addresses.index(f"0x{quantity(abi_words(token, 1)[0], 160):040x}") for token in raw["tokens"]]
    fee = quantity(abi_words(raw["fee"], 1)[0], 24)
    spacing = signed(abi_words(raw["tick_spacing"], 1)[0], 24)
    slot = abi_words(raw["slot0"], 7)
    price, current = quantity(slot[0], 160), signed(slot[1], 24)
    liquidity = quantity(abi_words(raw["liquidity"], 1)[0], 128)
    if len(tokens) != 2 or tokens[0] == tokens[1] or not (0 < spacing < 16384 and 0 <= fee < 10**6):
        raise ValueError("invalid pool token or tier metadata")
    balances = [hex(abi_words(balance, 1)[0]) for balance in raw["balances"]]
    if len(balances) != 2:
        raise ValueError("expected two pool token balances")
    words = raw["tick_words"]
    if not words:
        raise ValueError("empty tick-word snapshot")
    first, last = words[0]["index"], words[-1]["index"]
    if [word["index"] for word in words] != list(range(first, last + 1)) or not first <= current // spacing // 256 <= last:
        raise ValueError("tick words must cover the current tick without gaps")
    ticks = []
    for word in words:
        bitmap = abi_words(word["bitmap"], 1)[0]
        lens = abi_words(word["lens"])
        count = bitmap.bit_count()
        if len(lens) != 2 + 3 * count or lens[:2] != [32, count]:
            raise ValueError("invalid TickLens response length")
        expected = [(word["index"] * 256 + bit) * spacing for bit in range(256) if bitmap >> bit & 1]
        decoded = []
        for offset in range(2, len(lens), 3):
            tick = signed(lens[offset], 24)
            net = signed(lens[offset + 1], 128)
            gross = quantity(lens[offset + 2], 128)
            if not -887272 <= tick <= 887272 or not 0 < gross or abs(net) > gross:
                raise ValueError("invalid initialized tick liquidity")
            decoded.append({"index": tick, "liquidity_net": str(net)})
        decoded.sort(key=lambda item: item["index"])
        if [tick["index"] for tick in decoded] != expected:
            raise ValueError("TickLens ticks disagree with the pool bitmap")
        ticks.extend(decoded)
    return {
        "kind": "concentrated",
        "data": {
            "tokens": tokens, "fee_ppm": fee, "tick_spacing": spacing,
            "state": {"sqrt_price_x96": hex(price), "tick": current, "liquidity": hex(liquidity), "balances": balances},
            "window": {"first_word": first, "last_word": last, "ticks": ticks},
        },
    }


def mixed_snapshot(v2, v3):
    if (
        v3.get("version") != 1 or v2["chain_id"] != v3["chain_id"] or v3["chain_id"] != 1
        or v2["block"] != v3["block"] or v2["hash"] != v3["hash"]
        or not re.fullmatch(r"0x[0-9a-f]{64}", v3["hash"])
        or v2["tokens"] != v3["tokens"] or v2["base_fee_per_gas_wei"] != v3["base_fee_per_gas_wei"]
    ):
        raise ValueError("inconsistent V2 and V3 snapshot headers")
    addresses = [token["address"].lower() for token in v3["tokens"]]
    if len(set(addresses)) != len(addresses):
        raise ValueError("duplicate token address")
    pools = [decode_v2_pool(pool) for pool in ordered_pools(v2)]
    pools.extend(decode_v3_pool(pool, addresses) for pool in ordered_pools(v3))
    return {"revision": f"ethereum:1:{v3['hash']}", "market": {"token_count": len(addresses), "pools": pools}}


def decode_v2_pool(pool):
    reserves = [str(quantity(word, 112)) for word in abi_words(pool["raw_get_reserves"], 3)[:2]]
    if reserves != pool["reserves"]:
        raise ValueError("decoded V2 reserves disagree with the snapshot")
    return {"kind": "constant_product", "data": {
        "tokens": pool["tokens"], "reserves": [hex(int(amount)) for amount in reserves], "fee_bps": pool["fee_bps"],
    }}


def ordered_pools(snapshot):
    pools = sorted(snapshot["pools"], key=lambda pool: pool["address"].lower())
    addresses = [pool["address"].lower() for pool in pools]
    if len(set(addresses)) != len(addresses) or any(not re.fullmatch(r"0x[0-9a-f]{40}", address) for address in addresses):
        raise ValueError("invalid or duplicate pool address")
    return pools


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("v2", type=Path)
    parser.add_argument("v3", type=Path)
    options = parser.parse_args()
    print(json.dumps(mixed_snapshot(json.loads(options.v2.read_bytes()), json.loads(options.v3.read_bytes())), indent=2))
