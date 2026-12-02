# Contributing to LatticeRoute

Use Rust 1.95.0 with rustfmt and Clippy, and CPython 3.10 or 3.12 for the binding tests. Build a local wheel and CLI from the checkout. [Quick start](README.md#quick-start)

```bash
cargo fmt -p latticeroute -p latticeroute-cli -p latticeroute-python -- --check
cargo clippy --locked -p latticeroute -p latticeroute-cli -p latticeroute-python --all-features --all-targets -- -D warnings
cargo test --locked -p latticeroute --no-default-features
cargo test --locked --workspace --all-features
LATTICEROUTE_TEST_CLI="$PWD/target/release/latticeroute" .venv/bin/python -m unittest discover -s python/tests -v
```

When reporting an incorrect result, provide a minimal instance, the solver and flags, the submission, and the independent judgment. Keep exact-input and at-most-input cases distinct. Use synthetic markets or approved fixtures and review the files for credentials, private identifiers, and machine-specific paths before sharing them. Report a judge that accepts an invalid plan, or another security problem, privately as described in the security policy. [Protocol](docs/format.md#protocol-v1) · [Publication review](docs/publication.md) · [Security policy](SECURITY.md)

A new solver should emit the same versioned submission as the built-in solvers. Compare it under the same case and time limits, and use the judge's scores in the comparison. Save the input hashes, timing configuration, and counts for rejected proposals, missing candidates, and timeouts. Keep independent evaluation seeds and detailed local outputs in private storage or the ignored results directories. [Plugin example](examples/solvers/direct.py) · [Benchmark guide](docs/phase3.md#並列実験の再現)

For imported code, data, or reference implementations, record the upstream revision or capture, the license or redistribution terms, local modifications, and the reference used for verification. Preserve upstream notices with the corresponding files. [Source and license records](PROVENANCE.md)
