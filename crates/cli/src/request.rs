use std::{borrow::Cow, io::Read, path::PathBuf};

use probe_core::{
    HttpRequest, RequestUpdate, RequestVariableInfo, VariableUsage, discover_request_variables,
    resolve_environment_with_overrides, resolve_request, resolve_request_strict, transport_lock,
};
use probe_http::{ExecutionOptions, HttpEngine, HttpResponse};
use serde_json::{Value, json};

use crate::{
    CliError, CommandOutput, WorkspaceInput,
    command::VariableMode,
    load,
    presentation::{request_human, request_json, response_human, response_json},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TransportMode {
    Open,
    Locked,
}

pub(crate) struct RunRequest<'a> {
    pub(crate) input: &'a WorkspaceInput,
    pub(crate) selector: &'a str,
    pub(crate) environment: Option<&'a str>,
    pub(crate) variables: &'a [(String, String)],
    pub(crate) output: Option<&'a PathBuf>,
    pub(crate) strict_variables: VariableMode,
}

pub(crate) fn list(
    input: &WorkspaceInput,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    let loaded = load(input, stdin)?;
    let mut lines = vec!["SELECTOR\tMETHOD\tNAME\tURL".to_owned()];
    let mut requests = Vec::with_capacity(loaded.requests().len());
    for located in loaded.requests() {
        let Some(request) = loaded.workspace().request(located.key()) else {
            return Err(CliError::request_not_found(located.selector()));
        };
        let name = request.metadata.name.as_deref().unwrap_or("");
        let method = request.method.as_deref().unwrap_or("");
        let url = request.url.as_deref().unwrap_or("");
        lines.push(format!("{}\t{method}\t{name}\t{url}", located.selector()));
        requests.push(json!({
            "method": request.method,
            "name": request.metadata.name,
            "selector": located.selector(),
            "url": request.url,
        }));
    }
    Ok(CommandOutput {
        human: format!("{}\n", lines.join("\n")),
        json: json!({ "requests": requests }),
    })
}

pub(crate) fn get(
    input: &WorkspaceInput,
    selector: &str,
    environment: Option<&str>,
    strict_variables: VariableMode,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    let loaded = load(input, stdin)?;
    let request = selected_request(&loaded, selector, environment, &[], strict_variables)?;
    Ok(CommandOutput {
        human: request_human(selector, environment, &request),
        json: request_json(selector, environment, &request),
    })
}

pub(crate) fn variables(
    input: &WorkspaceInput,
    selector: &str,
    environment: Option<&str>,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    let loaded = load(input, stdin)?;
    let key = loaded
        .request_key(selector)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    let workspace = loaded.workspace();
    let request = workspace
        .request(key)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    let variables = discover_request_variables(request, workspace.environments(), environment)
        .map_err(|error| CliError::configuration(&error))?;
    Ok(variable_output(&variables))
}

