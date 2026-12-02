"""Parent-linked market history on top of the chain-neutral Rust snapshots."""

from copy import deepcopy
from dataclasses import asdict, dataclass
from hashlib import sha256
import json
import os
from pathlib import Path
from tempfile import NamedTemporaryFile
from threading import Lock
from typing import Protocol

from . import MarketSearch, _native, market_apply, market_diff


@dataclass(frozen=True, slots=True)
class BlockHeader:
    height: int
    hash: str
    parent_hash: str

    def __post_init__(self):
        if type(self.height) is not int or self.height < 0:
            raise ValueError("invalid block height")
        if not all(isinstance(value, str) and value for value in (self.hash, self.parent_hash)) or self.hash == self.parent_hash:
            raise ValueError("invalid block hash or parent")


class BlockSource(Protocol):
    network: str

    def by_number(self, number: int | str) -> BlockHeader: ...
    def by_hash(self, block_hash: str) -> BlockHeader: ...
    def delta(self, header: BlockHeader, previous: dict) -> dict: ...


class HistoryUnavailable(ValueError):
    """The common ancestor predates the oldest retained block."""


class CanonicalChanged(ValueError):
    """The source changed the target block during the staged update."""


@dataclass(frozen=True, slots=True)
class Transition:
    previous: BlockHeader
    head: BlockHeader
    ancestor: BlockHeader
    removed: tuple[BlockHeader, ...]
    added: tuple[BlockHeader, ...]
    updated_pools: int
    deltas: tuple[dict, ...] = ()


@dataclass(frozen=True, slots=True)
class _Entry:
    header: BlockHeader
    undo: dict | None = None


def _checkpoint_bytes(value) -> bytes:
    return json.dumps(value, allow_nan=False, sort_keys=True, separators=(",", ":")).encode()


