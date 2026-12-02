"""Capture hash-pinned Ethereum V3 pool state and deployed QuoterV2 responses."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from capture_eth_v2 import RPC, TOKENS, read, rpc_source
from eth_market import abi_words, decode_v3_pool, quantity, signed

POOLS = (
    ("0x88e6a0c2ddd26feeb64f039a2c41296fcb3f5640", 500),
    ("0x8ad599c3a0ff1de082011efddc58f1908eb6e6d8", 3000),
)
TOKEN_IDS = (1, 2)
TICK_LENS = "0xbfd8137f7d1516d3ea5ca83523914859ec47f573"
QUOTER_V2 = "0x61ffe014ba17989e743c5f6cb21bf9697530b21e"
ORDERS = {
    1: (100 * 10**6, 10_000 * 10**6, 250_000 * 10**6, 3_000_000 * 10**6),
    2: (10**17, 10 * 10**18, 150 * 10**18, 1000 * 10**18),
}


def encode(value):
    number = int(value, 16) if isinstance(value, str) else value
    return f"{number % (1 << 256):064x}"


def capture_balances(call, address):
    return [call(TOKENS[token][1], "70a08231", address) for token in TOKEN_IDS]


def capture_state(call, address, fee, radius):
    raw = {
        "address": address,
        "tokens": [call(address, selector) for selector in ("0dfe1681", "d21220a7")],
        "fee": call(address, "ddca3f43"),
        "tick_spacing": call(address, "d0c93a7c"),
        "slot0": call(address, "3850c7bd"),
        "liquidity": call(address, "1a686502"),
        "balances": capture_balances(call, address),
    }
    spacing = quantity(abi_words(raw["tick_spacing"], 1)[0], 24)
    tick = signed(abi_words(raw["slot0"], 7)[1], 24)
    if spacing == 0 or abi_words(raw["fee"], 1)[0] != fee:
        raise ValueError(f"unexpected tier for {address}")
    center = tick // spacing // 256
    first = max((-887272 // spacing) // 256, center - radius)
    last = min((887272 // spacing) // 256, center + radius)
    raw["tick_words"] = [
        {"index": word, "bitmap": call(address, "5339c296", word),
         "lens": call(TICK_LENS, "351fb478", address, word)}
        for word in range(first, last + 1)
    ]
    return raw


def capture_pool(call, address, fee, radius):
    raw = capture_state(call, address, fee, radius)
    quotes = []
    for token_in in TOKEN_IDS:
        token_out = next(token for token in TOKEN_IDS if token != token_in)
        for amount in ORDERS[token_in]:
            quote = call(QUOTER_V2, "c6a5026a", TOKENS[token_in][1], TOKENS[token_out][1], amount, fee, 0)
            abi_words(quote, 4)
            quotes.append({"token_in": token_in, "amount_in": str(amount), "raw": quote})
    raw["quotes"] = quotes
    decode_v3_pool(raw, [token[1] for token in TOKENS])
    return raw


def capture(block, rpc, radius):
    if block < 0 or radius < 0:
        raise ValueError("block and tick-word radius must be nonnegative")
    source = rpc_source(rpc)
    if int(read("eth_chainId", [], rpc), 16) != 1:
        raise ValueError("expected Ethereum mainnet")
    header = read("eth_getBlockByNumber", [hex(block), False], rpc)
    if int(header["number"], 16) != block:
        raise ValueError(f"expected block {block}, got {header['number']}")
    block_parameter = {"blockHash": header["hash"], "requireCanonical": True}

    def call(address, selector, *args):
        data = "0x" + selector + "".join(map(encode, args))
        return read("eth_call", [{"to": address, "data": data}, block_parameter], rpc).lower()

    with ThreadPoolExecutor(max_workers=len(POOLS)) as workers:
        captures = [workers.submit(capture_pool, call, address, fee, radius) for address, fee in POOLS]
        pools = [item.result() for item in captures]
    return {
        "version": 1,
        "chain_id": 1,
        "source": source,
        "block": block,
        "hash": header["hash"],
        "timestamp": int(header["timestamp"], 16),
        "base_fee_per_gas_wei": str(int(header["baseFeePerGas"], 16)),
        "tokens": [{"symbol": symbol, "address": address, "decimals": decimals}
                   for symbol, address, decimals in TOKENS],
        "tick_lens": TICK_LENS,
        "quoter_v2": QUOTER_V2,
        "pools": pools,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("block", type=int)
    parser.add_argument("--rpc", default=RPC)
    parser.add_argument("--radius", type=int, default=1)
    options = parser.parse_args()
    print(json.dumps(capture(options.block, options.rpc, options.radius), indent=2))
