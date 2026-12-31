//! Probe CLI command integration tests.

#[path = "acceptance_cli.rs"]
mod acceptance_cli;
#[path = "common/dirs.rs"]
mod dirs_helper;
#[path = "common/fixture.rs"]
mod fixture_helper;
#[path = "../benches/support/fixtures.rs"]
mod fixtures;
#[path = "common/json.rs"]
mod json_helper;
#[path = "common/probe.rs"]
mod probe_helper;
#[path = "common/run_json.rs"]
mod run_json_helper;
#[path = "common/run_stdin.rs"]
mod run_stdin_helper;
#[path = "common/runtime_fixtures.rs"]
mod runtime_fixtures_helper;
#[path = "common/server.rs"]
mod server_helper;
#[path = "common/sources.rs"]
mod sources_helper;
#[path = "common/temp.rs"]
mod temp_helper;

use std::{fs, path::PathBuf};

use probe_core::Workspace;
use probe_http::MAX_IN_MEMORY_RESPONSE_BYTES;
use probe_opencollection::parse;
use serde_json::Value;

use dirs_helper::copy_directory;
use fixture_helper::fixture;
use json_helper::at;
use probe_helper::probe;
use run_json_helper::run_json;
use run_stdin_helper::run_with_stdin;
use runtime_fixtures_helper::{runtime_fixture, runtime_variables_fixture};
use server_helper::{serve_once, serve_redirect};
use sources_helper::{postman_fixture, yaak_fixture};
use temp_helper::temporary_path;

#[test]
fn help_starts_successfully() {
    let output = probe().arg("--help").output().unwrap();

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("collection validate"));
    assert!(output.stderr.is_empty());
}

#[test]
fn validates_unbundled_workspace_as_json() {
    let output = probe()
        .args(["collection", "validate"])
        .arg(fixture("unbundled"))
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["valid"]), true);
    assert_eq!(at(&value, &["collection", "name"]), "Unbundled fixture");
    assert_eq!(at(&value, &["counts", "requests"]), 2);
    assert_eq!(at(&value, &["counts", "folders"]), 1);
    assert_eq!(at(&value, &["counts", "environments"]), 1);
}

#[test]
fn creates_a_bundled_collection_as_json() {
    let path = temporary_path("pets.yml");
    let value = run_json(&[
        "collection",
        "create",
        path.to_str().unwrap(),
        "--name",
        "Pet Store",
    ]);

    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["created"]), true);
    assert_eq!(at(&value, &["collection", "name"]), "Pet Store");
    assert_eq!(at(&value, &["counts", "requests"]), 0);
    assert_eq!(at(&value, &["counts", "folders"]), 0);
    assert_eq!(at(&value, &["counts", "environments"]), 0);
    let created = PathBuf::from(at(&value, &["path"]).as_str().unwrap());
    assert!(created.is_file());
    let loaded = probe()
        .args(["collection", "validate"])
        .arg(&created)
        .arg("--json")
        .output()
        .unwrap();
    assert!(loaded.status.success());
    fs::remove_file(created).unwrap();
}

#[test]
fn create_refuses_to_overwrite_an_existing_file() {
    let path = temporary_path("existing.yml");
    fs::write(&path, "keep me\n").unwrap();
    let output = probe()
        .args(["collection", "create"])
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
    assert_eq!(fs::read_to_string(&path).unwrap(), "keep me\n");
    fs::remove_file(path).unwrap();
}

#[test]
fn imports_a_yaak_export_as_bundled_opencollection_json() {
    let destination = temporary_path("yaak-import.yml");
    let output = probe()
        .args(["collection", "import", "yaak"])
        .arg(yaak_fixture("export-v4.json"))
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["imported"]), true);
    assert_eq!(at(&value, &["partial"]), false);
    assert_eq!(at(&value, &["sourceFormat"]), "yaak_export");
    assert_eq!(at(&value, &["workspace", "id"]), "wk_1");
    assert_eq!(at(&value, &["counts", "requests"]), 1);
    assert_eq!(at(&value, &["counts", "folders"]), 1);
    assert_eq!(at(&value, &["counts", "environments"]), 1);
    assert!(destination.is_file());

    let validate = probe()
        .args(["collection", "validate"])
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert!(validate.status.success());
    fs::remove_file(destination).unwrap();
}

#[test]
fn imports_a_postman_v21_collection_as_bundled_opencollection_json() {
    let destination = temporary_path("postman-import.yml");
    let output = probe()
        .args(["collection", "import", "postman"])
        .arg(postman_fixture("collection-v2.1.json"))
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["imported"]), true);
    assert_eq!(at(&value, &["partial"]), false);
    assert_eq!(at(&value, &["sourceFormat"]), "postman_collection_v2_1");
    assert_eq!(at(&value, &["collection", "id"]), "pm_v21");
    assert_eq!(at(&value, &["counts", "requests"]), 1);
    assert_eq!(at(&value, &["counts", "folders"]), 1);
    assert_eq!(at(&value, &["counts", "environments"]), 1);
    assert_eq!(
        at(&value, &["collectionVariablesEnvironment"]),
        "Postman Collection Variables"
    );
    assert!(destination.is_file());

    let validate = probe()
        .args(["collection", "validate"])
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert!(validate.status.success());
    fs::remove_file(destination).unwrap();
}

#[test]
fn postman_import_is_strict_and_never_overwrites() {
    let destination = temporary_path("postman-lossy.yml");
    let source = postman_fixture("collection-lossy.json");
    let strict = probe()
        .args(["collection", "import", "postman"])
        .arg(&source)
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(strict.status.code(), Some(8));
    assert!(!destination.exists());

    let partial = probe()
        .args(["collection", "import", "postman"])
        .arg(&source)
        .arg(&destination)
        .args(["--allow-partial", "--json"])
        .output()
        .unwrap();
    assert!(partial.status.success());
    let value: Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert_eq!(at(&value, &["partial"]), true);

    fs::write(&destination, "keep me\n").unwrap();
    let conflict = probe()
        .args(["collection", "import", "postman"])
        .arg(postman_fixture("collection-v2.json"))
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert_eq!(conflict.status.code(), Some(2));
    let conflict_json: Value = serde_json::from_slice(&conflict.stdout).unwrap();
    assert_eq!(
        at(&conflict_json, &["error", "category"]),
        "invalid_arguments"
    );
    assert!(conflict.stderr.is_empty());
    assert_eq!(fs::read_to_string(&destination).unwrap(), "keep me\n");
    fs::remove_file(destination).unwrap();
}

