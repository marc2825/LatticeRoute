"""Decode the archived public ETH/USD L2 responses using integer units."""

import argparse
import json
from pathlib import Path
import re


def decimal_parts(value, *, allow_zero=False):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value):
        raise ValueError("invalid public depth decimal")
    whole, _, fraction = value.partition(".")
    fraction = fraction.rstrip("0")
    digits = len(fraction)
    units = int(whole + fraction)
    if units == 0 and not allow_zero:
        raise ValueError("public depth values must be positive")
    return units, digits


def levels(raw):
    if not isinstance(raw, list):
        raise ValueError("invalid public depth levels")
    return [(decimal_parts(price), decimal_parts(size)) for price, size, _ in raw]


def decode_archive(archive, *, fee_bps=10):
    if archive["version"] != 1 or not 0 <= fee_bps < 10_000:
        raise ValueError("unsupported archive version or modeled fee")
    frames = []
    for capture in archive["captures"]:
        response = capture["response"]
        if response["error"] or set(response["result"]) != {"XETHZUSD"}:
            raise ValueError("expected a successful ETH/USD depth response")
        book = response["result"]["XETHZUSD"]
        frames.append((capture["retrieved_utc"], levels(book["bids"]), levels(book["asks"])))
    sizes = [entry for _, bids, asks in frames for entry in bids + asks]
    price_digits = max(price[1] for price, _ in sizes)
    base_digits = max(size[1] for _, size in sizes)

    def convert(raw):
        return [
            {"price": hex(price * 10 ** (price_digits - p)), "lots": hex(size * 10 ** (base_digits - q))}
            for (price, p), (size, q) in raw
        ]

    snapshots = []
    for stamp, bids, asks in frames:
        buy, sell = convert(bids), convert(asks)
        base = sum(int(level["lots"], 16) for level in sell)
        quote = sum(int(level["price"], 16) * int(level["lots"], 16) for level in buy)
        snapshots.append({"revision": f"kraken:ETHUSD:{stamp}", "market": {"token_count": 2, "pools": [
            {"kind": "order_book", "data": {"tokens": [0, 1], "balances": [hex(base), hex(quote)],
             "book": {"base_lot": "0x1", "fee_bps": fee_bps, "bids": buy, "asks": sell}}},
        ]}})
    return {"base_decimals": base_digits, "quote_decimals": price_digits + base_digits, "snapshots": snapshots}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    args = parser.parse_args()
    print(json.dumps(decode_archive(json.loads(args.archive.read_bytes())), indent=2))
