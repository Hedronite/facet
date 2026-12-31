<!-- Rust-TOPS adoption record (PROTOCOL.md §14.4). Keep this file current by
hand: one row per rust-tops.yaml, every exemption in force, every deviation. -->
# Rust-TOPS adoption record

This repository adopts the Rust-TOPS protocol from
[Hedronite/rust-tops](https://github.com/Hedronite/rust-tops).

| Item | Value |
| --- | --- |
| Protocol version | `2.1.0` |
| Spec | <https://github.com/Hedronite/rust-tops/blob/v0.14.0/PROTOCOL.md> |
| cargo-tops | 0.14.0 (`cargo install cargo-tops --version 0.14.0 --locked`) |

## Crates and thresholds

One row per `rust-tops.yaml`. The numbers are that file's `gates`.

| Crate | Class | Instance | Line % | Region % | Per-file line % | CRAP threshold | Baseline entries |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `facet-cli` | `binary-cli` | `crates/facet/rust-tops.yaml` | 80 | 75 | 90 | 8 | ratchet (non-empty) |
| `facet-lattice` | `library-core` | `crates/lattice/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `facet-record` | `library-core` | `crates/facet-record/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `facet-tui` | `binary-cli` | `crates/facet-tui/rust-tops.yaml` | 80 | 75 | 90 | 8 | ratchet (non-empty) |
| `probe-cli` | `binary-cli` | `crates/cli/rust-tops.yaml` | 80 | 75 | 90 | 8 | ratchet (non-empty) |
| `probe-core` | `library-core` | `crates/core/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `probe-http` | `library-core` | `crates/http/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `probe-opencollection` | `library-core` | `crates/opencollection/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `probe-postman` | `library-core` | `crates/postman/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |
| `probe-yaak` | `library-core` | `crates/yaak/rust-tops.yaml` | 95 | 90 | 90 | 6 | 0 (empty, zero debt) |

## Run the gate locally

```sh
cargo tops migrate --check --path <crate>
cargo tops check --path <crate>
cargo tops baseline --check --path <crate>
cargo tops gate --max-tier 1 --path <crate>
```

Under Protocol `2.1.0`, `cargo-tops` computes CRAP natively via `syn` (no external
`cargo-crap` binary).

All seven `library-core` crates (`probe-core`, `probe-http`, `facet-record`,
`facet-lattice`, `probe-opencollection`, `probe-postman`, and `probe-yaak`) are
at literal zero debt: `0` CRAP functions above threshold, coverage above floors
across crate and per-file metrics, `0` `src/` and `tests/` lints, `0`
suppressions, `exemptions: []`, and real `proptest` `property_*` suites
(`cases_ci: 256`). They retain `enforce: ratchet` with empty v2 baselines until
all workspace members reach zero clippy warnings under `cargo-tops 0.14.0`, at
which point the workspace flips atomically to `enforce: hard`.

## Baseline v2 ledger

Baseline: `crates/<member>/rust-tops-baseline.json`

To refresh after an improvement (never to mask a regression), run the gate and
then `cargo tops baseline --init --path <crate>` (or `cargo tops baseline --path <crate>`).

## Exemptions in force

Copy each `exemptions` entry of each `rust-tops.yaml` here. No `H-19`
(`zeroize_confidential_buffers`) exemptions are in force.

The seven zero-debt library-core crates (`probe-core`, `probe-http`,
`facet-record`, `facet-lattice`, `probe-opencollection`, `probe-postman`, and
`probe-yaak`) have `exemptions: []`. Exemptions remain only on the three
`binary-cli` crates (`facet-cli`, `facet-tui`, and `probe-cli`):

| Crates | Path | Layer | Reason | Owner | Expires |
| --- | --- | --- | --- | --- | --- |
| `facet-cli`, `facet-tui`, `probe-cli` | `**` | `property` | No test with a `property` name segment yet | `hedronite-team` | `2027-03-08` |
| `facet-cli`, `facet-tui`, `probe-cli` | `**` | `acceptance` | No test with an `acceptance` name segment yet | `hedronite-team` | `2027-03-08` |

## Known deviations

- `facet-lattice` keeps `Cargo.toml` pinned at `0.5.9` during this non-releasable
  hardening pass; adding `#[non_exhaustive]` on its public enums and typed
  parameter wrappers (`EnvEntry`/`EnvironmentValue`, `GcMode`) means the next
  crates.io release should be cut as `0.6.0`.

## Why each class

- `facet-cli`: given with --class.
- `facet-lattice`: it is a library and no other rule holds.
- `facet-record`: it is a library and no other rule holds.
- `facet-tui`: given with --class.
- `probe-cli`: given with --class.
- `probe-core`: it is a library and no other rule holds.
- `probe-http`: it is a library and no other rule holds.
- `probe-opencollection`: it is a library and no other rule holds.
- `probe-postman`: it is a library and no other rule holds.
- `probe-yaak`: it is a library and no other rule holds.
