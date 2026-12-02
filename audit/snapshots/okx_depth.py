"""Normalize OKX's public spot books channel for the integer depth follower."""

from latticeroute.depth import DepthFeed

from kraken_book import decimal_parts

DEPTH = 400
# Verified against GET /api/v5/public/instruments for these two spot markets.
PRICE_DECIMALS = 2
BASE_DECIMALS = 6
QUOTE_DECIMALS = PRICE_DECIMALS + BASE_DECIMALS
INSTRUMENTS = ("ETH-USDT", "SOL-USDT")


def units(value, decimals):
    number, digits = decimal_parts(value, allow_zero=True)
    if digits > decimals:
        raise ValueError("public depth exceeds the instrument's configured precision")
    return number * 10 ** (decimals - digits)


def initial_pool(*, fee_bps=10):
    return {"kind": "order_book", "data": {"tokens": [0, 1], "balances": ["0x0", "0x0"],
            "book": {"base_lot": "0x1", "fee_bps": fee_bps, "bids": [], "asks": []}}}


def open_feed(instrument):
    if instrument not in INSTRUMENTS:
        raise ValueError("unknown OKX spot instrument")
    snapshot = {"revision": f"okx:{instrument}", "market": {"token_count": 2, "pools": [initial_pool()]}}
    return DepthFeed(snapshot, 0, depth=DEPTH)


def apply_message(feed, instrument, message):
    def levels(side):
        return [(units(price, PRICE_DECIMALS), units(size, BASE_DECIMALS))
                for price, size, _, _ in frame[side]]

    try:
        if message["arg"] != {"channel": "books", "instId": instrument} or len(message["data"]) != 1:
            raise ValueError("unexpected OKX market or depth channel")
        frame = message["data"][0]
        bids, asks = levels("bids"), levels("asks")
        if message["action"] == "snapshot" and frame["prevSeqId"] == -1:
            return feed.replace(frame["seqId"], bids, asks)
        if message["action"] == "update":
            return feed.update(frame["prevSeqId"], frame["seqId"], bids, asks)
        raise ValueError("unexpected OKX depth action")
    except (KeyError, TypeError, ValueError):
        feed.invalidate()
        raise
