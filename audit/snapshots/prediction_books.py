"""Capture and normalize public fee-free binary order books for offline evaluation."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from fractions import Fraction
import gzip
import json
from math import ceil
from subprocess import check_output
from time import time_ns
from urllib.parse import urlencode

from synthetic_books import prediction_archive

GAMMA = "https://gamma-api.polymarket.com/markets"
CLOB = "https://clob.polymarket.com"
SCALE = 1_000_000


def public_json(url, payload=None):
    args = ["curl", "--fail", "--silent", "--show-error", "--proto", "=https",
            "--max-time", "20", "--retry", "1"]
    if payload is not None:
        args += ["--header", "Content-Type: application/json", "--data-binary", json.dumps(payload)]
    return json.loads(check_output([*args, "--", url]))


def market_tokens(market):
    if (market["feesEnabled"] is not False or market["negRisk"] is not False
        or market["acceptingOrders"] is not True or market["closed"] is not False):
        raise ValueError(f"market {market['id']} is outside the fee-free binary sample")
    tokens = json.loads(market["clobTokenIds"])
    if (json.loads(market["outcomes"]) != ["Yes", "No"] or len(tokens) != 2
        or len(set(tokens)) != 2 or not all(isinstance(token, str) and token.isascii() and token.isdecimal() for token in tokens)):
        raise ValueError("expected one binary complete set with two distinct token IDs")
    return tokens


def capture(ids):
    if not ids or len(set(ids)) != len(ids) or not all(i.isascii() and i.isdecimal() for i in ids):
        raise ValueError("provide distinct numeric market IDs")

    def metadata(market_id):
        raw = public_json(f"{GAMMA}/{market_id}")
        fields = ("id", "conditionId", "outcomes", "clobTokenIds", "feesEnabled", "negRisk", "acceptingOrders", "closed")
        return {key: raw[key] for key in fields}

    def fee(token):
        return public_json(f"{CLOB}/fee-rate?" + urlencode({"token_id": token}))["base_fee"]

    with ThreadPoolExecutor(max_workers=4) as workers:
        markets = list(workers.map(metadata, ids))
        tokens = [token for market in markets for token in market_tokens(market)]
        fees = dict(zip(tokens, workers.map(fee, tokens), strict=True))
    sent = time_ns() // 1_000_000
    books = public_json(f"{CLOB}/books", [{"token_id": token} for token in tokens])
    received = time_ns() // 1_000_000
    return {"version": 1, "gamma": GAMMA, "books_endpoint": f"{CLOB}/books", "fee_endpoint": f"{CLOB}/fee-rate",
            "requested_ms": sent, "received_ms": received, "markets": markets, "fees": fees, "books": books}


def load(path=None):
    if path is None:
        return prediction_archive()
    with gzip.open(path, "rt", encoding="utf-8") as handle:
        return json.load(handle)


def normalize(archive, *, max_skew_ms=1000, max_age_ms=30_000):
    if archive["version"] != 1 or max_skew_ms < 0 or max_age_ms < 0:
        raise ValueError("invalid prediction book archive or timestamp limits")
    by_asset = {row["asset_id"]: row for row in archive["books"]}
    if len(by_asset) != len(archive["books"]):
        raise ValueError("duplicate book asset ID")
    for market in archive["markets"]:
        assets = market_tokens(market)
        books = [by_asset[asset] for asset in assets]
        if any(row["market"] != market["conditionId"] or row["neg_risk"] is not False for row in books):
            raise ValueError("book does not belong to the captured condition")
        if any(archive["fees"][asset] != 0 for asset in assets):
            raise ValueError("price-dependent venue fees are outside the normalization")
        stamps = [int(row["timestamp"]) for row in books]
        skew = max(stamps) - min(stamps)
        oldest = archive["received_ms"] - min(stamps)
        if skew > max_skew_ms or oldest > max_age_ms or max(stamps) > archive["received_ms"] + max_skew_ms:
            raise ValueError(f"book timestamps outside the configured window for market {market['id']}")

        # Use a common lot at least as large as both venue minimum sizes, rounded
        # to whole shares so quoted cash fits the collateral micros at every tick.
        minimum = max(Fraction(str(row["min_order_size"])) for row in books)
        whole_shares = ceil(minimum)
        if whole_shares <= 0:
            raise ValueError("public book minimum size must be positive")
        base_lot = whole_shares * SCALE
        pools, modeled_supply = [], 0
        dropped = Fraction(0)
        for outcome, raw in enumerate(books, 1):
            sides = {}
            for name in ("bids", "asks"):
                levels = {}
                for level in raw[name]:
                    price = Fraction(level["price"])
                    size = Fraction(level["size"])
                    if not 0 < price < 1 or size <= 0:
                        raise ValueError("invalid displayed price or size")
                    quote = price * base_lot
                    if quote.denominator != 1:
                        raise ValueError("displayed price does not fit the collateral denomination")
                    levels[int(quote)] = levels.get(int(quote), Fraction(0)) + size
                rows = [(price, size // whole_shares) for price, size in sorted(levels.items(), reverse=name == "bids")]
                dropped += sum(levels[price] - lots * whole_shares for price, lots in rows)
                sides[name] = [{"price": str(price), "lots": str(lots)} for price, lots in rows if lots]
            base = sum(int(row["lots"]) for row in sides["asks"]) * base_lot
            quote = sum(int(row["price"]) * int(row["lots"]) for row in sides["bids"])
            modeled_supply = max(modeled_supply, base)
            pools.append({"kind": "order_book", "data": {"tokens": [outcome, 0],
                          "balances": [str(base), str(quote)],
                          "book": {"base_lot": str(base_lot), "fee_bps": 0, **sides}}})
        condition = {"collateral": 0, "outcomes": [1, 2], "outstanding": [str(modeled_supply)] * 2,
                     "locked_collateral": str(modeled_supply)}
        yield {"id": market["id"], "skew_ms": skew, "maximum_age_ms": oldest,
               "base_lot": base_lot, "discarded_shares": str(dropped),
               "market": {"token_count": 3, "pools": pools}, "condition": condition}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", nargs="+", metavar="MARKET_ID")
    args = parser.parse_args()
    result = list(normalize(load())) if args.capture is None else capture(args.capture)
    print(json.dumps(result, indent=2, sort_keys=True))