class MarketTracker:
    """Stage a canonical branch, then advance a persistent integer solver once."""

    def __init__(self, source: BlockSource, checkpoint: BlockHeader, snapshot: dict, *, history: int = 64):
        if type(history) is not int or history < 0 or not isinstance(source.network, str) or not source.network:
            raise ValueError("history must be nonnegative and the network must be named")
        self._source = source
        self._network = source.network
        if snapshot["revision"] != self.revision(checkpoint):
            raise ValueError("checkpoint and market revision disagree")
        self._snapshot = deepcopy(snapshot)
        self._search = MarketSearch(snapshot)
        self._history = [_Entry(checkpoint)]
        self._retain = history + 1
        self._lock = Lock()

    def revision(self, header: BlockHeader) -> str:
        return f"{self._network}:{header.hash}"

    @property
    def head(self) -> BlockHeader:
        with self._lock:
            return self._history[-1].header

    @property
    def snapshot(self) -> dict:
        with self._lock:
            return deepcopy(self._snapshot)

    def solve(self, request: dict, *, max_quotes: int | None = None, adaptive: bool = False) -> dict:
        with self._lock:
            return self._search.solve(request, max_quotes=max_quotes, adaptive=adaptive)

    def solve_for(self, request: dict, *, time_limit_ms: int, max_quotes: int | None = None) -> dict:
        with self._lock:
            return self._search.solve_for(request, time_limit_ms=time_limit_ms, max_quotes=max_quotes)

    def save(self, path):
        """Atomically replace a local checkpoint with the current snapshot and undo history."""
        path = Path(path)
        temporary = None
        with self._lock:
            state = {"version": 1, "network": self._network, "history": self._retain - 1,
                     "snapshot": self._snapshot, "entries": [asdict(entry) for entry in self._history]}
            checksum = sha256(_checkpoint_bytes(state)).hexdigest()
            try:
                with NamedTemporaryFile(dir=path.parent, prefix=f".{path.name}.", delete=False) as output:
                    temporary = Path(output.name)
                    output.write(_checkpoint_bytes({"state": state, "sha256": checksum}) + b"\n")
                    output.flush()
                    os.fsync(output.fileno())
                os.replace(temporary, path)
                if os.name == "posix":
                    directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        os.fsync(directory)
                    finally:
                        os.close(directory)
            finally:
                if temporary is not None:
                    temporary.unlink(missing_ok=True)

    @classmethod
    def load(cls, source: BlockSource, path):
        """Restore a checkpoint, validating all retained headers and inverse market deltas."""
        envelope = json.loads(Path(path).read_bytes())
        if not isinstance(envelope, dict) or set(envelope) != {"state", "sha256"}:
            raise ValueError("invalid checkpoint envelope")
        state = envelope["state"]
        if sha256(_checkpoint_bytes(state)).hexdigest() != envelope["sha256"]:
            raise ValueError("checkpoint checksum mismatch")
        if (not isinstance(state, dict) or set(state) != {"version", "network", "history", "snapshot", "entries"}
            or type(state["version"]) is not int or state["version"] != 1):
            raise ValueError("unsupported checkpoint format")
        if state["network"] != source.network:
            raise ValueError("checkpoint and block source belong to different networks")
        history, rows = state["history"], state["entries"]
        if type(history) is not int or history < 0 or not isinstance(rows, list) or not 1 <= len(rows) <= history + 1:
            raise ValueError("invalid checkpoint history length")
        entries = []
        for row in rows:
            if not isinstance(row, dict) or set(row) != {"header", "undo"}:
                raise ValueError("invalid checkpoint history entry")
            try:
                entries.append(_Entry(BlockHeader(**row["header"]), row["undo"]))
            except TypeError as error:
                raise ValueError("invalid checkpoint header") from error
        if entries[0].undo is not None or len({entry.header.hash for entry in entries}) != len(entries):
            raise ValueError("invalid checkpoint history anchor")
        snapshot = state["snapshot"]
        if not isinstance(snapshot, dict) or "revision" not in snapshot:
            raise ValueError("invalid checkpoint market snapshot")
        tracker = cls(source, entries[-1].header, snapshot, history=history)
        staged = tracker._snapshot
        for entry, parent in zip(reversed(entries[1:]), reversed(entries[:-1])):
            if entry.header.height != parent.header.height + 1 or entry.header.parent_hash != parent.header.hash:
                raise ValueError("checkpoint contains an inconsistent parent block")
            undo = entry.undo
            if (not isinstance(undo, dict) or undo.get("base_revision") != tracker.revision(entry.header)
                or undo.get("revision") != tracker.revision(parent.header)):
                raise ValueError("checkpoint inverse delta does not match its blocks")
            staged = market_apply(staged, undo)
        tracker._history = entries
        return tracker

    def sync(self, target: BlockHeader | None = None, *, source: BlockSource | None = None,
             record_deltas: bool = False) -> Transition:
        """Adopt the supplied canonical target or the source's latest block."""
        with self._lock:
            source = self._source if source is None else source
            if source.network != self._network:
                raise ValueError("block source is on another network")
            target = source.by_number("latest") if target is None else target
            previous = self._history[-1].header
            if target == previous:
                return Transition(previous, previous, previous, (), (), 0)
            ancestor_index, branch = self._locate(source, target)
            ancestor = self._history[ancestor_index].header
            entries = self._history[:ancestor_index + 1]
            discarded = list(reversed(self._history[ancestor_index + 1:]))
            staged = self._snapshot
            deltas = []
            for entry in discarded:
                staged = market_apply(staged, entry.undo)
            for block in branch:
                delta = source.delta(block, deepcopy(staged))
                if delta["base_revision"] != staged["revision"] or delta["revision"] != self.revision(block):
                    raise ValueError("source delta does not match the parent and child block")
                staged, undo = json.loads(_native.market_advance(
                    json.dumps(staged, allow_nan=False), json.dumps(delta, allow_nan=False),
                ))
                entries.append(_Entry(block, undo))
                if record_deltas:
                    deltas.append(deepcopy(delta))
            # A hash-pinned read can still become stale before the whole branch is ready.
            if source.by_number(target.height) != target:
                raise CanonicalChanged(f"canonical block changed at height {target.height}")
            combined = market_diff(self._snapshot, staged)
            retained = entries[-self._retain:]
            retained[0] = _Entry(retained[0].header)
            self._search.apply(combined)
            self._snapshot = staged
            self._history = retained
            return Transition(previous, target, ancestor, tuple(e.header for e in discarded),
                              tuple(branch), len(combined["updates"]), tuple(deltas))

    def _locate(self, source: BlockSource, target: BlockHeader) -> tuple[int, list[BlockHeader]]:
        known = {entry.header.hash: index for index, entry in enumerate(self._history)}
        earliest = self._history[0].header.height
        pending = []
        cursor = target
        while cursor.hash not in known:
            if cursor.height <= earliest:
                raise HistoryUnavailable(f"no common ancestor at or after retained height {earliest}")
            pending.append(cursor)
            parent_index = known.get(cursor.parent_hash)
            parent = (source.by_hash(cursor.parent_hash) if parent_index is None
                      else self._history[parent_index].header)
            if parent.hash != cursor.parent_hash or parent.height != cursor.height - 1:
                raise ValueError("source supplied an inconsistent parent block")
            cursor = parent
        index = known[cursor.hash]
        if self._history[index].header != cursor:
            raise ValueError("stored block header changed for the same hash")
        return index, list(reversed(pending))
