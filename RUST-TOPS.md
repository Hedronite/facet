<!-- Rust-TOPS adoption record (PROTOCOL.md §14.4). Keep this file current by
hand: one row per rust-tops.yaml, every exemption in force, every deviation. -->
# Rust-TOPS adoption record

This repository adopts the Rust-TOPS protocol from
[Hedronite/rust-tops](https://github.com/Hedronite/rust-tops).

| Item | Value |
| --- | --- |
| Protocol version | `2.3.0` |
| Spec | <https://github.com/Hedronite/rust-tops/blob/v0.16.0/PROTOCOL.md> |
| cargo-tops | 0.16.0 (`cargo install cargo-tops --version 0.16.0 --locked`) |
| Workspace enforcement | **10/10 crates at `enforce: "hard"`** |
| Baseline files | **0** (`crates/*/rust-tops-baseline.json` deleted) |
| Exemptions in force | **0** (`exemptions: []` on all 10 crates) |
| Workspace clippy gate | `cargo +1.99.1 clippy --workspace --all-targets --all-features --locked -- -D warnings` enforced by `cargo-tops v0.16.0` / Protocol `2.3.0` |

## Crates and thresholds

One row per `rust-tops.yaml`. The numbers are that file's `gates`.

| Crate | Class | Instance | Line % | Region % | Per-file line % | CRAP threshold | Enforcement | Baseline entries |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `facet-cli` | `binary-cli` | `crates/facet/rust-tops.yaml` | 80 | 75 | 90 | 8 | hard | 0 (file deleted) |
| `facet-lattice` | `library-core` | `crates/lattice/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `facet-record` | `library-core` | `crates/facet-record/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `facet-tui` | `binary-cli` | `crates/facet-tui/rust-tops.yaml` | 80 | 75 | 90 | 8 | hard | 0 (file deleted) |
| `probe-cli` | `binary-cli` | `crates/cli/rust-tops.yaml` | 80 | 75 | 90 | 8 | hard | 0 (file deleted) |
| `probe-core` | `library-core` | `crates/core/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `probe-http` | `library-core` | `crates/http/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `probe-opencollection` | `library-core` | `crates/opencollection/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `probe-postman` | `library-core` | `crates/postman/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |
| `probe-yaak` | `library-core` | `crates/yaak/rust-tops.yaml` | 95 | 90 | 90 | 6 | hard | 0 (file deleted) |

## Test-suite coverage by class

- **7 `library-core` crates** (`probe-core`, `probe-http`, `facet-record`,
  `facet-lattice`, `probe-opencollection`, `probe-postman`, `probe-yaak`):
  real `proptest` `property_*` suites with `cases_ci: 256`.
- **3 `binary-cli` crates** (`facet-cli`, `facet-tui`, `probe-cli`):
  end-to-end `acceptance_*` binary suites.

All 10 workspace crates are at literal zero debt: `0` CRAP functions above
threshold, coverage above floors across crate and per-file metrics, `0` `src/`
and `tests/` lints, `0` suppressions, `exemptions: []`, and `0` baseline
entries under `enforce: "hard"`.

## Run the gate locally

```sh
cargo tops migrate --check --path <crate>
cargo tops check --path <crate>
cargo tops gate --max-tier 1 --base origin/main --path <crate>
cargo +1.99.1 clippy --workspace --all-targets --all-features --locked -- -D warnings
```

Under Protocol `2.3.0`, `cargo-tops` computes CRAP natively via `syn` (no external
`cargo-crap` binary) and supports the opt-in tier-0 `complexity` layer
(`enabled: false` in all 10 crates). The workspace clippy command above is
enforced by `cargo-tops v0.16.0` / Protocol `2.3.0`.

## Baseline v2 ledger

There are **no baseline files** in the workspace: all 10
`crates/*/rust-tops-baseline.json` files were deleted when every crate reached
literal zero debt and `enforce: "hard"`. Hard mode does not accept baseline
debt entries; regressions fail the gate directly.

## Exemptions in force

**Zero exemptions are in force.** Every `crates/*/rust-tops.yaml` declares
`exemptions: []`; no `H-19` (`zeroize_confidential_buffers`) or other
exemption rows exist.

## Known deviations

- `facet-lattice` keeps `Cargo.toml` pinned at `0.5.9` during this non-releasable
  hardening pass; adding `#[non_exhaustive]` on its public enums and typed
  parameter wrappers (`EnvEntry`/`EnvironmentValue`, `GcMode`) means the next
  crates.io release should be cut as `0.6.0`.

## Why each class

- `facet-cli`: given with `--class` (`binary-cli`).
- `facet-lattice`: it is a library and no other rule holds.
- `facet-record`: it is a library and no other rule holds.
- `facet-tui`: given with `--class` (`binary-cli`).
- `probe-cli`: given with `--class` (`binary-cli`).
- `probe-core`: it is a library and no other rule holds.
- `probe-http`: it is a library and no other rule holds.
- `probe-opencollection`: it is a library and no other rule holds.
- `probe-postman`: it is a library and no other rule holds.
- `probe-yaak`: it is a library and no other rule holds.
