mod authentication;
mod body;
mod url;
mod variables;

use probe_core::{
    Collection, CollectionItem, CollectionMetadata, Folder, Header, HttpRequest, ImportDiagnostic,
    ItemMetadata, RequestSettings, lossy_import_diagnostic_count, sort_import_diagnostics,
};
use serde::Deserialize;
use serde_json::Value;

use self::{
    authentication::convert_authentication, body::convert_body, url::convert_url,
    variables::convert_collection_variables,
};
use crate::{
    COLLECTION_VARIABLES_ENVIRONMENT, ImportMode, ImportedPostmanCollection, PostmanImportError,
    PostmanImportPreview, PostmanSourceFormat,
    diagnostics::{
        DiagnosticSubject, convert_string, description_text, events as diagnose_events,
        extra_fields as diagnose_extra_fields, lossy,
        meaningful_value as diagnose_meaningful_value, nonempty,
        nonempty_description as diagnose_nonempty_description, value_string, version_text,
    },
    schema::{PostmanDocument, PostmanItem, PostmanParameter, PostmanRequest},
};

pub(super) fn convert_preview(
    preview: &PostmanImportPreview,
    mode: ImportMode,
) -> Result<ImportedPostmanCollection, PostmanImportError> {
    let document = &preview.document;
    let summary = preview.collection();
    let mut diagnostics = preview.diagnostics.clone();
    diagnose_collection_metadata(document, summary.id.as_deref(), &mut diagnostics);
    let items = convert_items(
        &document.item,
        document.auth.as_ref(),
        "items",
        preview.format,
        &mut diagnostics,
    )?;
    let environments =
        convert_collection_variables(&document.variable, summary.id.as_deref(), &mut diagnostics)?;
    let collection_variables_environment =
        (!environments.is_empty()).then(|| COLLECTION_VARIABLES_ENVIRONMENT.to_owned());
    let collection = Collection {
        metadata: collection_metadata(&document.info, summary.name.clone()),
        items,
        environments,
    };
    sort_import_diagnostics(&mut diagnostics);
    let partial = lossy_import_diagnostic_count(&diagnostics) > 0;
    if partial && !mode.allows_partial() {
        return Err(PostmanImportError::Unsupported(diagnostics));
    }
    Ok(ImportedPostmanCollection {
        source: summary,
        collection,
        diagnostics,
        partial,
        collection_variables_environment,
    })
}

fn diagnose_collection_metadata(
    document: &PostmanDocument,
    resource_id: Option<&str>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnose_events("collection", resource_id, &document.event, diagnostics);
    diagnose_meaningful_value(
        DiagnosticSubject {
            code: "unsupported_setting",
            resource_type: "collection",
            resource_id,
            field: "protocolProfileBehavior",
            message: "Postman protocol profile behavior cannot be represented by the current Probe domain",
        },
        &document.protocol_profile_behavior,
        diagnostics,
    );
}

fn collection_metadata(info: &crate::schema::PostmanInfo, name: String) -> CollectionMetadata {
    CollectionMetadata {
        name: Some(name),
        summary: description_text(&info.description),
        version: version_text(&info.version),
        ..CollectionMetadata::default()
    }
}

fn convert_items(
    items: &[PostmanItem],
    inherited_auth: Option<&Value>,
    path: &str,
    format: PostmanSourceFormat,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Vec<CollectionItem>, PostmanImportError> {
    let mut converted = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_path = format!("{path}/{index}");
        let context = ItemContext::new(item, &item_path, index, format);
        converted.push(convert_item(&context, inherited_auth, diagnostics)?);
    }
    Ok(converted)
}

struct ItemContext<'a> {
    item: &'a PostmanItem,
    path: &'a str,
    resource_id: &'a str,
    index: usize,
    format: PostmanSourceFormat,
}

impl<'a> ItemContext<'a> {
    fn new(
        item: &'a PostmanItem,
        path: &'a str,
        index: usize,
        format: PostmanSourceFormat,
    ) -> Self {
        Self {
            item,
            path,
            resource_id: item.id.as_deref().unwrap_or(path),
            index,
            format,
        }
    }

