use std::collections::BTreeMap;

use probe_core::ImportDiagnostic;
pub(super) use probe_core::{
    lossy_import_diagnostic as lossy, nonempty_string as nonempty,
    warning_import_diagnostic as warning,
};
use serde_json::Value;

use crate::adapter::{YaakFolder, YaakWorkspace};

pub(super) fn diagnose_workspace(
    workspace: &YaakWorkspace,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnose_extra_fields(
        "workspace",
        Some(&workspace.id),
        &workspace.extra,
        diagnostics,
    );
    diagnose_workspace_fields(workspace, diagnostics);
}

fn diagnose_workspace_fields(workspace: &YaakWorkspace, diagnostics: &mut Vec<ImportDiagnostic>) {
    if workspace.encryption_key_challenge.is_some() {
        diagnostics.push(lossy(
            "unsupported_field",
            "workspace",
            Some(&workspace.id),
            Some("encryptionKeyChallenge"),
            "Yaak workspace encryption metadata cannot be represented by OpenCollection",
        ));
    }
    if !workspace.setting_dns_overrides.is_empty() {
        diagnostics.push(lossy(
            "unsupported_setting",
            "workspace",
            Some(&workspace.id),
            Some("settingDnsOverrides"),
            "Yaak DNS overrides cannot be represented by the current Probe domain",
        ));
    }
}

pub(super) fn diagnose_folder(folder: &YaakFolder, diagnostics: &mut Vec<ImportDiagnostic>) {
    diagnose_extra_fields("folder", Some(&folder.id), &folder.extra, diagnostics);
    if !folder.description.trim().is_empty() {
        diagnostics.push(lossy(
            "unsupported_field",
            "folder",
            Some(&folder.id),
            Some("description"),
            "folder descriptions cannot be represented by the current Probe domain",
        ));
    }
}

pub(crate) fn diagnose_extra_fields(
    resource_type: &str,
    resource_id: Option<&str>,
    extra: &BTreeMap<String, Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    for field in extra.keys() {
        diagnostics.push(lossy(
            "unknown_field",
            resource_type,
            resource_id,
            Some(field),
            &format!("unknown Yaak field '{field}' cannot be guaranteed to survive import"),
        ));
    }
}

pub(super) fn convert_templates(
    input: &str,
    resource_type: &str,
    resource_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${[") {
        output.push_str(&rest[..start]);
        let (replacement, remaining) = replace_template(
            &rest[start..],
            resource_type,
            resource_id,
            field,
            diagnostics,
        );
        output.push_str(&replacement);
        rest = remaining;
    }
    output.push_str(rest);
    output
}

fn replace_template<'a>(
    template: &'a str,
    resource_type: &str,
    resource_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> (String, &'a str) {
    let expression = &template[3..];
    let Some(end) = expression.find("]}") else {
        diagnose_unterminated_template(resource_type, resource_id, field, diagnostics);
        return (template.to_owned(), "");
    };
    let raw = expression[..end].trim();
    let name = template_name(raw);
    let remaining = &expression[end + 2..];
    if simple_template(raw, name) {
        let mut converted = String::new();
        converted.push_str("{{");
        converted.push_str(name);
        converted.push_str("}}");
        (converted, remaining)
    } else {
        diagnose_literal_template(raw, resource_type, resource_id, field, diagnostics);
        (template[..3 + end + 2].to_owned(), remaining)
    }
}

fn template_name(raw: &str) -> &str {
    raw.strip_prefix("env.").unwrap_or(raw).trim()
}

fn simple_template(raw: &str, name: &str) -> bool {
    valid_template_name(name) && (!raw.contains('.') || raw.starts_with("env."))
}

fn valid_template_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('(') && !name.contains(')') && !name.contains(' ')
}

fn diagnose_unterminated_template(
    resource_type: &str,
    resource_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnostics.push(lossy(
        "unsupported_template",
        resource_type,
        Some(resource_id),
        Some(field),
        "unterminated Yaak template expression was preserved literally",
    ));
}

fn diagnose_literal_template(
    raw: &str,
    resource_type: &str,
    resource_id: &str,
    field: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnostics.push(lossy(
        "unsupported_template",
        resource_type,
        Some(resource_id),
        Some(field),
        &format!("Yaak template '${{[{raw}]}}' was preserved literally"),
    ));
}