#[test]
fn malformed_and_unsupported_postman_sources_are_invalid_imports() {
    for (fixture_name, suffix) in [
        ("malformed.json", "postman-malformed.yml"),
        ("collection-v3.json", "postman-v3.yml"),
    ] {
        let destination = temporary_path(suffix);
        let output = probe()
            .args(["collection", "import", "postman"])
            .arg(postman_fixture(fixture_name))
            .arg(&destination)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&value, &["error", "category"]), "invalid_import");
        assert!(!destination.exists());
    }
}

#[test]
fn postman_human_output_is_stable_and_stays_on_stdout() {
    let destination = temporary_path("postman-human.yml");
    let output = probe()
        .args(["collection", "import", "postman"])
        .arg(postman_fixture("collection-v2.json"))
        .arg(&destination)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let persisted = destination.canonicalize().unwrap();
    assert_eq!(
        stdout,
        format!(
            "Imported Postman collection\nName: Postman V2\nPath: {}\nRequests: 1\nFolders: 0\nEnvironments: 0\nCollection variables environment: none\nWarnings: 0\n",
            persisted.display()
        )
    );
    fs::remove_file(destination).unwrap();
}

#[test]
fn workspace_option_is_rejected_for_postman_import() {
    let destination = temporary_path("postman-workspace.yml");
    let output = probe()
        .args(["collection", "import", "postman"])
        .arg(postman_fixture("collection-v2.json"))
        .arg(&destination)
        .args(["--workspace", "wk_1", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
    assert!(!destination.exists());
}

#[test]
fn yaak_import_is_strict_by_default() {
    let source = temporary_path("yaak-lossy.json");
    let destination = temporary_path("yaak-lossy.yml");
    fs::write(
        &source,
        r#"{"yaakSchema":4,"resources":{"workspaces":[{"model":"workspace","id":"wk_1","name":"Mixed"}],"grpcRequests":[{"model":"grpc_request","id":"gr_1","workspaceId":"wk_1"}]}}"#,
    )
    .unwrap();

    let strict = probe()
        .args(["collection", "import", "yaak"])
        .arg(&source)
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(strict.status.code(), Some(8));
    let strict_json: Value = serde_json::from_slice(&strict.stdout).unwrap();
    assert_eq!(
        at(&strict_json, &["error", "category"]),
        "unsupported_import"
    );
    assert_eq!(
        at(
            &strict_json,
            &["error", "details", "diagnostics", "0", "code"]
        ),
        "unsupported_resource"
    );
    assert!(!destination.exists());

    fs::remove_file(source).unwrap();
}

#[test]
fn yaak_import_partial_mode_is_explicit() {
    let source = temporary_path("yaak-lossy-partial.json");
    let destination = temporary_path("yaak-lossy-partial.yml");
    fs::write(
        &source,
        r#"{"yaakSchema":4,"resources":{"workspaces":[{"model":"workspace","id":"wk_1","name":"Mixed"}],"grpcRequests":[{"model":"grpc_request","id":"gr_1","workspaceId":"wk_1"}]}}"#,
    )
    .unwrap();

    let partial = probe()
        .args(["collection", "import", "yaak"])
        .arg(&source)
        .arg(&destination)
        .args(["--allow-partial", "--json"])
        .output()
        .unwrap();
    assert!(partial.status.success());
    let partial_json: Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert_eq!(at(&partial_json, &["partial"]), true);
    assert_eq!(at(&partial_json, &["warnings", "0", "severity"]), "lossy");

    fs::remove_file(source).unwrap();
    fs::remove_file(destination).unwrap();
}
#[test]
fn yaak_import_lists_multiple_workspaces_and_never_overwrites() {
    let source = temporary_path("yaak-multi.json");
    let destination = temporary_path("yaak-existing.yml");
    fs::write(
        &source,
        r#"{"yaakSchema":4,"resources":{"workspaces":[{"model":"workspace","id":"wk_a","name":"A"},{"model":"workspace","id":"wk_b","name":"B"}]}}"#,
    )
    .unwrap();

    let ambiguous = probe()
        .args(["collection", "import", "yaak"])
        .arg(&source)
        .arg(&destination)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(ambiguous.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&ambiguous.stdout).unwrap();
    assert_eq!(
        at(&value, &["error", "category"]),
        "workspace_selection_required"
    );
    assert_eq!(
        at(&value, &["error", "details", "workspaces", "1", "id"]),
        "wk_b"
    );

    fs::write(&destination, "keep me\n").unwrap();
    let conflict = probe()
        .args(["collection", "import", "yaak"])
        .arg(&source)
        .arg(&destination)
        .args(["--workspace", "wk_b", "--json"])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    assert_eq!(fs::read_to_string(&destination).unwrap(), "keep me\n");

    fs::remove_file(source).unwrap();
    fs::remove_file(destination).unwrap();
}

#[test]
fn sets_environment_variables_as_json() {
    let workspace = temporary_path("phase-env-workspace.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let output = probe()
        .args(["environment", "set"])
        .arg(&workspace)
        .args([
            "--environment",
            "development",
            "--name",
            "token",
            "--value",
            "rotated",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["environment"]), "development");
    assert_eq!(at(&value, &["name"]), "token");
    assert_eq!(at(&value, &["operation"]), "set");
    assert_eq!(at(&value, &["value"]), "rotated");
    fs::remove_file(workspace).unwrap();
}

#[test]
fn unsets_environment_variables_as_json() {
    let workspace = temporary_path("phase-env-unset.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let set = probe()
        .args(["environment", "set"])
        .arg(&workspace)
        .args([
            "--environment",
            "development",
            "--name",
            "host",
            "--value",
            "local.example.com",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(set.status.success());

    let unset = probe()
        .args(["environment", "unset"])
        .arg(&workspace)
        .args(["--environment", "development", "--name", "host", "--json"])
        .output()
        .unwrap();
    assert!(unset.status.success());
    let value: Value = serde_json::from_slice(&unset.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["operation"]), "unset");
    assert_eq!(at(&value, &["environment"]), "development");
    assert_eq!(at(&value, &["name"]), "host");
    assert!(value.get("value").is_none());
    fs::remove_file(workspace).unwrap();
}

#[test]
fn resolves_request_with_selected_environment() {
    let resolved = probe()
        .args(["request", "get"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/0")
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();
    assert!(resolved.status.success());
    let value: Value = serde_json::from_slice(&resolved.stdout).unwrap();
    assert_eq!(
        at(&value, &["headers", "0", "value"]),
        "Bearer development-token"
    );
    assert_eq!(at(&value, &["url"]), "https://dev.example.com/au/users");
}

#[test]
fn environment_set_reports_missing_environment_and_secret() {
    let missing = probe()
        .args(["environment", "set"])
        .arg(fixture("phase4-environments.yml"))
        .args([
            "--environment",
            "production",
            "--name",
            "token",
            "--value",
            "nope",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "environment_not_found");
    assert_eq!(at(&value, &["error", "exitCode"]), 5);

    let secret = probe()
        .args(["environment", "set"])
        .arg(fixture("phase4-environments.yml"))
        .args([
            "--environment",
            "development",
            "--name",
            "secretToken",
            "--value",
            "nope",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(secret.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&secret.stdout).unwrap();
    assert_eq!(
        at(&value, &["error", "category"]),
        "secret_variable_unavailable"
    );
}

#[test]
fn environment_unset_and_invalid_arguments_report_stable_errors() {
    let unset_missing = probe()
        .args(["environment", "unset"])
        .arg(fixture("phase4-environments.yml"))
        .args([
            "--environment",
            "development",
            "--name",
            "baseUrl",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(unset_missing.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&unset_missing.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "variable_not_found");

    let invalid = probe()
        .args(["environment", "set"])
        .arg(fixture("phase4-environments.yml"))
        .args(["--json"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

#[test]
fn lists_environments_as_json() {
    let output = probe()
        .args(["environment", "list"])
        .arg(fixture("phase4-environments.yml"))
        .arg("--json")
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["environments"]).as_array().unwrap().len(), 2);
    assert_eq!(at(&value, &["environments", "0", "name"]), "base");
    assert_eq!(at(&value, &["environments", "1", "name"]), "development");
    assert_eq!(at(&value, &["environments", "1", "extends"]), "base");
}

#[test]
fn creates_environment_as_json() {
    let workspace = temporary_path("phase-env-create.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let output = probe()
        .args(["environment", "create"])
        .arg(&workspace)
        .args(["--name", "staging", "--extends", "base", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["environment"]), "staging");
    assert_eq!(at(&value, &["extends"]), "base");
    assert_eq!(at(&value, &["operation"]), "create");

    let list = probe()
        .args(["environment", "list"])
        .arg(&workspace)
        .arg("--json")
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(at(&listed, &["environments"]).as_array().unwrap().len(), 3);
    assert_eq!(at(&listed, &["environments", "2", "name"]), "staging");
    assert_eq!(at(&listed, &["environments", "2", "extends"]), "base");

    fs::remove_file(workspace).unwrap();
}

#[test]
fn environment_create_has_stable_errors() {
    let duplicate = probe()
        .args(["environment", "create"])
        .arg(fixture("phase4-environments.yml"))
        .args(["--name", "development", "--json"])
        .output()
        .unwrap();
    assert_eq!(duplicate.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&duplicate.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "duplicate_environment");

    let missing_parent = probe()
        .args(["environment", "create"])
        .arg(fixture("phase4-environments.yml"))
        .args(["--name", "staging", "--extends", "missing", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_parent.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&missing_parent.stdout).unwrap();
    assert_eq!(
        at(&value, &["error", "category"]),
        "parent_environment_not_found"
    );

    let invalid = probe()
        .args(["environment", "create"])
        .arg(fixture("phase4-environments.yml"))
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

#[test]
fn deletes_environment_as_json() {
    let workspace = temporary_path("phase-env-delete.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let output = probe()
        .args(["environment", "delete"])
        .arg(&workspace)
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["environment"]), "development");
    assert_eq!(at(&value, &["operation"]), "delete");

    let list = probe()
        .args(["environment", "list"])
        .arg(&workspace)
        .arg("--json")
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(at(&listed, &["environments"]).as_array().unwrap().len(), 1);
    assert_eq!(at(&listed, &["environments", "0", "name"]), "base");

    fs::remove_file(workspace).unwrap();
}

#[test]
fn renames_environment_as_json() {
    let workspace = temporary_path("phase-env-rename.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let output = probe()
        .args(["environment", "rename"])
        .arg(&workspace)
        .args([
            "--environment",
            "development",
            "--name",
            "staging",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["environment"]), "staging");
    assert_eq!(at(&value, &["previousEnvironment"]), "development");
    assert_eq!(at(&value, &["operation"]), "rename");

    let list = probe()
        .args(["environment", "list"])
        .arg(&workspace)
        .arg("--json")
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(at(&listed, &["environments"]).as_array().unwrap().len(), 2);
    assert_eq!(at(&listed, &["environments", "0", "name"]), "base");
    assert_eq!(at(&listed, &["environments", "1", "name"]), "staging");
    assert_eq!(at(&listed, &["environments", "1", "extends"]), "base");

    fs::remove_file(workspace).unwrap();
}

#[test]
fn deletes_unbundled_environment_leaf() {
    let workspace = temporary_path("phase-env-unbundled-delete");
    copy_directory(&fixture("unbundled"), &workspace).unwrap();

    let output = probe()
        .args(["environment", "delete"])
        .arg(&workspace)
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["environment"]), "development");
    assert_eq!(at(&value, &["operation"]), "delete");
    assert!(!workspace.join("environments/development.yml").exists());
    assert!(workspace.join("opencollection.yml").exists());

    let list = probe()
        .args(["environment", "list"])
        .arg(&workspace)
        .arg("--json")
        .output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert!(
        at(&listed, &["environments"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    fs::remove_dir_all(workspace).unwrap();
}

#[test]
fn environment_delete_and_rename_report_missing_errors() {
    let workspace = temporary_path("phase-env-missing-errors.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let missing = probe()
        .args(["environment", "delete"])
        .arg(&workspace)
        .args(["--environment", "production", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(5));
    assert!(missing.stderr.is_empty());
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "environment_not_found");
    assert_eq!(at(&value, &["error", "exitCode"]), 5);

    let missing_rename = probe()
        .args(["environment", "rename"])
        .arg(&workspace)
        .args(["--environment", "production", "--name", "staging", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_rename.status.code(), Some(5));
    assert!(missing_rename.stderr.is_empty());
    let value: Value = serde_json::from_slice(&missing_rename.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "environment_not_found");
    assert_eq!(at(&value, &["error", "exitCode"]), 5);
    fs::remove_file(workspace).unwrap();
}

#[test]
fn environment_rename_rejects_duplicate_name() {
    let workspace = temporary_path("phase-env-duplicate-errors.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();

    let duplicate = probe()
        .args(["environment", "rename"])
        .arg(&workspace)
        .args(["--environment", "development", "--name", "base", "--json"])
        .output()
        .unwrap();
    assert_eq!(duplicate.status.code(), Some(5));
    assert!(duplicate.stderr.is_empty());
    let value: Value = serde_json::from_slice(&duplicate.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "duplicate_environment");
    assert_eq!(at(&value, &["error", "exitCode"]), 5);
    fs::remove_file(workspace).unwrap();
}

#[test]
fn environment_delete_and_rename_reject_in_use() {
    let workspace = temporary_path("phase-env-in-use-errors.yml");
    fs::copy(fixture("phase4-environments.yml"), &workspace).unwrap();
    let original = fs::read(&workspace).unwrap();
    for (action, extra) in [("delete", None), ("rename", Some(("--name", "shared")))] {
        let mut command = probe();
        command.args(["environment", action]).arg(&workspace).args([
            "--environment",
            "base",
            "--json",
        ]);
        if let Some((flag, value)) = extra {
            command.args([flag, value]);
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(5), "{action}");
        assert!(output.stderr.is_empty(), "{action}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&value, &["error", "category"]), "environment_in_use");
        assert_eq!(at(&value, &["error", "exitCode"]), 5);
        assert_eq!(
            at(&value, &["error", "message"]),
            "environment 'base' is extended by another environment"
        );
        assert_eq!(fs::read(&workspace).unwrap(), original);
    }
    fs::remove_file(workspace).unwrap();
}

#[test]
fn environment_delete_requires_environment() {
    let missing_environment = probe()
        .args(["environment", "delete"])
        .arg(fixture("phase4-environments.yml"))
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(missing_environment.status.code(), Some(2));
    assert!(missing_environment.stderr.is_empty());
    let value: Value = serde_json::from_slice(&missing_environment.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
    assert_eq!(at(&value, &["error", "exitCode"]), 2);
}

#[test]
fn environment_rename_requires_environment_and_name() {
    let missing_name = probe()
        .args(["environment", "rename"])
        .arg(fixture("phase4-environments.yml"))
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_name.status.code(), Some(2));
    assert!(missing_name.stderr.is_empty());
    let value: Value = serde_json::from_slice(&missing_name.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
    assert_eq!(at(&value, &["error", "exitCode"]), 2);

    let missing_rename_environment = probe()
        .args(["environment", "rename"])
        .arg(fixture("phase4-environments.yml"))
        .args(["--name", "staging", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_rename_environment.status.code(), Some(2));
    assert!(missing_rename_environment.stderr.is_empty());
    let value: Value = serde_json::from_slice(&missing_rename_environment.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
    assert_eq!(at(&value, &["error", "exitCode"]), 2);
}

#[test]
fn lists_requests_deterministically_as_json() {
    let path = fixture("unbundled");
    let first = probe()
        .args(["request", "list"])
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();
    let second = probe()
        .args(["request", "list"])
        .arg(&path)
        .arg("--json")
        .output()
        .unwrap();

    assert!(first.status.success());
    assert!(first.stderr.is_empty());
    assert_eq!(first.stdout, second.stdout);
    let value: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(at(&value, &["requests", "0", "selector"]), "health.yml");
    assert_eq!(
        at(&value, &["requests", "1", "selector"]),
        "users/list-users.yml"
    );
}

#[test]
fn reads_a_bundled_workspace_from_stdin() {
    let source = fs::read(fixture("phase1-bundled.yml")).unwrap();
    let output = run_with_stdin(&["request", "list", "-", "--json"], &source).unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(
        at(&value, &["requests", "0", "selector"]),
        "items/0/items/0"
    );
    assert_eq!(at(&value, &["requests", "1", "selector"]), "items/1");
}

#[test]
fn quiet_mode_suppresses_success_output() {
    let output = probe()
        .args(["collection", "validate"])
        .arg(fixture("unbundled"))
        .arg("--quiet")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
}

#[test]
fn gets_request_by_repository_selector() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("unbundled"))
        .arg("users/list-users.yml")
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["name"]), "List users");
    assert_eq!(at(&value, &["method"]), "GET");
    assert_eq!(at(&value, &["headers", "0", "name"]), "Accept");
    assert_eq!(at(&value, &["queryParameters", "0", "name"]), "limit");
    assert!(at(&value, &["environment"]).is_null());
}

#[test]
fn gets_path_parameters_in_json_output() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("phase1-bundled.yml"))
        .arg("items/0/items/0")
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["pathParameters", "0", "name"]), "ownerId");
    assert_eq!(at(&value, &["pathParameters", "0", "value"]), "42");
}

#[test]
fn sets_and_persists_request_fields_as_json() {
    let workspace = temporary_path("phase7-workspace.yml");
    fs::copy(fixture("phase1-round-trip.yml"), &workspace).unwrap();
    let output = probe()
        .args(["request", "set"])
        .arg(&workspace)
        .arg("items/0")
        .args([
            "--name",
            "Replace pet",
            "--method",
            "PUT",
            "--url",
            "https://api.example.com/pets/42",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["selector"]), "items/0");
    assert_eq!(at(&value, &["name"]), "Replace pet");
    assert_eq!(at(&value, &["method"]), "PUT");
    assert_eq!(at(&value, &["url"]), "https://api.example.com/pets/42");

    let inspect = probe()
        .args(["request", "get"])
        .arg(&workspace)
        .args(["items/0", "--json"])
        .output()
        .unwrap();
    assert!(inspect.status.success());
    let reloaded: Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(at(&reloaded, &["name"]), "Replace pet");
    assert_eq!(at(&reloaded, &["method"]), "PUT");
    assert_eq!(at(&reloaded, &["url"]), "https://api.example.com/pets/42");
    let saved = fs::read_to_string(&workspace).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(saved.contains("runtime:"));
    fs::remove_file(workspace).unwrap();
}

#[test]
fn set_requires_at_least_one_explicit_field() {
    let output = probe()
        .args(["request", "set"])
        .arg(fixture("phase1-round-trip.yml"))
        .args(["items/0", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

fn assert_read_only(
    fixture_name: &str,
    arguments: &[&str],
) -> Result<(), Box<dyn std::error::Error>> {
    let source = fs::read(fixture(fixture_name))?;
    let output = run_with_stdin(arguments, &source)?;
    if output.status.code() != Some(7) {
        return Err(std::io::Error::other(format!(
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        ))
        .into());
    }
    if !output.stderr.is_empty() {
        return Err(std::io::Error::other(format!("{arguments:?} wrote stderr")).into());
    }
    let value: Value = serde_json::from_slice(&output.stdout)?;
    if at(&value, &["error", "exitCode"]) != 7 {
        return Err(std::io::Error::other("exitCode should be 7").into());
    }
    if at(&value, &["error", "category"]) != "persistence_read_only" {
        return Err(std::io::Error::other("category should be persistence_read_only").into());
    }
    Ok(())
}

#[test]
fn mutating_request_commands_reject_stdin_as_read_only() {
    let request_set = [
        "request",
        "set",
        "-",
        "items/0",
        "--url",
        "https://example.com/updated",
        "--json",
    ];
    let request_create = ["request", "create", "-", "--name", "Read only", "--json"];
    assert_read_only("phase1-round-trip.yml", &request_set).unwrap();
    assert_read_only("phase16-bundled.yml", &request_create).unwrap();
}

#[test]
fn mutating_environment_commands_reject_stdin_as_read_only() {
    let cases: &[&[&str]] = &[
        &[
            "environment",
            "set",
            "-",
            "--environment",
            "development",
            "--name",
            "token",
            "--value",
            "rotated",
            "--json",
        ],
        &["environment", "create", "-", "--name", "staging", "--json"],
        &[
            "environment",
            "delete",
            "-",
            "--environment",
            "development",
            "--json",
        ],
        &[
            "environment",
            "rename",
            "-",
            "--environment",
            "development",
            "--name",
            "staging",
            "--json",
        ],
    ];
    for arguments in cases {
        assert_read_only("phase4-environments.yml", arguments).unwrap();
    }
}

#[test]
fn gets_request_resolved_with_selected_environment() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/0")
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["environment"]), "development");
    assert_eq!(at(&value, &["url"]), "https://dev.example.com/au/users");
    assert_eq!(
        at(&value, &["headers", "0", "value"]),
        "Bearer development-token"
    );
    assert_eq!(at(&value, &["queryParameters", "0", "value"]), "au");
    assert_eq!(
        at(&value, &["body", "value", "data"]),
        "{\"tenant\":\"au\"}"
    );
    assert_eq!(
        at(&value, &["authentication", "properties", "token"]),
        "development-token"
    );
}

fn expected_variables_json() -> Value {
    serde_json::json!([
        {
            "name": "baseUrl",
            "defined": true,
            "secret": false,
            "usages": [{ "location": "url" }]
        },
        {
            "name": "tenant",
            "defined": true,
            "secret": false,
            "usages": [
                { "location": "url" },
                { "location": "query_parameter", "name": "tenant" },
                { "location": "body" }
            ]
        },
        {
            "name": "token",
            "defined": true,
            "secret": false,
            "usages": [
                { "location": "header", "name": "Authorization" },
                { "location": "authentication", "name": "token" }
            ]
        }
    ])
}

#[test]
fn discovers_request_variables_as_versioned_deterministic_json() {
    let command = || {
        probe()
            .args(["request", "variables"])
            .arg(fixture("phase4-environments.yml"))
            .arg("items/0")
            .args(["--environment", "development", "--json"])
            .output()
            .unwrap()
    };
    let first = command();
    let second = command();

    assert!(first.status.success());
    assert!(first.stderr.is_empty());
    assert_eq!(first.stdout, second.stdout);
    let value: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["variables"]), expected_variables_json());
}

#[test]
fn discovers_missing_and_secret_variables_without_resolving_values() {
    for (selector, name, defined, secret) in [
        ("items/1", "missing", false, false),
        ("items/2", "secretToken", true, true),
    ] {
        let output = probe()
            .args(["request", "variables"])
            .arg(fixture("phase4-environments.yml"))
            .arg(selector)
            .args(["--environment", "development", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{selector}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        let variables = at(&value, &["variables"]);
        let variable = variables
            .as_array()
            .unwrap()
            .iter()
            .find(|variable| at(variable, &["name"]) == name)
            .unwrap();
        assert_eq!(at(variable, &["defined"]), defined);
        assert_eq!(at(variable, &["secret"]), secret);
    }

    let missing_environment = probe()
        .args(["request", "variables"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/0")
        .args(["--environment", "missing", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_environment.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&missing_environment.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "environment_not_found");
}

#[test]
fn renders_request_variables_for_humans_and_rejects_runtime_values() {
    let output = probe()
        .args(["request", "variables"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/2")
        .args(["--environment", "development"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "NAME\tDEFINED\tSECRET\tUSED IN\nbaseUrl\ttrue\tfalse\turl\nsecretToken\ttrue\ttrue\theader: Authorization\n"
    );

    let rejected = probe()
        .args(["request", "variables"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/2")
        .args(["--var", "secretToken=must-not-appear", "--json"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&rejected.stdout).contains("must-not-appear"));
}

#[test]
fn reports_environment_resolution_errors() {
    for (selector, environment, category) in [
        ("items/0", "production", "environment_not_found"),
        ("items/2", "development", "secret_variable_unavailable"),
    ] {
        let output = probe()
            .args(["request", "get"])
            .arg(fixture("phase4-environments.yml"))
            .arg(selector)
            .args(["--environment", environment, "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(5), "{category}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&value, &["error", "category"]), category);
    }
}

#[test]
fn get_preserves_undefined_request_variables() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/1")
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["url"]), "https://dev.example.com/{{missing}}");
}

#[test]
fn strict_variables_rejects_undefined_request_variables() {
    for action in ["get", "run"] {
        let output = probe()
            .args(["request", action])
            .arg(fixture("phase4-environments.yml"))
            .arg("items/1")
            .args([
                "--environment",
                "development",
                "--strict-variables",
                "--json",
            ])
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(5), "{action}");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&value, &["error", "category"]), "missing_variable");
    }

    let output = probe()
        .args(["request", "get"])
        .arg(fixture("phase4-environments.yml"))
        .arg("items/1")
        .args(["--strict-variables", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "missing_variable");
}

#[test]
fn reports_request_not_found_as_structured_error() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("unbundled"))
        .arg("missing.yml")
        .arg("--json")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["error", "exitCode"]), 4);
    assert_eq!(at(&value, &["error", "category"]), "request_not_found");
}

#[test]
fn quiet_mode_preserves_failure_diagnostics_and_status() {
    let output = probe()
        .args(["request", "get"])
        .arg(fixture("unbundled"))
        .arg("missing.yml")
        .arg("--quiet")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(4));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("request_not_found"));
}

#[test]
fn executes_request_as_deterministic_json() {
    let (server_url, server) =
        serve_once(b"{\"result\":\"ok\"}".to_vec(), "application/json").unwrap();
    let workspace = runtime_fixture(&server_url).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args(["--environment", "local", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["request", "method"]), "POST");
    assert_eq!(at(&value, &["response", "status"]), 200);
    assert_eq!(at(&value, &["response", "sizeBytes"]), 15);
    assert_eq!(at(&value, &["response", "body", "encoding"]), "utf8");
    assert_eq!(
        at(&value, &["response", "body", "content"]),
        "{\"result\":\"ok\"}"
    );
    let captured = server.join().unwrap().unwrap();
    assert!(
        captured
            .head
            .starts_with("POST /echo?mode=cli HTTP/1.1\r\n")
    );
    assert!(
        captured
            .head
            .contains("authorization: Bearer cli-token\r\n")
    );
    assert!(captured.head.contains("x-probe: phase-five\r\n"));
    assert_eq!(captured.body, b"{\"source\":\"cli\"}");
    fs::remove_file(workspace).unwrap();
}

#[test]
fn run_uses_runtime_variables_without_an_environment_and_does_not_persist_them() {
    let (server_url, server) = serve_once(Vec::new(), "text/plain").unwrap();
    let workspace = runtime_variables_fixture(&server_url).unwrap();
    let before = fs::read(&workspace).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args(["--var", &format!("serverUrl={server_url}")])
        .args(["--var", "userId=123"])
        .args(["--var", "token=abc=def==", "--json"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    let captured = server.join().unwrap().unwrap();
    assert!(captured.head.starts_with("GET /users/123 HTTP/1.1\r\n"));
    assert!(
        captured
            .head
            .contains("authorization: Bearer abc=def==\r\n")
    );
    assert_eq!(fs::read(&workspace).unwrap(), before);
    fs::remove_file(workspace).unwrap();
}

#[test]
fn run_runtime_variables_override_a_selected_environment_and_last_value_wins() {
    let (server_url, server) = serve_once(Vec::new(), "text/plain").unwrap();
    let workspace = runtime_variables_fixture(&server_url).unwrap();
    let before = fs::read(&workspace).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args([
            "--environment",
            "local",
            "--var",
            "userId=123",
            "--var",
            "userId=456",
            "--var",
            "token=override",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let captured = server.join().unwrap().unwrap();
    assert!(captured.head.starts_with("GET /users/456 HTTP/1.1\r\n"));
    assert!(captured.head.contains("authorization: Bearer override\r\n"));
    assert_eq!(fs::read(&workspace).unwrap(), before);
    fs::remove_file(workspace).unwrap();
}

#[test]
fn run_rejects_malformed_runtime_variables_without_exposing_the_value() {
    for value in ["missing-separator", "=secret-value"] {
        let output = probe()
            .args(["request", "run"])
            .arg(fixture("phase-runtime-variables.yml"))
            .args(["items/0", "--var", value, "--json"])
            .output()
            .unwrap();

        assert_eq!(output.status.code(), Some(2));
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&json, &["error", "category"]), "invalid_arguments");
        assert!(
            !at(&json, &["error", "message"])
                .as_str()
                .unwrap()
                .contains(value)
        );
    }
}

#[test]
fn writes_response_body_to_an_explicit_file() {
    let response_body = vec![0, 159, 146, 150];
    let (server_url, server) =
        serve_once(response_body.clone(), "application/octet-stream").unwrap();
    let workspace = runtime_fixture(&server_url).unwrap();
    let body_output = temporary_path("response.bin");
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args(["--environment", "local", "--output"])
        .arg(&body_output)
        .arg("--json")
        .output()
        .unwrap();

    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["response", "body", "content"]), Value::Null);
    assert_eq!(at(&value, &["response", "body", "omitted"]), false);
    assert_eq!(
        at(&value, &["response", "body", "outputPath"]),
        body_output.to_string_lossy().as_ref()
    );
    assert_eq!(fs::read(&body_output).unwrap(), response_body);
    server.join().unwrap().unwrap();
    fs::remove_file(workspace).unwrap();
    fs::remove_file(body_output).unwrap();
}

#[test]
fn omits_large_response_body_from_stdout() {
    let response_body = vec![b'x'; MAX_IN_MEMORY_RESPONSE_BYTES + 1];
    let (server_url, server) = serve_once(response_body, "text/plain").unwrap();
    let workspace = runtime_fixture(&server_url).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args(["--environment", "local", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(output.stdout.len() < 10_000);
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["response", "body", "content"]), Value::Null);
    assert_eq!(at(&value, &["response", "body", "omitted"]), true);
    assert_eq!(
        at(&value, &["response", "body", "omissionReason"]),
        "too_large"
    );
    server.join().unwrap().unwrap();
    fs::remove_file(workspace).unwrap();
}

#[test]
fn run_sends_undefined_request_variables() {
    let (server_url, server) = serve_once(Vec::new(), "text/plain").unwrap();
    let workspace = temporary_path("undefined-variable.yml");
    let source = fs::read_to_string(fixture("phase4-environments.yml")).unwrap();
    fs::write(&workspace, source.replace("https://{{host}}", &server_url)).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/1")
        .args(["--environment", "development", "--json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert!(
        server
            .join()
            .unwrap()
            .unwrap()
            .head
            .starts_with("GET /%7B%7Bmissing%7D%7D HTTP/1.1\r\n")
    );
    fs::remove_file(workspace).unwrap();
}

#[test]
fn distinguishes_invalid_workspace() {
    let output = probe()
        .args(["collection", "validate"])
        .arg(fixture("does-not-exist.yml"))
        .arg("--json")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_workspace");
}

#[test]
fn distinguishes_invalid_arguments() {
    let output = probe()
        .args(["unknown", "command", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["error", "exitCode"]), 2);
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

#[test]
fn rejects_json_and_quiet_together_as_structured_error() {
    let output = probe()
        .args(["collection", "validate"])
        .arg(fixture("unbundled"))
        .args(["--json", "--quiet"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

#[test]
fn structural_folder_and_request_create_commands_work() {
    let workspace = temporary_path("phase16-cli.yml");
    fs::copy(fixture("phase16-bundled.yml"), &workspace).unwrap();
    let path = workspace.to_str().unwrap();

    let folder = run_json(&["folder", "create", path, "--name", "Destination"]);
    assert_eq!(at(&folder, &["operation"]), "create");
    assert_eq!(at(&folder, &["itemType"]), "folder");
    assert_eq!(at(&folder, &["selector"]), "items/2");
    let folders = run_json(&["folder", "list", path]);
    assert_eq!(at(&folders, &["folders", "0", "selector"]), "items/1");
    assert_eq!(at(&folders, &["folders", "1", "selector"]), "items/2");
    assert!(at(&folders, &["folders", "1", "parent"]).is_null());

    let request = run_json(&[
        "request",
        "create",
        path,
        "--parent",
        "items/2",
        "--index",
        "0",
        "--name",
        "CLI Request",
        "--method",
        "PATCH",
        "--url",
        "https://example.com/cli",
    ]);
    assert_eq!(at(&request, &["selector"]), "items/2/items/0");
    let renamed = run_json(&[
        "request",
        "rename",
        path,
        "items/2/items/0",
        "--name",
        "Renamed CLI Request",
    ]);
    assert_eq!(at(&renamed, &["previousSelector"]), "items/2/items/0");

    fs::remove_file(workspace).unwrap();
}

fn prepared_workspace(suffix: &str) -> std::io::Result<std::path::PathBuf> {
    let workspace = temporary_path(suffix);
    fs::copy(fixture("phase16-bundled.yml"), &workspace)?;
    let Some(path) = workspace.to_str() else {
        return Err(std::io::Error::other("temporary path is not UTF-8"));
    };
    run_json(&["folder", "create", path, "--name", "Destination"]);
    run_json(&[
        "request",
        "create",
        path,
        "--parent",
        "items/2",
        "--index",
        "0",
        "--name",
        "CLI Request",
        "--method",
        "PATCH",
        "--url",
        "https://example.com/cli",
    ]);
    run_json(&[
        "request",
        "rename",
        path,
        "items/2/items/0",
        "--name",
        "Renamed CLI Request",
    ]);
    Ok(workspace)
}

#[test]
fn structural_move_reorder_and_delete_commands_work() {
    let workspace = prepared_workspace("phase16-cli-move.yml").unwrap();
    let path = workspace.to_str().unwrap();

    let moved = run_json(&["request", "move", path, "items/2/items/0", "--index", "0"]);
    assert_eq!(at(&moved, &["selector"]), "items/0");
    let reordered = run_json(&["request", "reorder", path, "items/0", "--index", "2"]);
    assert_eq!(at(&reordered, &["operation"]), "reorder");
    assert_eq!(at(&reordered, &["selector"]), "items/2");
    run_json(&["request", "delete", path, "items/2"]);

    let reordered_folder = run_json(&["folder", "reorder", path, "items/2", "--index", "0"]);
    assert_eq!(at(&reordered_folder, &["selector"]), "items/0");
    let moved_folder = run_json(&[
        "folder", "move", path, "items/0", "--parent", "items/2", "--index", "0",
    ]);
    assert_eq!(at(&moved_folder, &["selector"]), "items/1/items/0");
    let renamed_folder = run_json(&[
        "folder",
        "rename",
        path,
        "items/1/items/0",
        "--name",
        "Renamed Destination",
    ]);
    assert_eq!(at(&renamed_folder, &["selector"]), "items/1/items/0");
    run_json(&["folder", "delete", path, "items/1/items/0"]);

    let saved = fs::read_to_string(&workspace).unwrap();
    assert!(saved.contains("vendor.example"));
    assert!(!saved.contains("Renamed CLI Request"));
    fs::remove_file(workspace).unwrap();
}

#[test]
fn structural_cli_errors_have_stable_categories() {
    let workspace = temporary_path("phase16-cli-errors");
    copy_directory(&fixture("phase16-unbundled"), &workspace).unwrap();
    let output = probe()
        .args(["request", "create"])
        .arg(&workspace)
        .args(["--name", "Alpha", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "duplicate_destination");

    let missing = probe()
        .args(["folder", "move"])
        .arg(&workspace)
        .args(["missing", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(4));
    let value: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "folder_not_found");

    let missing_parent = probe()
        .args(["request", "create"])
        .arg(&workspace)
        .args(["--name", "Child", "--parent", "missing", "--json"])
        .output()
        .unwrap();
    assert_eq!(missing_parent.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&missing_parent.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "destination_not_found");

    let invalid_destination = probe()
        .args(["folder", "move"])
        .arg(&workspace)
        .args(["group", "--parent", "group", "--json"])
        .output()
        .unwrap();
    assert_eq!(invalid_destination.status.code(), Some(2));
    let value: Value = serde_json::from_slice(&invalid_destination.stdout).unwrap();
    assert_eq!(at(&value, &["error", "category"]), "invalid_destination");
    fs::remove_dir_all(workspace).unwrap();
}

#[test]
fn version_flag_prints_workspace_version_and_exits_successfully() {
    for flag in ["--version", "-V"] {
        let output = probe().arg(flag).output().unwrap();

        assert!(output.status.success(), "{flag} should exit 0");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("probe {}\n", env!("CARGO_PKG_VERSION")),
            "{flag} should print the Cargo workspace version"
        );
        assert!(output.stderr.is_empty());
    }
}

#[test]
fn help_still_works_alongside_version_flag() {
    let output = probe().arg("--help").output().unwrap();

    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("collection validate"));
    assert!(String::from_utf8_lossy(&output.stdout).contains("-V, --version"));
    assert!(output.stderr.is_empty());
}

#[test]
fn version_flag_honors_json_output() {
    for flag in ["--version", "-V"] {
        let output = probe().args([flag, "--json"]).output().unwrap();

        assert!(output.status.success(), "{flag} --json should exit 0");
        assert!(output.stderr.is_empty());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(at(&value, &["schemaVersion"]), 1);
        assert_eq!(at(&value, &["name"]), "probe");
        assert_eq!(
            at(&value, &["version"]),
            env!("CARGO_PKG_VERSION"),
            "{flag} --json should print the Cargo workspace version"
        );
    }
}

#[test]
fn version_flag_honors_quiet() {
    for flag in ["--version", "-V"] {
        for quiet_flag in ["--quiet", "-q"] {
            let output = probe().args([flag, quiet_flag]).output().unwrap();

            assert!(output.status.success(), "{flag} {quiet_flag} should exit 0");
            assert!(
                output.stdout.is_empty(),
                "{flag} {quiet_flag} should print nothing"
            );
            assert!(output.stderr.is_empty());
        }
    }
}

#[test]
fn version_flag_still_rejects_json_and_quiet_together() {
    let output = probe()
        .args(["--version", "--json", "--quiet"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["schemaVersion"]), 1);
    assert_eq!(at(&value, &["error", "category"]), "invalid_arguments");
}

#[test]
fn generated_performance_fixtures_are_valid_and_exactly_sized() {
    for request_count in fixtures::WORKSPACE_SIZES {
        let source = fixtures::bundled_workspace(request_count);
        if request_count <= 1_000 {
            let parsed = parse(&source).unwrap();
            let workspace = Workspace::from_collection(parsed.into_collection());
            assert_eq!(workspace.request_count(), request_count);
            assert_eq!(workspace.folder_count(), request_count.div_ceil(100));
        } else {
            assert_eq!(source.matches("name: Request ").count(), request_count);
            assert_eq!(
                source.matches("name: Resource ").count(),
                request_count.div_ceil(100)
            );
        }
    }
}

#[test]
fn request_run_runtime_variables_use_locked_transport_without_redirects() {
    let (redirect_url, redirect) = serve_redirect("http://127.0.0.1:1/redirected").unwrap();
    let workspace = temporary_path("redirect-lock.yml");
    let source = "opencollection: 1.0.0\ninfo:\n  name: Redirect\nbundled: true\nitems:\n  - info:\n      name: Redirect\n      type: http\n      seq: 1\n    http:\n      method: GET\n      url: \"{{serverUrl}}/start\"\n";
    fs::write(&workspace, source).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .args(["--var", &format!("serverUrl={redirect_url}"), "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(at(&value, &["response", "status"]), 302);
    redirect.join().unwrap().unwrap();
    fs::remove_file(workspace).unwrap();
}

#[test]
fn request_run_resolves_relative_file_body_against_workspace_directory() {
    let dir = temporary_path("file-body-dir");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("payload.bin"), b"payload-bytes").unwrap();
    let workspace = dir.join("workspace.yml");
    let (server_url, server) = serve_once(Vec::new(), "text/plain").unwrap();
    let source = format!(
        "opencollection: 1.0.0\ninfo:\n  name: File body\nbundled: true\nitems:\n  - info:\n      name: Upload\n      type: http\n      seq: 1\n    http:\n      method: PUT\n      url: {server_url}/upload\n      body:\n        type: file\n        data:\n          - filePath: ./payload.bin\n            contentType: application/octet-stream\n            selected: true\n"
    );
    fs::write(&workspace, source).unwrap();
    let output = probe()
        .args(["request", "run"])
        .arg(&workspace)
        .arg("items/0")
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let captured = server.join().unwrap().unwrap();
    assert!(captured.head.starts_with("PUT /upload HTTP/1.1\r\n"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn folder_list_reports_nested_parent_selectors() {
    let workspace = temporary_path("nested-folders.yml");
    fs::copy(fixture("phase16-bundled.yml"), &workspace).unwrap();
    let path = workspace.to_str().unwrap();
    let outer = run_json(&["folder", "create", path, "--name", "Outer"]);
    assert_eq!(at(&outer, &["selector"]), "items/2");
    let inner = run_json(&[
        "folder", "create", path, "--name", "Inner", "--parent", "items/2",
    ]);
    assert_eq!(at(&inner, &["selector"]), "items/2/items/0");
    let folders = run_json(&["folder", "list", path]);
    let list = folders.get("folders").and_then(Value::as_array).unwrap();
    let nested = list
        .iter()
        .find(|folder| at(folder, &["selector"]) == "items/2/items/0")
        .unwrap();
    assert_eq!(at(nested, &["parent"]), "items/2");
    fs::remove_file(workspace).unwrap();
}
