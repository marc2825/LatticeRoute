"""Deterministic fixtures for the exchange adapters, with invented book levels and IDs."""

import json


def price(cents):
    return f"{cents // 100}.{cents % 100:02d}"


def kraken_archive():
    captures = []
    for minute, center in enumerate((8100, 9700)):
        book = {
            "bids": [[price(center - 2 * offset), "0.375", 1000 + minute] for offset in range(1, 21)],
            "asks": [[price(center + 3 * offset), "0.625", 1000 + minute] for offset in range(1, 21)],
        }
        captures.append({"retrieved_utc": f"2000-01-01T00:0{minute}:00Z",
                         "response": {"error": [], "result": {"XETHZUSD": book}}})
    return {"version": 1, "captures": captures}


def okx_frame(instrument, sequence, stamp, bids, asks, *, snapshot=False):
    return {"arg": {"channel": "books", "instId": instrument},
            "action": "snapshot" if snapshot else "update",
            "data": [{"seqId": sequence, "prevSeqId": -1 if snapshot else sequence - 1,
                      "ts": str(stamp), "bids": bids, "asks": asks}]}


def okx_books(center, offset):
    bids = [[price(center - i), str(2 + offset if i == 1 else 2), "0", "1"] for i in range(1, 25)]
    asks = [[price(center + i), "3", "0", "1"] for i in range(1, 25)]
    return bids, asks


def okx_archives():
    captures = []
    for instrument, center in (("ETH-USDT", 7310), ("SOL-USDT", 2580)):
        def snapshot(offset):
            bids, asks = okx_books(center, offset)
            return okx_frame(instrument, 100 + offset, 1000 + offset * 10, bids, asks, snapshot=True)

        updates = [okx_frame(instrument, 100 + offset, 1000 + offset * 10,
                             [[price(center - 1), str(2 + offset), "0", "1"]], [])
                   for offset in range(1, 9)]
        captures.append({"version": 1, "instrument": instrument,
                         "streams": [[snapshot(0), *updates], [snapshot(2), *updates[2:]]]})
    return {"version": 1, "captures": captures}


def okx_reconnect():
    instruments = ["ETH-USDT", "SOL-USDT"]
    frames = [{"type": "source", "generation": 0, "received_ms": 999, "instruments": instruments}]

    def record(kind, generation, received, **data):
        frames.append({"type": kind, "generation": generation, "received_ms": received, **data})

    for generation, start in ((1, 1000), (2, 2000)):
        record("connect", generation, start)
        for i, (instrument, center) in enumerate(zip(instruments, (7310, 2580), strict=True), 1):
            bids, asks = okx_books(center, 0)
            frame = okx_frame(instrument, 20, start, bids, asks, snapshot=True)
            record("book", generation, start + i, frame=frame)
        for i, (instrument, center) in enumerate(zip(instruments, (7310, 2580), strict=True), 1):
            frame = okx_frame(instrument, 21, start + 630 + i, [[price(center - 1), "7", "0", "1"]], [])
            record("book", generation, start + 50 + i, frame=frame)
        record("disconnect", generation, start + 101, reason="test_disconnect" if generation == 1 else "duration")
    return frames


def prediction_archive():
    markets, books, fees = [], [], {}
    values = [((30, 41), (47, 55)), ((55, 59), (51, 55)),
              ((20, 27), (60, 75)), ((33, 36), (60, 74))]
    for i, outcomes in enumerate(values, 1):
        condition = f"0x{i:064x}"
        assets = [str(100 * i + 1), str(100 * i + 2)]
        markets.append({"id": str(i), "conditionId": condition, "outcomes": json.dumps(["Yes", "No"]),
                        "clobTokenIds": json.dumps(assets), "feesEnabled": False, "negRisk": False,
                        "acceptingOrders": True, "closed": False})
        for asset, (bid, ask) in zip(assets, outcomes, strict=True):
            fees[asset] = 0
            books.append({"market": condition, "asset_id": asset, "timestamp": "1000", "neg_risk": False,
                          "min_order_size": "5", "bids": [{"price": price(bid), "size": "10.25"},
                                                          {"price": price(bid - 2), "size": "25"}],
                          "asks": [{"price": price(ask), "size": "10.75"},
                                   {"price": price(ask + 1), "size": "25"}]})
    return {"version": 1, "received_ms": 14_000, "markets": markets, "fees": fees, "books": books}