    fn metadata(&self) -> ItemMetadata {
        item_metadata(self.item, self.index)
    }
}

fn convert_item(
    context: &ItemContext<'_>,
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<CollectionItem, PostmanImportError> {
    diagnose_item(context.item, context.resource_id, diagnostics);
    match (&context.item.item, &context.item.request) {
        (Some(children), None) => convert_folder(context, children, inherited_auth, diagnostics),
        (None, Some(request)) => {
            convert_request_item(context, request, inherited_auth, diagnostics)
        }
        (Some(_), Some(_)) => Err(PostmanImportError::Invalid(format!(
            "Postman item '{}' cannot contain both request and child items",
            context.resource_id
        ))),
        (None, None) => Err(PostmanImportError::Invalid(format!(
            "Postman item '{}' contains neither a request nor child items",
            context.resource_id
        ))),
    }
}

fn diagnose_item(item: &PostmanItem, resource_id: &str, diagnostics: &mut Vec<ImportDiagnostic>) {
    diagnose_extra_fields("item", Some(resource_id), &item.extra, diagnostics);
    diagnose_nonempty_description("item", resource_id, &item.description, diagnostics);
    diagnose_events("item", Some(resource_id), &item.event, diagnostics);
    diagnose_meaningful_value(
        DiagnosticSubject {
            code: "unsupported_setting",
            resource_type: "item",
            resource_id: Some(resource_id),
            field: "protocolProfileBehavior",
            message: "Postman protocol profile behavior cannot be represented by the current Probe domain",
        },
        &item.protocol_profile_behavior,
        diagnostics,
    );
    if !item.variable.is_empty() {
        diagnostics.push(lossy(
            "unsupported_variable_scope",
            "item",
            Some(resource_id),
            Some("variable"),
            "folder/request-scoped Postman variables cannot be represented by OpenCollection environments",
        ));
    }
}

fn convert_folder(
    context: &ItemContext<'_>,
    children: &[PostmanItem],
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<CollectionItem, PostmanImportError> {
    let effective_auth = context.item.auth.as_ref().or(inherited_auth);
    let child_path = format!("{}/item", context.path);
    let items = convert_items(
        children,
        effective_auth,
        &child_path,
        context.format,
        diagnostics,
    )?;
    Ok(CollectionItem::Folder(Folder {
        metadata: context.metadata(),
        items,
    }))
}

fn convert_request_item(
    context: &ItemContext<'_>,
    request: &PostmanRequest,
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<CollectionItem, PostmanImportError> {
    if !context.item.response.is_empty() {
        diagnostics.push(lossy(
            "unsupported_examples",
            "request",
            Some(context.resource_id),
            Some("response"),
            "saved Postman response examples cannot be represented by the current Probe domain",
        ));
    }
    Ok(CollectionItem::HttpRequest(Box::new(convert_request(
        context,
        request,
        inherited_auth,
        diagnostics,
    )?)))
}

fn convert_request(
    context: &ItemContext<'_>,
    request: &PostmanRequest,
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<HttpRequest, PostmanImportError> {
    match request {
        PostmanRequest::Url(url) => {
            convert_string_url_request(context, url, inherited_auth, diagnostics)
        }
        PostmanRequest::Object(request) => {
            diagnose_request_object(request, context.resource_id, diagnostics);
            convert_object_request(context, request, inherited_auth, diagnostics)
        }
    }
}

fn convert_string_url_request(
    context: &ItemContext<'_>,
    url: &str,
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<HttpRequest, PostmanImportError> {
    Ok(HttpRequest {
        metadata: context.metadata(),
        method: Some("GET".to_owned()),
        url: Some(convert_string(
            url,
            "request",
            context.resource_id,
            "url",
            diagnostics,
        )),
        authentication: convert_authentication(
            inherited_auth,
            context.format,
            context.resource_id,
            diagnostics,
        )?,
        settings: RequestSettings::default(),
        ..HttpRequest::default()
    })
}

fn diagnose_request_object(
    request: &crate::schema::PostmanRequestObject,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) {
    diagnose_extra_fields("request", Some(resource_id), &request.extra, diagnostics);
    diagnose_nonempty_description("request", resource_id, &request.description, diagnostics);
    diagnose_meaningful_value(
        DiagnosticSubject {
            code: "unsupported_setting",
            resource_type: "request",
            resource_id: Some(resource_id),
            field: "proxy",
            message: "Postman proxy configuration cannot be represented by the current Probe domain",
        },
        &request.proxy,
        diagnostics,
    );
    diagnose_meaningful_value(
        DiagnosticSubject {
            code: "unsupported_setting",
            resource_type: "request",
            resource_id: Some(resource_id),
            field: "certificate",
            message: "Postman certificate configuration cannot be represented by the current Probe domain",
        },
        &request.certificate,
        diagnostics,
    );
}

fn convert_object_request(
    context: &ItemContext<'_>,
    request: &crate::schema::PostmanRequestObject,
    inherited_auth: Option<&Value>,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<HttpRequest, PostmanImportError> {
    let (url, query_parameters, path_parameters) =
        convert_url(&request.url, context.resource_id, diagnostics)?;
    let auth = request.auth.as_ref().or(inherited_auth);
    Ok(HttpRequest {
        metadata: context.metadata(),
        method: nonempty(&request.method),
        url: Some(url),
        headers: convert_headers(&request.header, context.resource_id, diagnostics)?,
        query_parameters,
        path_parameters,
        body: convert_body(&request.body, context.resource_id, diagnostics)?,
        authentication: convert_authentication(
            auth,
            context.format,
            context.resource_id,
            diagnostics,
        )?,
        settings: RequestSettings::default(),
    })
}

fn item_metadata(item: &PostmanItem, index: usize) -> ItemMetadata {
    ItemMetadata {
        name: nonempty(&item.name),
        sequence: index.to_string().parse::<f64>().ok(),
    }
}

fn convert_headers(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Vec<Header>, PostmanImportError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    if let Some(lines) = value.as_str() {
        return convert_header_lines(lines, resource_id, diagnostics);
    }
    convert_header_parameters(value, resource_id, diagnostics)
}

fn convert_header_lines(
    lines: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Vec<Header>, PostmanImportError> {
    let mut headers = Vec::new();
    for line in lines.lines().filter(|line| !line.trim().is_empty()) {
        headers.push(parse_header_line(line, resource_id, diagnostics)?);
    }
    Ok(headers)
}

fn parse_header_line(
    line: &str,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Header, PostmanImportError> {
    let (name, value) = line.split_once(':').ok_or_else(|| {
        PostmanImportError::Invalid(format!(
            "invalid Postman header line for request '{resource_id}': {line}"
        ))
    })?;
    Ok(Header {
        name: name.trim().to_owned(),
        value: convert_string(
            value.trim(),
            "request",
            resource_id,
            "header.value",
            diagnostics,
        ),
        disabled: false,
    })
}

fn convert_header_parameters(
    value: &Value,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Result<Vec<Header>, PostmanImportError> {
    let headers = Vec::<PostmanParameter>::deserialize(value).map_err(|error| {
        PostmanImportError::Invalid(format!(
            "invalid Postman headers for request '{resource_id}': {error}"
        ))
    })?;
    Ok(headers
        .iter()
        .map(|header| convert_header_parameter(header, resource_id, diagnostics))
        .collect())
}

fn convert_header_parameter(
    header: &PostmanParameter,
    resource_id: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Header {
    diagnose_nonempty_description("header", resource_id, &header.description, diagnostics);
    diagnose_extra_fields("header", Some(resource_id), &header.extra, diagnostics);
    Header {
        name: value_string(&header.key),
        value: convert_string(
            &value_string(&header.value),
            "request",
            resource_id,
            "header.value",
            diagnostics,
        ),
        disabled: header.disabled,
    }
}
