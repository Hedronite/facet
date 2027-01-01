//! End-to-end acceptance journeys for the `facet-tui` binary.

use std::process::{Command, Output, Stdio};

fn facet_tui(arguments: &[&str]) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_facet-tui"))
        .args(arguments)
        .stdin(Stdio::null())
        .output()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn acceptance_help_exits_zero_and_prints_usage() {
    for arguments in [
        &["--help"][..],
        &["-h"][..],
        &["--appearance", "porcelain", "--help"][..],
        &["--theme=nord", "--help"][..],
        &["collection.yml", "--help"][..],
    ] {
        let output = facet_tui(arguments).unwrap();
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            stderr(&output)
        );
        let text = stderr(&output);
        assert!(text.contains("Usage: facet-tui"), "{text}");
        assert!(text.contains("Keys: j/k move"), "{text}");
        assert!(text.contains("--theme loads a theme file"), "{text}");
    }
}

#[test]
fn acceptance_invalid_arguments_exit_two_with_help() {
    for (arguments, expected) in [
        (&["--bogus"][..], "unexpected argument: --bogus"),
        (
            &["--appearance"][..],
            "--appearance requires graphite or porcelain",
        ),
        (&["--appearance=neon"][..], "unknown appearance 'neon'"),
        (&["--theme"][..], "--theme requires a theme name or path"),
        (
            &["first.yml", "second.yml"][..],
            "unexpected argument: second.yml",
        ),
    ] {
        let output = facet_tui(arguments).unwrap();
        assert_eq!(
            output.status.code(),
            Some(2),
            "{arguments:?}: {}",
            stderr(&output)
        );
        let text = stderr(&output);
        assert!(text.contains(expected), "{arguments:?}: {text}");
        assert!(text.contains("Usage: facet-tui"), "{text}");
    }
}
