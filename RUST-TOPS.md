<!-- Rust-TOPS adoption record (PROTOCOL.md §14.4). `cargo tops init` fills
the marks in double braces from the rust-tops.yaml it writes. Keep this file
current by hand: one row per rust-tops.yaml, every exemption in force, every
deviation. -->
# Rust-TOPS adoption record

This repository adopts the Rust-TOPS protocol from
[Hedronite/rust-tops](https://github.com/Hedronite/rust-tops).

| Item | Value |
| --- | --- |
| Protocol version | `1.6.0` |
| Spec | <https://github.com/Hedronite/rust-tops/blob/v0.7.0/PROTOCOL.md> |
| cargo-tops | 0.7.0 (`cargo install cargo-tops --version 0.7.0 --locked`) |

## Crates and thresholds

One row per `rust-tops.yaml`. The numbers are that file's `gates`.

| Crate | Class | Instance | Line % | Region % | Per-file line % | CRAP agent | CRAP human |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `facet-cli` | `binary-cli` | `crates/facet/rust-tops.yaml` | 80 | 75 | 90 | 8 | 6 |
| `facet-lattice` | `library-core` | `crates/lattice/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `facet-record` | `library-core` | `crates/facet-record/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `facet-tui` | `binary-cli` | `crates/facet-tui/rust-tops.yaml` | 80 | 75 | 90 | 8 | 6 |
| `probe-cli` | `binary-cli` | `crates/cli/rust-tops.yaml` | 80 | 75 | 90 | 8 | 6 |
| `probe-core` | `library-core` | `crates/core/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `probe-http` | `library-core` | `crates/http/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `probe-opencollection` | `library-core` | `crates/opencollection/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `probe-postman` | `library-core` | `crates/postman/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |
| `probe-yaak` | `library-core` | `crates/yaak/rust-tops.yaml` | 95 | 90 | 90 | 6 | 4 |

## Run the gate locally

```sh
cargo tops check
cargo tops gate --max-tier 1
```

The gate fails when coverage is under a floor above, when a new production
function's CRAP is over the agent threshold, or when an existing function's
CRAP rises (PROTOCOL.md §2.1, §7.5, §16).

## CRAP baseline

Baseline: `rust-tops-baseline.json`

The crap layer compares each production function with this file. Without it,
every function is judged as new. To refresh it, run the gate, then
`cargo tops crap-baseline`, and commit the result with the change that moved
the scores. Refresh it to record code that got better or code that is new
and under the threshold. Never refresh it to let a score rise.

## Exemptions in force

Copy each `exemptions` entry of each `rust-tops.yaml` here.

| Path | Symbol | Layer | Reason | Owner | Expires |
| --- | --- | --- | --- | --- | --- |

None.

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
