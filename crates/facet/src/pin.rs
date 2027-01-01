//! `facet pin`: name a run. The first real write to the machine store's
//! `preferences` table, so an agent can say "replay the known-good auth"
//! next week: `facet replay $(facet pin get auth-ok)`.
//!
//! Keys are `pin.<name>` in the **machine** store, so a pin survives `gc`
//! of the workspace. It may then dangle; `pin get` says so (`dangling`).

use lattice::{MachineStore, WorkspaceStore, is_ulid, now_ms};
use serde_json::{Value, json};

use crate::{
    CommandOutput, FacetError, args, json_ext,
    presentation::format_utc,
    session::open_machine,
    workspace::{ConfigOverrides, locate_root, open_store},
};

const KEY_PREFIX: &str = "pin.";

pub(crate) fn pin(args: &[String]) -> Result<CommandOutput, FacetError> {
    let rest = args.get(1..).unwrap_or_default();
    match args.first().map(String::as_str) {
        Some("get") => get(rest),
        Some("list") => list(rest),
        Some("delete") => delete(rest),
        Some(_) => set(args),
        None => Err(FacetError::invalid_arguments(
            "pin requires <runId> --as <name>, or a subcommand: get, list, delete",
        )),
    }
}

fn set(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &["--as"], &[])?;
    let (run_id, path) = set_target(parsed.positionals())?;
    if !is_ulid(run_id) {
        return Err(FacetError::invalid_arguments(format!(
            "pin expects a run ULID (or get, list, delete), got {run_id:?}"
        )));
    }
    let name = parsed
        .value("--as")?
        .ok_or_else(|| FacetError::invalid_arguments("--as <name> is required"))?;
    validate_name(name)?;
    let (_, root) = locate_root(path);
    let root = root.ok_or_else(|| FacetError::run_not_found(run_id))?;
    let store = open_store(&root, &ConfigOverrides::default())?;
    let machine = open_machine()?;
    write_pin(&machine, &store, run_id, name)
}

fn set_target(positionals: &[String]) -> Result<(&str, Option<&str>), FacetError> {
    match positionals {
        [run_id] => Ok((run_id.as_str(), None)),
        [run_id, path] => Ok((run_id.as_str(), Some(path.as_str()))),
        _ => Err(FacetError::invalid_arguments(
            "pin requires <runId> and an optional <path>",
        )),
    }
}

fn write_pin(
    machine: &MachineStore,
    store: &WorkspaceStore,
    run_id: &str,
    name: &str,
) -> Result<CommandOutput, FacetError> {
    let row = store
        .run(run_id)
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::run_not_found(run_id))?;
    let pinned_at = now_ms();
    let value = json!({
        "runId": row.id,
        "workspaceId": store.workspace_id(),
        "pinnedAt": pinned_at,
    });
    machine
        .set_preference(&key(name), &value.to_string())
        .map_err(FacetError::lattice)?;
    Ok(CommandOutput::new(
        format!("pin {name} → {}\n", row.id),
        json!({ "pin": pin_json(name, &value, Some(false)) }),
    ))
}

fn get(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &[], &[])?;
    let (name, path) = match parsed.positionals() {
        [name] => (name.as_str(), None),
        [name, path] => (name.as_str(), Some(path.as_str())),
        _ => {
            return Err(FacetError::invalid_arguments(
                "pin get requires <name> and an optional <path>",
            ));
        }
    };
    let machine = open_machine()?;
    read_pin(&machine, name, path)
}

fn read_pin(
    machine: &MachineStore,
    name: &str,
    path: Option<&str>,
) -> Result<CommandOutput, FacetError> {
    let value = machine
        .preference(&key(name))
        .map_err(FacetError::lattice)?
        .ok_or_else(|| FacetError::pin_not_found(name))?;
    let value = parse_value(&value)?;
    let dangling = dangling(&value, path)?;
    let run_id = json_ext::text(&value, "runId").to_owned();
    Ok(CommandOutput::new(
        format!("{run_id}\n"),
        json!({ "pin": pin_json(name, &value, dangling) }),
    ))
}

fn list(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &[], &[])?;
    let path = match parsed.positionals() {
        [] => None,
        [path] => Some(path.as_str()),
        _ => {
            return Err(FacetError::invalid_arguments(
                "pin list accepts at most one <path>",
            ));
        }
    };
    let machine = open_machine()?;
    list_pins(&machine, path)
}

