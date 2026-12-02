# Benchmarks and external solvers

`latticeroute-bench` runs built-in and external solvers as separate processes on the same instances, judges every submission with the independent evaluator, and compares paired results. It is installed with the Python package and requires Linux and GNU time at `/usr/bin/time`. [Installation](python.md#installation)

## Suites

```bash
mkdir -p benchmarks/results
.venv/bin/latticeroute-bench generate benchmarks/results/dev --count 24 --tokens 12 --seed 42
```

`generate` creates a new directory with a manifest and one versioned instance per case. The default suite cycles through exact-input swaps, at-most-input swaps, and arbitrage with execution costs. `--objective` fixes one objective, and `--standard` omits execution costs. `pack SUITE INSTANCE ...` builds a suite from existing instance files, such as markets built from archived snapshots. The manifest records the SHA-256 of every instance, and the solver receives only the instance JSON on stdin.

Development suites draw seeds from the lower half of the 64-bit range. For an independent evaluation, `seeds` draws random seeds from the upper half into a new file with mode 0600. The suite records only the SHA-256 of the seed list, so the evaluator keeps the seed file and the suite.

```bash
.venv/bin/latticeroute-bench seeds /path/to/evaluation-seeds.json --count 24
.venv/bin/latticeroute-bench generate benchmarks/results/evaluation \
  --count 24 --tokens 12 --seed-file /path/to/evaluation-seeds.json
```

The cost experiment's historical cases can be packed in the same way.

```bash
PYTHONPATH=audit .venv/bin/python - <<'PY'
import json
from pathlib import Path
from cost_experiment import historical_cases

root = Path("benchmarks/results/historical-inputs")
root.mkdir()
for index, case in enumerate(historical_cases()):
    instance = {"version": 1, "problem": {"kind": "costed", "data": case["problem"]}}
    path = root / f"{index:02d}-{case['variant']}-{case['name']}.json"
    path.write_text(json.dumps(instance, sort_keys=True, separators=(",", ":")) + "\n")
PY
.venv/bin/latticeroute-bench pack benchmarks/results/historical benchmarks/results/historical-inputs/*.json
```

## Running solvers

Each `--solver` takes a name and the command as a JSON array. Use absolute paths for file arguments other than the executable.

```bash
direct_cmd=$(.venv/bin/python - "$PWD/examples/solvers/direct.py" <<'PY'
import json
import sys
print(json.dumps([sys.executable, sys.argv[1]]))
PY
)
.venv/bin/latticeroute-bench run benchmarks/results/dev benchmarks/results/dev-run \
  --solver hybrid '["target/release/latticeroute","solve","--solver","hybrid"]' \
  --solver gross-first '["target/release/latticeroute","solve","--solver","gross-first"]' \
  --solver direct "$direct_cmd" --time-ms 2000 --jobs 4
.venv/bin/latticeroute-bench compare benchmarks/results/dev-run hybrid benchmarks/results/dev-run gross-first
```

Each attempt starts in a fresh working directory with a minimal environment and a new process group. The runner kills the process group at the deadline, keeps up to 8 MiB of stdout and the first 16 KiB of stderr, and measures peak RSS with GNU time. Solver commands run with the caller's privileges, so run untrusted solvers in a container or under a separate account. [Security policy](../SECURITY.md#trust-model)

## Results

`run.json` records the suite manifest, the commands, the limits, the platform, and the SHA-256 of `results.jsonl`. Each line of `results.jsonl` records the case, the instance hash, the status, the solver's wall time including process startup, the judge time, and the peak RSS.

| Status | Meaning |
| --- | --- |
| `verified` | The plan replayed successfully. The row has the signed net score, gross score, execution charges, pool and route counts, pool fees, and the gap to the integer upper bound. |
| `rejected` | The plan failed replay, with the reason |
| `no_candidate` | The solver reported no candidate |
| `invalid_response` | The output was not a valid submission |
| `timeout`, `output_limit`, `process_error`, `launch_error` | The process did not produce a usable submission |

Scores and gaps are decimal strings in the settlement token's base units. The upper bound is conservative. An exact optimum is available only when the exhaustive solver finishes on a small instance.

`compare` checks that both runs used the same ordered instance hashes and the recorded results hash. It counts wins, ties, and losses on cases where both solvers were verified, and counts cases where only one or neither was verified.

Short runs include process startup. Use the in-process timings of the Rust and Python APIs to compare algorithm time, and compare process timings only between runs with the same machine and job count.

## Writing a solver

A subprocess solver reads one UTF-8 instance from stdin until EOF and writes one submission document to stdout. The submission contains the protocol version and the proposal only. Send diagnostics to stderr. [Protocol](format.md#protocol-v1) · [Example solver](../examples/solvers/direct.py)

A Rust solver can implement `latticeroute::protocol::Solver` and return the same `Submission`. The evaluator applies the same version, fee, capital, and settlement checks to every solver.
