# Install

Facet is two things strangers encounter under different names:

| What | Cargo / binary name | Role |
| --- | --- | --- |
| **facet-lattice** | [crates.io package](https://crates.io/crates/facet-lattice) `facet-lattice` | Run-history library (SQLite beside OpenCollection YAML) |
| **Facet** | `facet` binary (`facet-cli` in this repo) | Terminal product: CLI + Ratatui TUI on top of Probe |

The Rust import for the library is `lattice` (`use lattice::…`). The Cargo package name is always **`facet-lattice`**.

## Wrong-name traps

| Do not use | Use instead | Why |
| --- | --- | --- |
| `cargo add lattice` | `cargo add facet-lattice` | [crates.io `lattice`](https://crates.io/crates/lattice) is an unrelated package |
| `cargo install facet` | See [facet binary](#facet-cli-binary) below | There is no `facet` crate on crates.io for the CLI |
| Package name `lattice` in `Cargo.toml` | `facet-lattice = "…"` | Published name on crates.io |
| `cargo install facet-lattice` expecting the CLI | Install `facet` binary separately | The library crate does not ship the `facet` executable |

## facet-lattice (library)

Add the run-history store to a Rust project:

```bash
cargo add facet-lattice
# or pin: cargo add facet-lattice@0.5.9
```

SQLite-only (default):

```toml
[dependencies]
facet-lattice = "0.5.9"
```

```rust
use lattice::WorkspaceStore;
```

Optional in-process analytics against SQLite files (heavy native build):

```toml
[dependencies]
facet-lattice = { version = "0.5.9", features = ["lattice-duckdb"] }
```

See also [crates/lattice/README.md](../crates/lattice/README.md) and [Lattice engines](LATTICE-ENGINES.md).

## facet (CLI binary)

The `facet` executable is **not** on crates.io as a one-line `cargo install facet`. The Cargo package is `facet-cli`; the installed binary is `facet`.

### From the v0.10.0 tag (primary)

Requires a Rust toolchain. This installs the `facet` binary from package `facet-cli` at the release tag:

```bash
cargo install --git https://github.com/Hedronite/facet --tag v0.10.0 --locked --bin facet facet-cli
facet --version
# facet 0.10.0 (probe 0.5.9)
```

### From main (secondary)

Builds the current `main` branch:

```bash
cargo install --git https://github.com/Hedronite/facet --locked --bin facet facet-cli
facet --version
```

Or from a clone. Requires Rust **1.95** or newer:

```bash
git clone https://github.com/Hedronite/facet.git
cd facet
cargo build --release -p probe-cli -p facet-cli
export PATH="$PWD/target/release:$PATH"
facet --version
```

`probe` builds alongside `facet` and can coexist on `PATH`.

### From a GitHub release archive

1. Open [Facet releases](https://github.com/Hedronite/facet/releases).
2. Download the archive for your platform: `facet-cli-0.10.0-macos-arm64.tar.gz` (macOS, Apple silicon) or `facet-cli-0.10.0-linux-x64.tar.gz` (Linux, x86-64).
3. Extract the `facet` binary.
4. Move it onto your `PATH` (e.g. `~/.local/bin` or `/usr/local/bin`).

```bash
export PATH="$HOME/.local/bin:$PATH"   # if needed
facet --version
# facet 0.10.0 (probe 0.5.9)
```

## Verify install

### Release archive provenance

Release archives from 0.8.0 on carry a signed build provenance attestation (keyless, via GitHub and Sigstore), and so does `SHA256SUMS`. Before you extract an archive, check that `release.yml` in `Hedronite/facet` built it from the `v0.10.0` tag:

```bash
T=$(gh api repos/Hedronite/facet/commits/v0.10.0 --jq .sha)  # the commit the tag points at
archive=facet-cli-0.10.0-macos-arm64.tar.gz  # macOS arm64 custody host; Linux: facet-cli-0.10.0-linux-x64.tar.gz
for f in "$archive" SHA256SUMS; do
  gh attestation verify "$f" --repo Hedronite/facet \
    --signer-workflow Hedronite/facet/.github/workflows/release.yml \
    --source-ref refs/tags/v0.10.0 --source-digest $T || exit 1
done
grep -F "  $archive" SHA256SUMS | shasum -a 256 -c  # linux: sha256sum -c
```

It needs the [GitHub CLI](https://cli.github.com/), logged in. `--repo` alone accepts an attestation from any workflow in the repo, built from any ref; the other three flags tie it to the release workflow and the tag. Each command exits non-zero when the file has no matching attestation, so do not run that binary. Releases before 0.8.0 have no attestation. `archive` names the macOS arm64 release because this verification procedure targets a macOS arm64 custody host; on Linux use `facet-cli-0.10.0-linux-x64.tar.gz` and `sha256sum -c` instead of `shasum -a 256 -c`.

### Installed binary

```bash
facet --version          # human: facet 0.10.0 (probe 0.5.9)
facet --version --json   # structured version + probeVersion
facet doctor --json      # machine + workspace stores, secrets backend, env flags
```

`facet doctor` reports whether Lattice stores open, schema versions, and which `FACET_*` environment variables are set. Use it after install or when debugging a new machine.

### Root-owned installs

If you run `facet` from a root-owned prefix with a version-matched command allowlist, follow the [root-custody upgrade runbook](custody-upgrade-runbook.md) to lock, switch, check, and roll back.

## Versions

Facet carries three version axes. They are allowed to differ; each simply has
to be true.

| Artifact | Source | Version |
| --- | --- | --- |
| `facet` CLI / `facet-tui` / `facet-record` | `[workspace.package].version`, GitHub release tag | **0.10.0** (when tagged) |
| `facet-lattice` crate | [crates.io](https://crates.io/crates/facet-lattice) | **0.5.9** live (0.5.8 also up) |
| `probe-*` crates | vendored Probe cut, pinned per crate | **0.5.9** |

`facet --version` prints the first and third together: `facet 0.10.0 (probe 0.5.9)`.
The `facet-lattice` crate is never bumped to match the CLI, and the probe crates
are never bumped to make that parenthetical look symmetrical. **0.5.8** stays on
crates.io (no yank). `scripts/version-check.sh` is the gate that keeps the git
tag, the Cargo version, and the built binary in agreement.

**Release checklist:** README status and install version updated after the tag.

## Next steps

- Product overview: [README](../README.md)
- Facet commands and JSON contracts: [FACET.md](FACET.md)
- Root-custody upgrades: [custody-upgrade-runbook.md](custody-upgrade-runbook.md)
- Engine configuration: [LATTICE-ENGINES.md](LATTICE-ENGINES.md)
