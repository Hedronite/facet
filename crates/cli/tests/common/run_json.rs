//! JSON CLI invocation helper.

use serde_json::Value;

use crate::probe_helper::probe;

pub(crate) fn run_json(arguments: &[&str]) -> Value {
    let Ok(output) = probe().args(arguments).arg("--json").output() else {
        return Value::Null;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty(), "stderr should be empty");
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}
