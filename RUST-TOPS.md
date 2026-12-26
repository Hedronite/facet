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

| Crate | Class | Instance | Line % | Region % | Per-file line % | CRAP threshold |
| --- | --- | --- | --- | --- | --- | --- |
| `facet-cli` | `binary-cli` | `crates/facet/rust-tops.yaml` | 80 | 75 | 90 | 8 |
| `facet-lattice` | `library-core` | `crates/lattice/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `facet-record` | `library-core` | `crates/facet-record/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `facet-tui` | `binary-cli` | `crates/facet-tui/rust-tops.yaml` | 80 | 75 | 90 | 8 |
| `probe-cli` | `binary-cli` | `crates/cli/rust-tops.yaml` | 80 | 75 | 90 | 8 |
| `probe-core` | `library-core` | `crates/core/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `probe-http` | `library-core` | `crates/http/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `probe-opencollection` | `library-core` | `crates/opencollection/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `probe-postman` | `library-core` | `crates/postman/rust-tops.yaml` | 95 | 90 | 90 | 6 |
| `probe-yaak` | `library-core` | `crates/yaak/rust-tops.yaml` | 95 | 90 | 90 | 6 |

## Run the gate locally

```sh
cargo tops migrate --check --path <crate>
cargo tops check --path <crate>
cargo tops baseline --check --path <crate>
cargo tops gate --max-tier 1 --path <crate>
```

Under Protocol `2.1.0`, `cargo-tops` computes CRAP natively via `syn` (no external
`cargo-crap` binary). All ten crates currently run under `enforce: ratchet`.

## Baseline v2 ledger

Baseline: `crates/<member>/rust-tops-baseline.json`

To refresh after an improvement (never to mask a regression), run the gate and
then `cargo tops baseline --init --path <crate>` (or `cargo tops baseline --path <crate>`).

## Exemptions in force

Copy each `exemptions` entry of each `rust-tops.yaml` here. No `H-19` (`zeroize_confidential_buffers`) exemptions are in force.

| Crate | Path | Layer | Reason | Owner | Expires |
| --- | --- | --- | --- | --- | --- |
| All 10 crates | `**` | `property` | No test with a `property` name segment yet | `hedronite-team` | `2027-03-08` |
| All 10 crates | `**` | `acceptance` | No test with an `acceptance` name segment yet | `hedronite-team` | `2027-03-08` |

## Known deviations

None recorded.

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