fn variable_output(variables: &[RequestVariableInfo]) -> CommandOutput {
    let mut lines = vec!["NAME\tDEFINED\tSECRET\tUSED IN".to_owned()];
    let json_variables = variables
        .iter()
        .map(|variable| {
            let usages = variable
                .usages
                .iter()
                .map(variable_usage_json)
                .collect::<Vec<_>>();
            lines.push(format!(
                "{}\t{}\t{}\t{}",
                variable.name,
                variable.defined,
                variable.secret,
                variable
                    .usages
                    .iter()
                    .map(variable_usage_human)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            json!({
                "name": variable.name,
                "defined": variable.defined,
                "secret": variable.secret,
                "usages": usages,
            })
        })
        .collect::<Vec<_>>();
    CommandOutput {
        human: format!("{}\n", lines.join("\n")),
        json: json!({ "variables": json_variables }),
    }
}

fn unnamed_usage(usage: &VariableUsage) -> Option<(&'static str, &'static str)> {
    match usage {
        VariableUsage::Method => Some(("method", "method")),
        VariableUsage::Url => Some(("url", "url")),
        VariableUsage::Body => Some(("body", "body")),
        VariableUsage::File => Some(("file", "file")),
        _ => None,
    }
}

fn named_usage(usage: &VariableUsage) -> Option<(&'static str, &'static str, &str)> {
    match usage {
        VariableUsage::Header { name } => Some(("header", "header", name)),
        VariableUsage::QueryParameter { name } => {
            Some(("query parameter", "query_parameter", name))
        }
        VariableUsage::PathParameter { name } => Some(("path parameter", "path_parameter", name)),
        VariableUsage::FormUrlEncoded { name } => Some(("form field", "form_urlencoded", name)),
        VariableUsage::Multipart { name } => Some(("multipart", "multipart", name)),
        VariableUsage::Authentication { name } => Some(("authentication", "authentication", name)),
        _ => None,
    }
}

fn variable_usage_human(usage: &VariableUsage) -> String {
    if let Some((human, _)) = unnamed_usage(usage) {
        return human.to_owned();
    }
    if let Some((human, _, name)) = named_usage(usage) {
        return format!("{human}: {name}");
    }
    "unknown".to_owned()
}

fn variable_usage_json(usage: &VariableUsage) -> Value {
    if let Some((_, location)) = unnamed_usage(usage) {
        return json!({ "location": location });
    }
    if let Some((_, location, name)) = named_usage(usage) {
        return json!({ "location": location, "name": name });
    }
    json!({ "location": "unknown" })
}

pub(crate) fn update(
    input: &WorkspaceInput,
    selector: &str,
    update: &RequestUpdate,
    stdin: &mut impl Read,
) -> Result<CommandOutput, CliError> {
    let mut loaded = load(input, stdin)?;
    loaded
        .update_request(selector, update)
        .map_err(|error| CliError::persistence(&error))?;
    let key = loaded
        .request_key(selector)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    let request = loaded
        .workspace()
        .request(key)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    Ok(CommandOutput {
        human: format!(
            "Updated request\n{}",
            request_human(selector, None, request)
        ),
        json: request_json(selector, None, request),
    })
}

pub(crate) fn run<R: Read>(
    params: &RunRequest<'_>,
    stdin: &mut R,
) -> Result<CommandOutput, CliError> {
    let loaded = load(params.input, stdin)?;
    let template = unresolved_request(&loaded, params.selector)?;
    let lock_transport = transport_lock(
        template,
        loaded.workspace().environments(),
        params.environment,
        |name| params.variables.iter().any(|(var, _)| var == name),
    )
    .is_locked();
    let request = selected_request(
        &loaded,
        params.selector,
        params.environment,
        params.variables,
        params.strict_variables,
    )?;
    let options = ExecutionOptions {
        base_directory: params.input.base_directory(),
        ..ExecutionOptions::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CliError::runtime(&error))?;
    let transport = if lock_transport {
        TransportMode::Locked
    } else {
        TransportMode::Open
    };
    let response = runtime.block_on(execute_request(
        &request,
        &options,
        transport,
        params.output,
    ))?;
    Ok(response_output(&request, &response, params.output))
}

async fn execute_request(
    request: &HttpRequest,
    options: &ExecutionOptions,
    transport: TransportMode,
    output: Option<&PathBuf>,
) -> Result<HttpResponse, CliError> {
    let engine = HttpEngine::new().map_err(|error| CliError::http(&error))?;
    let signal = tokio::signal::ctrl_c();
    match (transport, output) {
        (TransportMode::Locked, Some(output)) => engine
            .execute_cancellable_to_file_locked(request, options, output, signal)
            .await
            .map_err(|error| CliError::http(&error)),
        (TransportMode::Locked, None) => engine
            .execute_cancellable_locked(request, options, signal)
            .await
            .map_err(|error| CliError::http(&error)),
        (TransportMode::Open, Some(output)) => engine
            .execute_cancellable_to_file(request, options, output, signal)
            .await
            .map_err(|error| CliError::http(&error)),
        (TransportMode::Open, None) => engine
            .execute_cancellable(request, options, signal)
            .await
            .map_err(|error| CliError::http(&error)),
    }
}

fn unresolved_request<'a>(
    loaded: &'a probe_opencollection::LoadedWorkspace,
    selector: &str,
) -> Result<&'a HttpRequest, CliError> {
    let key = loaded
        .request_key(selector)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    loaded
        .workspace()
        .request(key)
        .ok_or_else(|| CliError::request_not_found(selector))
}

