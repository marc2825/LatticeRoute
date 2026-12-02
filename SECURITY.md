# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through GitHub's [private vulnerability reporting](https://github.com/marc2825/LatticeRoute/security/advisories/new). Please do not open a public issue for a security problem. Include the affected commit, a minimal instance and submission or other input, the command or API call, and the observed and expected results.

Security fixes are made on `main`. There are no maintained release branches yet.

## Scope

These are in scope:

- The independent judge or an evaluator accepting an invalid plan, or reporting a score different from the integer replay rules in [the format specification](docs/format.md).
- A solver submission that makes the judge, the CLI or the Python binding panic, hang, or use unbounded memory.
- The benchmark runner failing to enforce its deadline, output limit, or process-group cleanup.
- The read-only market data adapters under `audit/snapshots/` sending anything other than read-only queries and subscriptions.

## Trust model

- Problem instances are trusted input that the evaluator prepares. Submissions come from solvers and are untrusted.
- The benchmark runner starts each solver command as the current user. It limits time and output but is not a sandbox. Run untrusted solvers inside a container or a separate account.
- LatticeRoute does not hold keys, sign transactions or submit orders. Scores come from the supplied snapshot and model and do not predict live execution.
