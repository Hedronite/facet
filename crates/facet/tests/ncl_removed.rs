#![expect(
    clippy::expect_used,
    reason = "test fixtures operate on known-good inputs"
)]
//! Guard against the removed `facet ncl` shim coming back.
//!
//! `facet ncl ...` must take Facet's normal unknown-command path: a non-zero
//! exit, empty stdout, and no child process. The spy below is what a restored
//! shim would exec; a marker file proves whether it ran.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::tempdir;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// A `facet` command with private stores in `root` and no inherited shim env.
fn facet_command(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facet"));
    command
        .env("FACET_DATA_DIR", root.join("machine"))
        .env("FACET_CONFIG_DIR", root.join("config"))
        .env_remove("FACET_ACTOR")
        .env_remove("FACET_SESSION")
        .env_remove("FACET_NO_RECORD")
        .env_remove("TETRA_BIN")
        .current_dir(root);
    command
}

/// Writes an executable spy plus the marker path it must create when run.
#[cfg(unix)]
fn write_spy(root: &Path) -> (PathBuf, PathBuf) {
    let spy = root.join("tetra-spy.sh");
    let marker = root.join("spy-ran.marker");
    let body = format!(
        "#!/bin/sh\nprintf 'spy\\n' > '{}'\nprintf 'spy-stdout\\n'\nexit 0\n",
        marker.display()
    );
    fs::write(&spy, body).unwrap();
    let mut perms = fs::metadata(&spy).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&spy, perms).unwrap();
    (spy, marker)
}

#[cfg(unix)]
#[test]
fn ncl_never_spawns_tetra_bin() {
    let sandbox = tempdir().unwrap();
    let root = sandbox.path();
    let (spy, marker) = write_spy(root);

    // Positive control: the spy must be live, or the checks below are vacuous.
    let control = Command::new(&spy).status().expect("run the spy directly");
    assert!(control.success(), "the spy exited {}", control);
    assert!(
        marker.exists(),
        "the spy did not write {} when run directly",
        marker.display()
    );
    fs::remove_file(&marker).unwrap();

    for args in [
        vec!["ncl"],
        vec!["ncl", "check", "x.ncl"],
        vec!["ncl", "export", "x.ncl"],
    ] {
        let output = facet_command(root)
            .env("TETRA_BIN", &spy)
            .args(&args)
            .output()
            .unwrap_or_else(|error| panic!("run facet {args:?}: {error}"));
        assert!(
            !output.status.success(),
            "facet {args:?} exited {}, stdout {:?}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            output.stdout.is_empty(),
            "facet {args:?} wrote stdout: {:?}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            !marker.exists(),
            "facet {args:?} spawned TETRA_BIN: {} exists",
            marker.display()
        );
    }
}

/// Splits help text into words, so `Include` is not mistaken for `ncl`.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| {
        !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
    })
}

#[test]
fn help_does_not_mention_ncl() {
    let sandbox = tempdir().unwrap();
    let output = facet_command(sandbox.path())
        .arg("--help")
        .output()
        .expect("run facet --help");
    assert!(
        output.status.success(),
        "facet --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let help = String::from_utf8(output.stdout).expect("help is UTF-8");
    assert!(!help.is_empty(), "facet --help printed nothing");
    let mentions = words(&help)
        .filter(|word| word.eq_ignore_ascii_case("ncl"))
        .count();
    assert_eq!(mentions, 0, "facet --help still names ncl:\n{help}");
}

fn rust_sources(directory: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
    {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn facet_sources_do_not_read_tetra_bin() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut sources = Vec::new();
    rust_sources(&src, &mut sources);
    assert!(
        !sources.is_empty(),
        "found no .rs files under {}, so this scan proves nothing",
        src.display()
    );
    let offenders: Vec<String> = sources
        .into_iter()
        .filter(|path| fs::read_to_string(path).is_ok_and(|text| text.contains("TETRA_BIN")))
        .map(|path| path.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "TETRA_BIN is read from: {offenders:?}"
    );
}
