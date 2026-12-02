"""Run solver processes and score their submissions with the independent judge."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, suppress
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import platform
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import time

from . import _native
from .suite import Case, canonical, digest, load_suite

RESULT_VERSION = 1
MAX_STDOUT = 8 * 1024 * 1024
MAX_STDERR = 16 * 1024
NANOSECONDS = 1_000_000_000
GNU_TIME = Path("/usr/bin/time")


@dataclass(frozen=True)
class ProcessResult:
    status: str
    elapsed_ns: int
    peak_rss_kib: int | None = None
    exit_code: int | None = None
    stdout: bytes = b""
    stderr: str = ""


def _collect(process: subprocess.Popen, deadline: int) -> tuple[str, bytes, str]:
    stdout = bytearray()
    stderr = bytearray()
    status = "ok"
    pidfd = None
    with ExitStack() as resources:
        reader = resources.enter_context(selectors.DefaultSelector())
        reader.register(process.stdout, selectors.EVENT_READ)
        reader.register(process.stderr, selectors.EVENT_READ)
        with suppress(AttributeError, OSError):
            pidfd = os.pidfd_open(process.pid)
        if pidfd is not None:
            resources.callback(os.close, pidfd)
            reader.register(pidfd, selectors.EVENT_READ)
        while reader.get_map():
            remaining = deadline - time.monotonic_ns()
            if remaining <= 0:
                status = "timeout"
                break
            for key, _ in reader.select(min(remaining, 60 * NANOSECONDS) / NANOSECONDS):
                if key.fd == pidfd:
                    reader.unregister(pidfd)
                    continue
                chunk = os.read(key.fd, 65536)
                if not chunk:
                    reader.unregister(key.fd)
                elif key.fileobj is process.stdout:
                    stdout.extend(chunk)
                else:
                    stderr.extend(chunk[: MAX_STDERR - len(stderr)])
            if len(stdout) > MAX_STDOUT:
                status = "output_limit"
                break
    if status == "ok" and pidfd is None:
        while not os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT):
            remaining = deadline - time.monotonic_ns()
            if remaining <= 0:
                break
            time.sleep(min(remaining / NANOSECONDS, 0.002))
        if time.monotonic_ns() >= deadline:
            status = "timeout"
    return status, bytes(stdout) if status == "ok" else b"", stderr.decode(errors="replace")


def run_process(command: list[str], payload: bytes, limit_ns: int) -> ProcessResult:
    environment = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "LC_CTYPE") if key in os.environ}
    if shutil.which(command[0]) is None:
        return ProcessResult("launch_error", 0, stderr=f"executable unavailable: {command[0]}")
    with tempfile.TemporaryDirectory(prefix="lattice-solver-") as directory, tempfile.TemporaryFile() as source:
        work = Path(directory) / "work"
        work.mkdir()
        profile = Path(directory) / "rss"
        # The lightweight timer waits for the solver, avoiding RSS inherited from Python at fork.
        measured = [str(GNU_TIME), "--quiet", "-f", "%M", "-o", str(profile), "--", *command]
        source.write(payload)
        source.seek(0)
        started = time.monotonic_ns()
        try:
            process = subprocess.Popen(
                measured, cwd=work, env=environment, stdin=source,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
            )
        except OSError as error:
            return ProcessResult("launch_error", time.monotonic_ns() - started, stderr=str(error))
        try:
            status, stdout, stderr = _collect(process, started + limit_ns)
            elapsed = time.monotonic_ns() - started
            if elapsed >= limit_ns and status == "ok":
                status = "timeout"
        finally:
            # Keep the leader waitable until the process group has been cleaned up.
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGKILL)
            exit_code = process.wait()
            process.stdout.close()
            process.stderr.close()
        peak_rss_kib = None
        with suppress(FileNotFoundError, ValueError):
            peak_rss_kib = int(profile.read_text(encoding="ascii"))
        if status == "ok" and exit_code != 0:
            status = "process_error"
        return ProcessResult(status, elapsed, peak_rss_kib, exit_code, stdout, stderr)


def _signed(value: dict) -> int:
    magnitude = int(value["magnitude"], 16)
    return -magnitude if value["negative"] else magnitude


def _metrics(judgment: dict, bound: int) -> dict:
    score = _signed(judgment["score"])
    if score > bound:
        raise ValueError("independently verified score exceeds the integer upper bound")
    evaluation = judgment["evaluation"]
    checked = evaluation["data"]
    costed = evaluation["kind"] in {"costed", "market", "prediction"}
    gross = checked["gross"] if costed else checked
    metrics = {
        "score": str(score),
        "integer_gap": str(bound - score),
        "gross_score": gross["score"],
        "spent_input": gross["spent_input"],
        "pools_used": gross["pools_used"],
        "routes_used": checked.get("routes_used"),
        "execution_charges": checked["charges"] if costed else None,
        "pool_fee_numerators": gross["fee_numerators"],
    }
    if evaluation["kind"] in {"market", "prediction"}:
        metrics["initialized_ticks_crossed"] = checked["initialized_ticks_crossed"]
    if evaluation["kind"] == "prediction":
        metrics["steps_used"] = checked["steps_used"]
    return metrics


def _attempt(case: Case, bound: int, name: str, command: list[str], limit: int) -> dict:
    process = run_process(command, case.payload, limit)
    row = {
        "case": case.id, "instance_sha256": case.sha256, "solver": name,
        "status": process.status, "exit_code": process.exit_code,
        "solver_wall_ns": process.elapsed_ns, "judge_wall_ns": None,
        "peak_rss_kib": process.peak_rss_kib, "integer_upper_bound": str(bound),
    }
    if process.stderr:
        row["stderr"] = process.stderr
    if process.status != "ok":
        return row

    started = time.monotonic_ns()
    try:
        raw = process.stdout.decode("utf-8")
        verdict = json.loads(_native.judge(case.payload.decode("utf-8"), raw))
    except ValueError as error:
        row["judge_wall_ns"] = time.monotonic_ns() - started
        row.update(status="invalid_response", reason=str(error))
    else:
        row["judge_wall_ns"] = time.monotonic_ns() - started
        row.update(status=verdict["status"], submission=json.loads(raw))
        if verdict["status"] == "verified":
            row.update(_metrics(verdict, bound))
        elif "reason" in verdict:
            row["reason"] = verdict["reason"]
    return row


def _command(argv: list[str]) -> list[str]:
    executable = argv[0]
    if os.sep in executable:
        executable = os.path.abspath(executable)
    elif found := shutil.which(executable):
        executable = os.path.abspath(found)
    return [executable, *argv[1:]]


def run_suite(
    suite: Path, destination: Path, solvers: dict[str, list[str]], *, time_ms: int, jobs: int,
) -> dict:
    if sys.platform != "linux":
        raise ValueError("process-group deadlines and peak RSS currently require Linux")
    if not GNU_TIME.is_file():
        raise ValueError(f"peak RSS measurement requires GNU time at {GNU_TIME}")
    if time_ms <= 0 or jobs <= 0 or not solvers:
        raise ValueError("provide at least one solver and positive time and worker limits")
    limit = time_ms * 1_000_000
    commands = {}
    for name, argv in solvers.items():
        if not name or not isinstance(argv, list) or not argv or not argv[0] or any(
            not isinstance(item, str) or "\0" in item for item in argv
        ):
            raise ValueError(f"solver {name!r} needs a nonempty command argument array")
        commands[name] = _command(argv)
    manifest, cases = load_suite(suite)
    bounds = [_signed(json.loads(_native.upper_bound(case.payload.decode("utf-8")))) for case in cases]
    destination.mkdir()
    counts = {name: Counter() for name in commands}
    rows_hash = hashlib.sha256()
    with ThreadPoolExecutor(max_workers=jobs) as workers, (destination / "results.jsonl").open("wb") as file:
        try:
            attempts = [
                workers.submit(_attempt, case, bound, name, command, limit)
                for case, bound in zip(cases, bounds, strict=True)
                for name, command in commands.items()
            ]
            for attempt in attempts:
                row = attempt.result()
                line = canonical(row)
                file.write(line)
                rows_hash.update(line)
                counts[row["solver"]][row["status"]] += 1
        except BaseException:
            workers.shutdown(cancel_futures=True)
            raise
    summary = {
        "version": RESULT_VERSION, "suite": manifest, "commands": commands,
        "time_limit_ms": time_ms, "jobs": jobs,
        "platform": {"system": platform.system(), "machine": platform.machine(), "python": platform.python_version()},
        "results_sha256": rows_hash.hexdigest(), "counts": counts,
    }
    (destination / "run.json").write_bytes(canonical(summary))
    return summary


def _read_run(directory: Path, solver: str) -> tuple[dict, list[dict]]:
    manifest = json.loads((directory / "run.json").read_bytes())
    if not isinstance(manifest, dict) or manifest.get("version") != RESULT_VERSION:
        raise ValueError("unsupported experiment result version")
    if solver not in manifest["commands"]:
        raise ValueError(f"unknown solver {solver!r} in {directory}")
    payload = (directory / "results.jsonl").read_bytes()
    if digest(payload) != manifest["results_sha256"]:
        raise ValueError(f"results do not match the hash in {directory}/run.json")
    rows = [row for line in payload.splitlines() if (row := json.loads(line))["solver"] == solver]
    fingerprints = [{"id": row["case"], "sha256": row["instance_sha256"]} for row in rows]
    if fingerprints != manifest["suite"]["cases"]:
        raise ValueError(f"solver {solver!r} results do not cover the recorded suite")
    return manifest, rows


def compare(left: Path, left_solver: str, right: Path, right_solver: str) -> dict:
    a, left_rows = _read_run(left, left_solver)
    b, right_rows = _read_run(right, right_solver)
    if a["suite"]["cases"] != b["suite"]["cases"]:
        raise ValueError("comparison requires the same ordered instance hashes")
    counts = dict(win=0, tie=0, loss=0, left_only=0, right_only=0, neither=0)
    cases = []
    for x, y in zip(left_rows, right_rows, strict=True):
        left_score = int(x["score"]) if x["status"] == "verified" else None
        right_score = int(y["score"]) if y["status"] == "verified" else None
        delta = None
        if left_score is None:
            outcome = "neither" if right_score is None else "right_only"
        elif right_score is None:
            outcome = "left_only"
        else:
            delta = left_score - right_score
            outcome = "win" if delta > 0 else "loss" if delta < 0 else "tie"
        counts[outcome] += 1
        cases.append({
            "case": x["case"], "outcome": outcome,
            "left_status": x["status"], "right_status": y["status"],
            "left_minus_right": str(delta) if delta is not None else None,
        })
    return {
        "left": {"solver": left_solver, "time_limit_ms": a["time_limit_ms"], "jobs": a["jobs"]},
        "right": {"solver": right_solver, "time_limit_ms": b["time_limit_ms"], "jobs": b["jobs"]},
        "counts": counts, "cases": cases,
    }