fn list_pins(machine: &MachineStore, path: Option<&str>) -> Result<CommandOutput, FacetError> {
    let rows = machine
        .preferences(KEY_PREFIX)
        .map_err(FacetError::lattice)?;
    let mut lines = vec!["NAME\tRUN\tWORKSPACE\tPINNED\tDANGLING".to_owned()];
    let mut pins = Vec::with_capacity(rows.len());
    for (full_key, raw) in &rows {
        let name = full_key.strip_prefix(KEY_PREFIX).unwrap_or(full_key);
        let value = parse_value(raw)?;
        let dangling = dangling(&value, path)?;
        lines.push(format!(
            "{name}\t{}\t{}\t{}\t{}",
            json_ext::opt_text(&value, "runId").unwrap_or("-"),
            json_ext::opt_text(&value, "workspaceId").unwrap_or("-"),
            json_ext::int(&value, "pinnedAt").map_or_else(|| "-".to_owned(), format_utc),
            dangling.map_or("?", |flag| if flag { "yes" } else { "no" }),
        ));
        pins.push(pin_json(name, &value, dangling));
    }
    Ok(CommandOutput::new(
        format!("{}\n", lines.join("\n")),
        json!({ "pins": pins }),
    ))
}

fn delete(args: &[String]) -> Result<CommandOutput, FacetError> {
    let parsed = args::parse(args, &[], &[])?;
    let [name] = parsed.positionals() else {
        return Err(FacetError::invalid_arguments(
            "pin delete requires exactly one <name>",
        ));
    };
    let machine = open_machine()?;
    delete_pin(&machine, name)
}

fn delete_pin(machine: &MachineStore, name: &str) -> Result<CommandOutput, FacetError> {
    let deleted = machine
        .delete_preference(&key(name))
        .map_err(FacetError::lattice)?;
    Ok(CommandOutput::new(
        if deleted {
            format!("pin {name} deleted\n")
        } else {
            format!("pin {name} was not set\n")
        },
        json!({ "name": name, "deleted": deleted }),
    ))
}

fn key(name: &str) -> String {
    format!("{KEY_PREFIX}{name}")
}

fn validate_name(name: &str) -> Result<(), FacetError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(FacetError::invalid_arguments(format!(
            "pin names are 1-64 characters of letters, digits, '-', '_' or '.', got {name:?}"
        )))
    }
}

fn parse_value(raw: &str) -> Result<Value, FacetError> {
    serde_json::from_str(raw)
        .map_err(|error| FacetError::lattice_corrupt(format!("malformed pin value: {error}")))
}

/// `Some(true)` when the pinned run is gone from the workspace store
/// discovered from `path`, `Some(false)` when it is there, `None` when that
/// workspace is not the pin's (cannot tell from here).
fn dangling(value: &Value, path: Option<&str>) -> Result<Option<bool>, FacetError> {
    let (Some(run_id), Some(workspace_id)) = (
        json_ext::opt_text(value, "runId"),
        json_ext::opt_text(value, "workspaceId"),
    ) else {
        return Ok(Some(true));
    };
    let (_, root) = locate_root(path);
    let Some(root) = root else {
        return Ok(None);
    };
    let store = open_store(&root, &ConfigOverrides::default())?;
    if store.workspace_id() != workspace_id {
        return Ok(None);
    }
    Ok(Some(
        store.run(run_id).map_err(FacetError::lattice)?.is_none(),
    ))
}

