"""Apply sequence-linked L2 market data to a mixed-market search session."""

from copy import deepcopy
from threading import Lock
from uuid import uuid4

from . import MarketSearch, market_diff


class DepthUnavailable(ValueError):
    """A full snapshot is required before the book can be used."""


class DepthGap(DepthUnavailable):
    """The book sequence was interrupted or reset."""


def _edit(previous, levels, *, descending, limit, snapshot=False):
    prices = previous.copy()
    seen = set()
    for price, lots in levels:
        if (type(price) is not int or price <= 0 or price in seen
            or type(lots) is not int or lots < 0 or (snapshot and lots == 0)):
            raise ValueError("invalid or repeated depth level")
        seen.add(price)
        if lots:
            prices[price] = lots
        else:
            prices.pop(price, None)
    return dict(sorted(prices.items(), reverse=descending)[:limit])


class DepthFeed:
    """Maintain one displayed order book in a validated mixed market."""

    def __init__(self, snapshot: dict, pool: int, *, depth: int):
        if type(depth) is not int or depth <= 0:
            raise ValueError("depth must be a positive level count")
        pools = snapshot["market"]["pools"]
        if type(pool) is not int or not 0 <= pool < len(pools) or pools[pool]["kind"] != "order_book":
            raise ValueError("feed pool must identify an order book")
        self._snapshot = deepcopy(snapshot)
        self._search = MarketSearch(self._snapshot)
        self._revision = f"{self._search.revision}:depth:{pool}:{uuid4().hex}"
        lot = self._snapshot["market"]["pools"][pool]["data"]["book"]["base_lot"]
        self._base_lot = int(lot, 16 if lot.lower().startswith("0x") else 10) if isinstance(lot, str) else int(lot)
        self._pool = pool
        self._limit = depth
        self._generation = 0
        self._sequence = None
        self._bids, self._asks = {}, {}
        self._lock = Lock()

    @property
    def sequence(self) -> int | None:
        with self._lock:
            return self._sequence

    def invalidate(self):
        """Require a new snapshot after a disconnect or malformed venue frame."""
        with self._lock:
            self._sequence = None

    def _require_snapshot(self):
        if self._sequence is None:
            raise DepthUnavailable("order book is waiting for a full snapshot")

    @property
    def snapshot(self) -> dict:
        with self._lock:
            self._require_snapshot()
            return deepcopy(self._snapshot)

    def solve(self, request: dict, *, max_quotes: int | None = None, adaptive: bool = False) -> dict:
        with self._lock:
            self._require_snapshot()
            return self._search.solve(request, max_quotes=max_quotes, adaptive=adaptive)

    def solve_for(self, request: dict, *, time_limit_ms: int, max_quotes: int | None = None) -> dict:
        with self._lock:
            self._require_snapshot()
            return self._search.solve_for(request, time_limit_ms=time_limit_ms, max_quotes=max_quotes)

    def replace(self, sequence: int, bids, asks) -> dict:
        """Install a full snapshot from a new subscription."""
        with self._lock:
            self._sequence = None
            if type(sequence) is not int or sequence < 0:
                raise ValueError("invalid snapshot sequence")
            buy = _edit({}, bids, descending=True, limit=self._limit, snapshot=True)
            sell = _edit({}, asks, descending=False, limit=self._limit, snapshot=True)
            return self._apply(sequence, buy, sell)

    def update(self, previous: int, sequence: int, bids, asks) -> dict | None:
        """Apply absolute level sizes. Zero lots removes a level."""
        with self._lock:
            self._require_snapshot()
            current = self._sequence
            try:
                if type(previous) is not int or type(sequence) is not int or previous != current or sequence < current:
                    raise DepthGap(f"expected previous sequence {current}, received {previous} then {sequence}")
                if sequence == current:
                    if tuple(bids) or tuple(asks):
                        raise DepthGap("same-sequence message changed the book")
                    return None
                buy = _edit(self._bids, bids, descending=True, limit=self._limit)
                sell = _edit(self._asks, asks, descending=False, limit=self._limit)
                return self._apply(sequence, buy, sell)
            except (ValueError, TypeError):
                self._sequence = None
                raise

    def _apply(self, sequence, bids, asks):
        market = self._snapshot["market"]
        pools = market["pools"].copy()
        original = pools[self._pool]["data"]
        book = original["book"]

        def levels(side):
            return [{"price": hex(price), "lots": hex(size)} for price, size in side.items()]

        base = self._base_lot * sum(asks.values())
        quote = sum(price * size for price, size in bids.items())
        data = {**original, "balances": [hex(base), hex(quote)],
                "book": {**book, "bids": levels(bids), "asks": levels(asks)}}
        pools[self._pool] = {"kind": "order_book", "data": data}
        generation = self._generation + 1
        revision = f"{self._revision}:{generation}"
        after = {"revision": revision, "market": {**market, "pools": pools}}
        delta = market_diff(self._snapshot, after)
        self._search.apply(delta)
        self._snapshot = after
        self._generation = generation
        self._sequence = sequence
        self._bids, self._asks = bids, asks
        return delta
