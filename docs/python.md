# Python package

The `latticeroute` package wraps the Rust core through a compiled extension module. It uses the same versioned JSON documents as the CLI. [Format](format.md)

## Installation

Build a local wheel from the repository root. The package requires CPython 3.10 or later and is tested on Linux with CPython 3.10 and 3.12.

```bash
python3 -m venv .venv
.venv/bin/python -m pip install maturin==1.10.2
.venv/bin/maturin build --locked --release --compatibility linux -i .venv/bin/python
.venv/bin/python -m pip install --no-deps target/wheels/latticeroute-*.whl
```

## Solving and judging

```python
import latticeroute

instance = latticeroute.generate(42, tokens=12, objective="swap_exact")
submission = latticeroute.solve(instance, "hybrid")
verdict = latticeroute.judge(instance, submission)
bound = latticeroute.upper_bound(instance)
```

Every function takes and returns JSON-compatible dictionaries. Amounts are strings. `solve` accepts any name from `latticeroute.solvers()`. A submission carries no score, and `judge` computes the score by replaying the plan. `upper_bound` is a conservative integer bound on the score from the reserves or custody in the snapshot. `generate` builds a synthetic instance with the vendored RouteViz pool generator. [Built-in solvers](../README.md#built-in-solvers)

`market_diff(before, after)` computes a revision-checked delta between two snapshots with the same pool IDs, and `market_apply(snapshot, delta)` returns the advanced snapshot. Use the returned `market` in a `market` problem to solve or judge it.

## Market search sessions

`MarketSearch` holds a snapshot, its connection graph, integer quotes at the current pool states, and the last plan that passed the independent judge.

```python
search = latticeroute.MarketSearch(before)
request = {key: value for key, value in instance["problem"]["data"].items() if key != "market"}
initial = search.solve(request)
undo = search.apply(latticeroute.market_diff(before, after))
current = search.solve(request)
search.apply(undo)
```

`apply` invalidates the quotes of the changed pools, keeps the rest, and returns the inverse delta for rollback. `solve` returns the search and verification times, the quote and cache-hit counts, and `best.plan` with `best.evaluation` when it finds a candidate. Wrap `best.plan` as a `costed` plan to submit it elsewhere. The session returns the retained candidate for the same request and revision when it is better than a new search.

`solve_for` runs the mixed search in stages under a cooperative deadline. Each stage keeps the best candidate that finished verification before the cutoff, and `status` distinguishes `time_limit`, `quote_limit`, and whether a candidate exists. Enforce hard limits on input parsing or a running replay with a process deadline.

```python
run = search.solve_for(request, time_limit_ms=5, max_quotes=12_000)
candidate = run["best"]
```

## Following block history

`latticeroute.follow.MarketTracker` follows parent-linked market revisions. Implement `BlockSource` with a `network` name and `by_number`, `by_hash`, and `delta`, then pass the checkpoint header and its snapshot. The snapshot revision has the form `NETWORK:BLOCK_HASH`.

```python
from latticeroute.follow import BlockHeader, MarketTracker

tracker = MarketTracker(source, BlockHeader(height, block_hash, parent_hash), snapshot, history=64)
transition = tracker.sync()
result = tracker.solve(request)
```

`sync` adopts the source's latest block or a given target. It finds the common ancestor within the retained history, rolls back the abandoned branch, applies the new branch, and confirms the target is still canonical before advancing the solver once. The returned `Transition` lists the removed and added blocks and the number of updated pools. `HistoryUnavailable` means the fork is older than the retained history. The tracker keeps its previous state, and you can restart it from a new checkpoint.

`save(path)` writes the head, the current snapshot, and the retained inverse deltas to one versioned JSON file. It replaces the file atomically and syncs the directory on POSIX. `MarketTracker.load(source, path)` checks the checksum, network, and parent links and replays the retained history through the Rust model before restoring. Use one tracker process per checkpoint file.

The read-only Ethereum adapter `audit/snapshots/follow_eth.py` implements `BlockSource` for the six bundled pools. It selects changed pools from block-hash log filters and reads state with block-hash `eth_call` and `requireCanonical`. [Market fixtures](../audit/snapshots/README.md)

These commands read a public archive RPC. The second and third create a checkpoint file and resume from it.

```bash
.venv/bin/python audit/snapshots/follow_eth.py 19000100 --to-block 19000104 --batch 1
.venv/bin/python audit/snapshots/follow_eth.py 19000100 --to-block 19000101 --state checkpoint.json
.venv/bin/python audit/snapshots/follow_eth.py --to-block 19000102 --state checkpoint.json --verify-every 1
```

| Option | Effect |
| --- | --- |
| `--to-block N` or `--poll SECONDS` | Follow to a fixed height or poll the latest head |
| `--state PATH` | Resume from and update a checkpoint file |
| `--rpc URL`, `--fallback-rpc URL` | Primary and backup HTTPS archive endpoints |
| `--verify-every N` | Compare the delta with a full state read at heights that are multiples of `N` |
| `--record-deltas` | Emit the checked forward delta of each adopted block |
| `--history N`, `--batch N` | Retained rollback depth and blocks per forward step |

The CLI writes the first checkpoint, then one JSON line for each head change with the adopted and removed blocks and the new snapshot. `audit/live_replay.py` replays such a recording and checks each state digest. [Reproduction guide](../audit/README.md#prediction-settlement-and-live-market-replay)

## Sequenced order books

`latticeroute.depth.DepthFeed` maintains one `order_book` pool of a mixed-market snapshot from a sequenced L2 feed.

```python
from latticeroute.depth import DepthFeed

feed = DepthFeed(snapshot, pool=0, depth=20)
feed.replace(10, [(10, 10)], [(12, 10)])
delta = feed.update(10, 11, [(10, 0), (11, 6)], [])
result = feed.solve(request)
```

Levels are `(price, lots)` integer pairs in the units of the snapshot's book. `replace(sequence, bids, asks)` installs a full book. `update(previous, sequence, bids, asks)` applies absolute sizes, and zero lots removes a level. The feed accepts an update whose `previous` equals the last applied sequence, even when the sequence advances by more than one. The feed computes the custody needed for the displayed depth and applies each change through the Rust delta checks. After a sequence gap, a reset, or a crossed book, `snapshot` and `solve` raise `DepthUnavailable` until the next successful `replace`. Call `invalidate()` when the transport disconnects.

`audit/snapshots/okx_depth.py` converts OKX books to these integer units, and `audit/snapshots/follow_okx.py` combines two instruments after a reconnection only when both have fresh snapshots. [Market fixtures](../audit/snapshots/README.md#okx-sequenced-order-books)
