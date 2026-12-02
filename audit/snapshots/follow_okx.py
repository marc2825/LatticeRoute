"""Validate the two public books from one connection before combining their market state."""

import argparse
from collections import Counter
import gzip
import json
from pathlib import Path

from latticeroute.depth import DepthUnavailable

from okx_depth import INSTRUMENTS, apply_message, open_feed
from synthetic_books import okx_reconnect


class BookGroup:
    def __init__(self, *, max_skew_ms=250, max_age_ms=1000, max_future_ms=250):
        if min(max_skew_ms, max_age_ms, max_future_ms) < 0:
            raise ValueError("book timestamp limits must be nonnegative")
        self.max_skew_ms = max_skew_ms
        self.max_age_ms = max_age_ms
        self.max_future_ms = max_future_ms
        self.feeds = {instrument: open_feed(instrument) for instrument in INSTRUMENTS}
        self.generation = 0
        self.connected = False
        self.timestamps = {}

    def _invalidate(self):
        self.timestamps.clear()
        for feed in self.feeds.values():
            feed.invalidate()

    def apply(self, record):
        event = record["type"]
        generation = record["generation"]
        if event == "connect":
            if type(generation) is not int or generation <= self.generation:
                raise ValueError("connection generation must advance")
            self.generation = generation
            self.connected = True
            self._invalidate()
            return
        if not self.connected or generation != self.generation:
            raise ValueError("record belongs to an inactive connection")
        if event == "disconnect":
            self.connected = False
            self._invalidate()
            return
        if event != "book":
            raise ValueError("unknown book stream event")
        feed = None
        try:
            frame = record["frame"]
            instrument = frame["arg"]["instId"]
            feed = self.feeds[instrument]
            stamp = int(frame["data"][0]["ts"])
            if stamp < self.timestamps.get(instrument, 0):
                raise ValueError("book timestamp regressed within a connection")
            if frame["action"] == "snapshot" and feed.sequence is not None:
                raise ValueError("a second snapshot needs a new connection")
            apply_message(feed, instrument, frame)
            self.timestamps[instrument] = stamp
        except (IndexError, KeyError, TypeError, ValueError):
            if feed is None:
                self._invalidate()
            else:
                feed.invalidate()
                self.timestamps.pop(instrument, None)
            raise

    def snapshot(self, *, now_ms):
        if not self.connected or len(self.timestamps) != len(self.feeds):
            raise DepthUnavailable("waiting for both books in the current connection")
        earliest = min(self.timestamps.values())
        latest = max(self.timestamps.values())
        if latest - earliest > self.max_skew_ms:
            raise DepthUnavailable("book timestamps are too far apart")
        if now_ms - earliest > self.max_age_ms or latest - now_ms > self.max_future_ms:
            raise DepthUnavailable("book timestamps are outside the freshness window")
        revisions, pools = [], []
        for token, feed in enumerate(self.feeds.values()):
            snapshot = feed.snapshot
            revisions.append(snapshot["revision"])
            pool = snapshot["market"]["pools"][0]
            pool["data"]["tokens"] = [token, len(self.feeds)]
            pools.append(pool)
        return {"revision": "|".join(revisions), "market": {"token_count": len(self.feeds) + 1, "pools": pools}}


def records(path=None):
    if path is None:
        return okx_reconnect()
    with gzip.open(path, "rt", encoding="utf-8") as handle:
        return [json.loads(line) for line in handle]


def replay(log, *, max_skew_ms=250, max_age_ms=1000, max_future_ms=250):
    source, *events = log
    if source["type"] != "source" or tuple(source["instruments"]) != INSTRUMENTS:
        raise ValueError("unexpected stream instruments")
    group = BookGroup(max_skew_ms=max_skew_ms, max_age_ms=max_age_ms, max_future_ms=max_future_ms)
    counts = Counter()
    connected = set()
    alignment = set()
    recovered_ms = None
    observed_skews = []
    future_offsets = []
    lost_at = None
    for event in events:
        group.apply(event)
        if event["type"] == "connect":
            connected.add(event["generation"])
        if event["type"] == "disconnect" and event["reason"] == "test_disconnect":
            lost_at = event["received_ms"]
        if len(group.timestamps) == len(group.feeds):
            observed_skews.append(max(group.timestamps.values()) - min(group.timestamps.values()))
            future_offsets.append(max(group.timestamps.values()) - event["received_ms"])
        try:
            group.snapshot(now_ms=event["received_ms"])
        except DepthUnavailable as error:
            counts[str(error)] += 1
        else:
            counts["aligned"] += 1
            alignment.add(event["generation"])
            if lost_at is not None and recovered_ms is None:
                recovered_ms = event["received_ms"] - lost_at
    return {"connections": len(connected), "aligned_generations": len(alignment), "events": len(events),
            "forced_disconnect_to_aligned_ms": recovered_ms, "outcomes": dict(counts),
            "largest_observed_skew_ms": max(observed_skews, default=None),
            "largest_observed_future_offset_ms": max(future_offsets, default=None)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", nargs="?", type=Path, help="replay this gzip archive instead of the synthetic fixture")
    parser.add_argument("--max-future-ms", type=int, default=250)
    args = parser.parse_args()
    print(json.dumps(replay(records(args.archive), max_future_ms=args.max_future_ms), indent=2, sort_keys=True))
