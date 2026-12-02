"""CLI for reproducible benchmark suites and solver comparisons."""

import argparse
import json
from pathlib import Path

from .runner import compare, run_suite
from .suite import OBJECTIVES, create_seed_file, generate_suite, write_suite


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)

    seeds = commands.add_parser("seeds", help="create a private evaluation seed file")
    seeds.add_argument("file", type=Path)
    seeds.add_argument("--count", type=int, required=True)

    generate = commands.add_parser("generate", help="generate a synthetic benchmark suite")
    generate.add_argument("directory", type=Path)
    generate.add_argument("--count", type=int, default=12)
    generate.add_argument("--tokens", type=int, default=12)
    generate.add_argument("--objective", choices=("mixed", *OBJECTIVES), default="mixed")
    generate.add_argument("--standard", action="store_true", help="omit execution-cost modeling")
    seed_input = generate.add_mutually_exclusive_group()
    seed_input.add_argument("--seed", type=int, help="development seed (default: 42)")
    seed_input.add_argument("--seed-file", type=Path, help="independent evaluation seed file")

    pack = commands.add_parser("pack", help="assemble a suite of existing versioned instances")
    pack.add_argument("directory", type=Path)
    pack.add_argument("instances", type=Path, nargs="+")

    run = commands.add_parser("run", help="run and independently judge solver commands")
    run.add_argument("suite", type=Path)
    run.add_argument("directory", type=Path)
    run.add_argument("--solver", action="append", nargs=2, required=True, metavar=("NAME", "ARGV_JSON"))
    run.add_argument("--time-ms", type=int, default=2000, help="wall time limit per solver and case")
    run.add_argument("--jobs", type=int, default=1, help="maximum concurrent solver attempts")

    diff = commands.add_parser("compare", help="compare verified scores on identical instances")
    diff.add_argument("left", type=Path)
    diff.add_argument("left_solver")
    diff.add_argument("right", type=Path)
    diff.add_argument("right_solver")
    return parser


def main(argv=None) -> int:
    parser = _parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "seeds":
            create_seed_file(args.file, args.count)
            return 0
        if args.command == "generate":
            result = generate_suite(
                args.directory, count=args.count, tokens=args.tokens, objective=args.objective,
                costed=not args.standard, seed=args.seed, seed_file=args.seed_file,
            )
        elif args.command == "pack":
            result = write_suite(args.directory, [path.read_bytes() for path in args.instances], {"split": "custom"})
        elif args.command == "run":
            solvers = {name: json.loads(command) for name, command in args.solver}
            if len(solvers) != len(args.solver):
                raise ValueError("solver names must be unique within a run")
            result = run_suite(args.suite, args.directory, solvers, time_ms=args.time_ms, jobs=args.jobs)
        else:
            result = compare(args.left, args.left_solver, args.right, args.right_solver)
    except (KeyError, OSError, ValueError, OverflowError) as error:
        parser.exit(2, f"latticeroute-bench: {error}\n")
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
