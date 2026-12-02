"""Compare cold process deadlines and modeled complete-set fees."""

import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path
from statistics import median

from latticeroute.runner import run_suite
from latticeroute.suite import canonical, write_suite

from live_replay import replay
from market_experiment import write_json
from phase9_experiment import CHAIN_ARCHIVE, inputs, instance
from prediction_fee_experiment import run as prediction_fees
from search_experiment import ns
from stream_experiment import load_archive


def summarize(outcome):
    statuses = Counter(row["status"] for row in outcome)
    if statuses.keys() - {"verified", "no_candidate", "timeout"}:
        raise ValueError(f"unexpected result statuses: {statuses}")
    available = [int(row["score"]) for row in outcome if row["status"] == "verified"]
    judged = [row["judge_wall_ns"] for row in outcome if row["judge_wall_ns"] is not None]
    rss = [row["peak_rss_kib"] for row in outcome if row["peak_rss_kib"] is not None]
    timings = [json.loads(row["stderr"]) for row in outcome
               if row["status"] != "timeout" and row.get("stderr")]
    phases = ("input_read", "input_parse", "setup", "search_and_build", "verify", "output_write", "total")
    return {
        "statuses": dict(statuses),
        "solver_wall_median_ns": median(row["solver_wall_ns"] for row in outcome),
        "judge_wall_median_ns": median(judged) if judged else None,
        "peak_rss_median_kib": median(rss) if rss else None,
        "verified_score_range": list(map(str, (min(available), max(available)))) if available else None,
        "best_integer_gap": str(min(int(row["integer_gap"]) for row in outcome if row["status"] == "verified"))
        if available else None,
        "profile_median_ns": {phase: median(ns(item[phase]) for item in timings) for phase in phases}
        if timings else None,
        "internal_statuses": dict(Counter(item["status"] for item in timings)),
    }


def deadline_benchmark(output, cli, baseline, repeats):
    _, latest = replay(load_archive(CHAIN_ARCHIVE))
    cases = [(label, instance(snapshot, request)) for label, snapshot, request in inputs(latest)]
    labels = [label for _ in range(repeats) for label, _ in cases]
    documents = [canonical(case) for _ in range(repeats) for _, case in cases]
    write_suite(output / "suite", documents, {"split": "phase10-cold", "labels": labels})
    current = [str(cli.resolve()), "solve", "--solver", "market-search"]
    summaries = {}
    for limit in (10, 35):
        commands = {"full": current}
        for inner in ((1, 4) if limit == 10 else (1, 4, 12)):
            commands[f"timed-{inner}ms"] = [*current, "--time-limit-ms", str(inner), "--timings"]
        if baseline is not None:
            earlier = [str(baseline.resolve()), "solve", "--solver", "market-search"]
            commands["phase9-4ms"] = [*earlier, "--time-limit-ms", "4"]
            if limit == 35:
                commands["phase9-12ms"] = [*earlier, "--time-limit-ms", "12"]
        destination = output / f"run-{limit}ms"
        report = run_suite(output / "suite", destination, commands, time_ms=limit, jobs=1)
        rows = defaultdict(list)
        with (destination / "results.jsonl").open() as handle:
            for line in handle:
                row = json.loads(line)
                rows[labels[int(row["case"])], row["solver"]].append(row)
        summaries[str(limit)] = {
            "counts": report["counts"],
            "results_sha256": report["results_sha256"],
            "cases": {label: {solver: summarize(rows[label, solver]) for solver in commands}
                      for label, _ in cases},
        }
    return {"repeats": repeats, "runs": summaries}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/release/latticeroute"))
    parser.add_argument("--baseline-cli", type=Path)
    parser.add_argument("--repeats", type=int, default=5)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    args.output.mkdir(parents=True)
    result = {"deadlines": deadline_benchmark(args.output, args.cli, args.baseline_cli, args.repeats),
              "prediction_fees": prediction_fees()}
    write_json(args.output / "summary.json", result)
