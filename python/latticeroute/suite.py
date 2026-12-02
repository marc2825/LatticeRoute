"""Versioned benchmark suites and separate seed sources."""

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import random
import secrets

from . import _native

VERSION = 1
GENERATOR = "routeviz-synthetic-1"
SEED_PARTITION = 1 << 63
OBJECTIVES = ("swap_exact", "swap_at_most", "arbitrage")


def canonical(value) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode() + b"\n"


def digest(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


@dataclass(frozen=True)
class Case:
    id: str
    sha256: str
    payload: bytes


def sample_seeds(count: int, draw) -> list[int]:
    if not 0 < count <= SEED_PARTITION:
        raise ValueError("seed count must be positive and fit in the seed partition")
    seeds = dict.fromkeys(draw() for _ in range(count))
    while len(seeds) < count:
        seeds[draw()] = None
    return list(seeds)


def create_seed_file(path: Path, count: int) -> None:
    seeds = sample_seeds(count, lambda: SEED_PARTITION | secrets.randbits(63))
    with open(path, "xb", opener=lambda name, flags: os.open(name, flags, 0o600)) as file:
        file.write(canonical({"version": VERSION, "seeds": seeds}))


def evaluation_seeds(path: Path, count: int) -> list[int]:
    data = json.loads(path.read_bytes())
    if not isinstance(data, dict) or data.get("version") != VERSION:
        raise ValueError("unsupported evaluation seed file version")
    seeds = data.get("seeds")
    if (
        not isinstance(seeds, list)
        or len(seeds) != count
        or any(type(seed) is not int or not SEED_PARTITION <= seed < 2 * SEED_PARTITION for seed in seeds)
        or len(set(seeds)) != count
    ):
        raise ValueError(f"provide {count} distinct unsigned 64-bit seeds with bit 63 set")
    return seeds


def generate_suite(
    destination: Path,
    *,
    count: int,
    tokens: int,
    objective: str,
    costed: bool,
    seed: int | None,
    seed_file: Path | None,
) -> dict:
    if seed_file is None:
        base = 42 if seed is None else seed
        if not 0 <= base < SEED_PARTITION:
            raise ValueError("the development seed must be below 2**63")
        rng = random.Random(base)
        seeds = sample_seeds(count, lambda: rng.getrandbits(63))
        source = {"split": "development", "seed": base}
    else:
        if seed is not None:
            raise ValueError("use either a development seed or an evaluation seed file")
        seeds = evaluation_seeds(seed_file, count)
        source = {"split": "evaluation"}
    source.update({
        "generator": GENERATOR,
        "seeds_sha256": digest(canonical(seeds)),
        "tokens": tokens,
        "objective": objective,
        "costed": costed,
    })
    instances = []
    for index, case_seed in enumerate(seeds):
        kind = OBJECTIVES[index % len(OBJECTIVES)] if objective == "mixed" else objective
        instances.append(canonical(json.loads(_native.generate(case_seed, tokens, kind, costed))))
    return write_suite(destination, instances, source)


def write_suite(destination: Path, instances: list[bytes], source: dict) -> dict:
    if not instances:
        raise ValueError("a suite needs at least one instance")
    cases = []
    for index, payload in enumerate(instances):
        _native.upper_bound(payload.decode("utf-8"))
        cases.append({"id": f"{index:04d}", "sha256": digest(payload)})
    destination.mkdir()
    (destination / "instances").mkdir()
    for entry, payload in zip(cases, instances, strict=True):
        (destination / "instances" / f"{entry['id']}.json").write_bytes(payload)
    manifest = {"version": VERSION, "source": source, "cases": cases}
    (destination / "suite.json").write_bytes(canonical(manifest))
    return manifest


def load_suite(directory: Path) -> tuple[dict, list[Case]]:
    manifest = json.loads((directory / "suite.json").read_bytes())
    if not isinstance(manifest, dict) or manifest.get("version") != VERSION:
        raise ValueError("unsupported suite version")
    entries = manifest.get("cases")
    if not isinstance(entries, list) or not entries:
        raise ValueError("suite manifest has no cases")
    cases = []
    for index, entry in enumerate(entries):
        case_id = f"{index:04d}"
        if not isinstance(entry, dict) or entry.get("id") != case_id:
            raise ValueError(f"expected case {case_id}")
        payload = (directory / "instances" / f"{case_id}.json").read_bytes()
        sha256 = digest(payload)
        if sha256 != entry.get("sha256"):
            raise ValueError(f"instance {case_id} does not match the suite hash")
        cases.append(Case(case_id, sha256, payload))
    return manifest, cases
