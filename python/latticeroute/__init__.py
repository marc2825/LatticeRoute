"""Trade routing, integer replay, and benchmark instances."""

import json

from . import _native

VERSION = _native.VERSION


def solve(instance: dict, solver: str, *, exact_nodes: int = _native.DEFAULT_EXACT_NODES) -> dict:
    """Return a solver submission for an instance."""
    return json.loads(_native.solve(json.dumps(instance, allow_nan=False), solver, exact_nodes))


def judge(instance: dict, submission: dict) -> dict:
    """Replay a submission and compute its score using integer arithmetic."""
    return json.loads(_native.judge(json.dumps(instance, allow_nan=False), json.dumps(submission, allow_nan=False)))


def upper_bound(instance: dict) -> dict:
    """Return a conservative integer upper bound in the settlement token's base units."""
    return json.loads(_native.upper_bound(json.dumps(instance, allow_nan=False)))


def market_diff(before: dict, after: dict) -> dict:
    """Compute a revision-checked pool and tick delta."""
    return json.loads(_native.market_diff(json.dumps(before, allow_nan=False), json.dumps(after, allow_nan=False)))


def market_apply(snapshot: dict, delta: dict) -> dict:
    """Validate a delta and return the advanced market snapshot."""
    return json.loads(_native.market_apply(json.dumps(snapshot, allow_nan=False), json.dumps(delta, allow_nan=False)))


class MarketSearch:
    """Search a market across revisions while reusing unaffected pool quotes."""

    def __init__(self, snapshot: dict):
        self._session = _native.MarketSearch(json.dumps(snapshot, allow_nan=False))

    @property
    def revision(self) -> str:
        return self._session.revision

    def solve(self, request: dict, *, max_quotes: int | None = None, adaptive: bool = False) -> dict:
        """Return search timings and the independently verified plan, if found."""
        return json.loads(self._session.solve(json.dumps(request, allow_nan=False), max_quotes, adaptive))

    def apply(self, delta: dict) -> dict:
        """Apply a revision-checked delta and return its inverse for rollback."""
        return json.loads(self._session.apply(json.dumps(delta, allow_nan=False)))

    def solve_for(self, request: dict, *, time_limit_ms: int, max_quotes: int | None = None) -> dict:
        """Stop the mixed search cooperatively and return its best verified plan and score."""
        return json.loads(self._session.solve_for(json.dumps(request, allow_nan=False), time_limit_ms, max_quotes))


def generate(seed: int, *, tokens: int = 12, objective: str = "swap_exact", costed: bool = True) -> dict:
    """Generate an instance from a seed using the vendored RouteViz pool generator."""
    return json.loads(_native.generate(seed, tokens, objective, costed))


def solvers() -> list[str]:
    """List the built-in solver names."""
    return _native.solvers()