fn selected_request<'a>(
    loaded: &'a probe_opencollection::LoadedWorkspace,
    selector: &str,
    environment: Option<&str>,
    variables: &[(String, String)],
    strict_variables: VariableMode,
) -> Result<Cow<'a, HttpRequest>, CliError> {
    let key = loaded
        .request_key(selector)
        .ok_or_else(|| CliError::request_not_found(selector))?;
    if environment.is_some() || !variables.is_empty() || strict_variables == VariableMode::Strict {
        let workspace = loaded.workspace();
        let environment =
            resolve_environment_with_overrides(workspace.environments(), environment, variables)
                .map_err(|error| CliError::configuration(&error))?;
        let request = workspace
            .request(key)
            .ok_or_else(|| CliError::request_not_found(selector))?;
        if strict_variables == VariableMode::Strict {
            resolve_request_strict(request, &environment)
        } else {
            resolve_request(request, &environment)
        }
        .map(Cow::Owned)
        .map_err(|error| CliError::configuration(&error))
    } else {
        let request = loaded
            .workspace()
            .request(key)
            .ok_or_else(|| CliError::request_not_found(selector))?;
        Ok(Cow::Borrowed(request))
    }
}

fn response_output(
    request: &HttpRequest,
    response: &HttpResponse,
    output: Option<&PathBuf>,
) -> CommandOutput {
    let output = output.map(PathBuf::as_path);
    CommandOutput {
        human: response_human(request, response, output),
        json: response_json(request, response, output),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variable_usage_human_and_json_cover_request_locations() {
        let s = str::to_owned;
        for (u, h, j) in [
            (
                VariableUsage::Method,
                "method",
                json!({ "location": "method" }),
            ),
            (VariableUsage::Url, "url", json!({ "location": "url" })),
            (
                VariableUsage::Header { name: s("h") },
                "header: h",
                json!({ "location": "header", "name": "h" }),
            ),
            (
                VariableUsage::QueryParameter { name: s("q") },
                "query parameter: q",
                json!({ "location": "query_parameter", "name": "q" }),
            ),
            (
                VariableUsage::PathParameter { name: s("p") },
                "path parameter: p",
                json!({ "location": "path_parameter", "name": "p" }),
            ),
        ] {
            assert_eq!(variable_usage_human(&u), h);
            assert_eq!(variable_usage_json(&u), j);
        }
    }

    #[test]
    fn variable_usage_human_and_json_cover_body_and_auth_locations() {
        let s = str::to_owned;
        for (u, h, j) in [
            (VariableUsage::Body, "body", json!({ "location": "body" })),
            (
                VariableUsage::FormUrlEncoded { name: s("f") },
                "form field: f",
                json!({ "location": "form_urlencoded", "name": "f" }),
            ),
            (
                VariableUsage::Multipart { name: s("m") },
                "multipart: m",
                json!({ "location": "multipart", "name": "m" }),
            ),
            (VariableUsage::File, "file", json!({ "location": "file" })),
            (
                VariableUsage::Authentication { name: s("a") },
                "authentication: a",
                json!({ "location": "authentication", "name": "a" }),
            ),
        ] {
            assert_eq!(variable_usage_human(&u), h);
            assert_eq!(variable_usage_json(&u), j);
        }
    }
}
