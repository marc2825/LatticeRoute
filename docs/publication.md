# Publication scope

The [public repository](https://github.com/marc2825/LatticeRoute) starts from a fresh source snapshot. LatticeRoute's development repository holds the original Git history, the audit archive, and the per-phase development reports and roadmap. The [verification summary](verification.md) condenses those reports. The upstream revisions, licenses, and study references are documented with the exported source. [Provenance](../PROVENANCE.md) · [License notices](../NOTICE)

The public fixtures include Ethereum chain-state examples and synthetic inputs for the centralized exchange and prediction market adapters. The exchange capture files and per-case venue outputs from the original audit stay in the development archive. The public archive keeps aggregate development measurements with their context. [Fixture sources](../audit/snapshots/README.md) · [Reproduction guide](../audit/README.md)

When adding a fixture, record its source, redistribution terms, and normalization assumptions. Prefer separately generated synthetic examples for exchange response formats. Keep credentials and local results out of Git, and inspect the prospective commit and its ancestors before publishing.

```bash
git status --short --branch
git ls-files -ci --exclude-standard
gitleaks git --redact=100 --log-opts='--full-history --root -m main' --max-archive-depth 2 .
```

Maturin builds the local source distribution and an ABI3 wheel. The source distribution includes the license notices and the sources needed to build the Python binding. The workflow tests the extracted source distribution's wheel on CPython 3.10 and 3.12. The Rust CLI and the public audit suite run from a repository checkout. [CI workflow](../.github/workflows/ci.yml)