fn pin_json(name: &str, value: &Value, dangling: Option<bool>) -> Value {
    json!({
        "name": name,
        "runId": json_ext::field(value, "runId"),
        "workspaceId": json_ext::field(value, "workspaceId"),
        "pinnedAt": json_ext::field(value, "pinnedAt"),
        "dangling": dangling,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lattice::{BodyInput, LatticeConfig, NewRun};

    fn ensure_eq<A: PartialEq<B> + std::fmt::Debug, B: std::fmt::Debug>(
        actual: &A,
        expected: &B,
        message: &str,
    ) {
        assert!(actual == expected, "{message}: {actual:?} != {expected:?}");
    }
    macro_rules! check {
        ($condition:expr, $message:expr $(,)?) => {{ ensure_eq(&$condition, &true, $message) }};
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: std::path::PathBuf,
        machine: MachineStore,
        store: WorkspaceStore,
        run_id: String,
    }

    fn fixture() -> Result<Fixture, String> {
        let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = dir.path().join("workspace");
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let config = LatticeConfig::default();
        let machine = MachineStore::open_at(&dir.path().join("machine.db"), &config)
            .map_err(|error| error.to_string())?;
        let store = WorkspaceStore::open(&root, config).map_err(|error| error.to_string())?;
        let run = store
            .record_run(&NewRun {
                started_at: 1,
                duration_ms: Some(1),
                request_path: "items/0",
                request_hash: "hash",
                environment: None,
                method: "GET",
                url: "https://example.test",
                status: Some(200),
                error: None,
                req_headers: None,
                res_headers: None,
                req_body: BodyInput::None,
                res_body: BodyInput::None,
                res_content_type: None,
                session_id: None,
                actor: "human",
                tags: None,
                replayed_from: None,
                var_names: None,
            })
            .map_err(|error| error.to_string())?;
        Ok(Fixture {
            _dir: dir,
            root,
            machine,
            store,
            run_id: run.id,
        })
    }

    #[test]
    fn validate_name_accepts_and_rejects() {
        assert!(validate_name("auth-ok_1.2").is_ok(), "valid name");
        for bad in ["", "has space", "slash/name", &"a".repeat(65)] {
            assert_eq!(
                validate_name(bad).err().map(|error| error.category),
                Some("invalid_arguments"),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn parse_value_reports_corruption() {
        assert!(parse_value("{\"runId\":\"x\"}").is_ok(), "valid json");
        let error = parse_value("not json");
        assert_eq!(
            error.err().map(|error| error.category),
            Some("lattice_error"),
            "malformed pin"
        );
    }

    #[test]
    fn set_target_and_key_helpers() -> Result<(), String> {
        check!(key("auth") == "pin.auth", "key prefix");
        check!(
            set_target(&["a".to_owned()]).ok() == Some(("a", None)),
            "single"
        );
        check!(
            set_target(&["a".to_owned(), "p".to_owned()]).ok() == Some(("a", Some("p"))),
            "with path"
        );
        check!(
            set_target(&[]).is_err()
                && set_target(&["a".to_owned(), "b".to_owned(), "c".to_owned()]).is_err(),
            "arity"
        );
        Ok(())
    }

    #[test]
    fn write_get_list_delete_pin_round_trip() -> Result<(), String> {
        let fx = fixture()?;
        let written = write_pin(&fx.machine, &fx.store, &fx.run_id, "auth-ok")
            .map_err(|error| error.message)?;
        check!(written.json.get("pin").is_some(), "write output has pin");
        let path = fx.root.to_str();
        let read = read_pin(&fx.machine, "auth-ok", path).map_err(|error| error.message)?;
        check!(
            json_ext::field(read.json.get("pin").unwrap_or(&Value::Null), "dangling") == false,
            "pin not dangling"
        );
        let listed = list_pins(&fx.machine, path).map_err(|error| error.message)?;
        let pins = json_ext::field(&listed.json, "pins")
            .as_array()
            .cloned()
            .unwrap_or_default();
        check!(pins.len() == 1, "one pin listed");
        let deleted = delete_pin(&fx.machine, "auth-ok").map_err(|error| error.message)?;
        check!(
            json_ext::field(&deleted.json, "deleted") == true,
            "deleted true"
        );
        let again = delete_pin(&fx.machine, "auth-ok").map_err(|error| error.message)?;
        check!(
            json_ext::field(&again.json, "deleted") == false,
            "deleted false"
        );
        Ok(())
    }

    #[test]
    fn write_pin_reports_missing_run_and_read_missing_pin() -> Result<(), String> {
        let fx = fixture()?;
        let missing_run = write_pin(&fx.machine, &fx.store, "01ARZ3NDEKTSV4RRFFQ69G5FAV", "auth");
        check!(
            missing_run.err().map(|error| error.category) == Some("run_not_found"),
            "missing run category"
        );
        let missing_pin = read_pin(&fx.machine, "absent", None);
        check!(
            missing_pin.err().map(|error| error.category) == Some("pin_not_found"),
            "missing pin category"
        );
        Ok(())
    }

    #[test]
    fn dangling_distinguishes_other_workspace_and_missing_run() -> Result<(), String> {
        let fx = fixture()?;
        let path = fx.root.to_str();
        let other = json!({"runId": fx.run_id, "workspaceId": "other"});
        check!(
            dangling(&other, path)
                .map_err(|error| error.message)?
                .is_none(),
            "other workspace unknown"
        );
        let missing =
            json!({"runId": "01ARZ3NDEKTSV4RRFFQ69G5FAV", "workspaceId": fx.store.workspace_id()});
        check!(
            dangling(&missing, path).map_err(|error| error.message)? == Some(true),
            "missing run dangling"
        );
        let malformed = json!({});
        check!(
            dangling(&malformed, path).map_err(|error| error.message)? == Some(true),
            "malformed dangling"
        );
        check!(
            dangling(&missing, Some("/nonexistent/path"))
                .map_err(|error| error.message)?
                .is_none(),
            "no path resolves"
        );
        Ok(())
    }

    #[test]
    fn pin_dispatch_reports_argument_errors() {
        check_dispatch(&[], "invalid_arguments", "no args");
        check_dispatch(&["not-a-ulid"], "invalid_arguments", "bad ulid");
        check_dispatch(
            &["01ARZ3NDEKTSV4RRFFQ69G5FAV"],
            "invalid_arguments",
            "missing as",
        );
        check_dispatch(&["get", "a", "b", "c"], "invalid_arguments", "get arity");
        check_dispatch(&["list", "a", "b"], "invalid_arguments", "list arity");
        check_dispatch(&["delete"], "invalid_arguments", "delete arity");
        check_dispatch(
            &["01ARZ3NDEKTSV4RRFFQ69G5FAV", "x", "y"],
            "invalid_arguments",
            "set arity",
        );
    }

    fn check_dispatch(args: &[&str], category: &str, label: &str) {
        let owned: Vec<String> = args.iter().map(|item| (*item).to_owned()).collect();
        assert_eq!(
            pin(&owned).err().map(|error| error.category),
            Some(category),
            "{label}"
        );
    }
}
