use std::ops::Range;

use crate::{HttpRequest, QueryParameter};

#[derive(Clone, Copy)]
enum StaleParamPolicy {
    Remove,
    Keep,
}

enum PathSegmentAction {
    Keep,
    ReplaceValue(String),
    ReplaceName(String),
    Remove,
}

/// Ordered, deduplicated `:variableName` placeholders parsed from the URL path.
pub(crate) fn path_variable_names(url: &str) -> Vec<String> {
    path_variable_ranges(url)
        .into_iter()
        .map(|(_, name)| name)
        .fold(Vec::new(), |mut names, name| {
            if !names.iter().any(|existing| existing == &name) {
                names.push(name);
            }
            names
        })
}

/// Byte ranges and names for `:placeholder` segments in the URL path.
pub fn path_variable_ranges(url: &str) -> Vec<(Range<usize>, String)> {
    let bounds = path_bounds(url);
    let Some(path) = url.get(bounds.clone()) else {
        return Vec::new();
    };
    let path_start = bounds.start;
    let mut ranges = Vec::new();
    let mut cursor = 0;
    while let Some(relative_colon) = path.get(cursor..).and_then(|rest| rest.find(':')) {
        let colon = cursor + relative_colon;
        if let Some((name_end, name)) = parse_placeholder_at(path, colon) {
            ranges.push((path_start + colon..path_start + name_end, name.to_owned()));
            cursor = name_end;
        } else {
            cursor = colon + 1;
        }
    }
    ranges
}

/// Substitutes enabled path parameter values into `:name` placeholders.
pub fn apply_path_parameters(url: &str, parameters: &[QueryParameter]) -> String {
    rewrite_path_segments(url, |name| {
        if let Some(parameter) = parameters
            .iter()
            .find(|parameter| !parameter.disabled && parameter.name == name)
        {
            PathSegmentAction::ReplaceValue(encode_path_segment(&parameter.value))
        } else {
            PathSegmentAction::Keep
        }
    })
}

/// Aligns `path_parameters` with URL placeholders after the URL changes.
///
/// Enabled rows that no longer appear in the URL are removed.
pub fn synchronize_path_parameters(request: &mut HttpRequest) -> bool {
    synchronize_path_parameters_with_policy(request, StaleParamPolicy::Remove)
}

/// Adds missing path-parameter rows for URL placeholders without removing extras.
pub fn ensure_path_parameters_from_url(request: &mut HttpRequest) -> bool {
    synchronize_path_parameters_with_policy(request, StaleParamPolicy::Keep)
}

/// Renames a path parameter and updates matching URL placeholders.
pub fn rename_path_parameter_at(request: &mut HttpRequest, index: usize, new_name: &str) -> bool {
    let Some(old_name) = request
        .path_parameters
        .get(index)
        .map(|parameter| parameter.name.clone())
    else {
        return false;
    };
    if old_name == new_name {
        return false;
    }
    if let Some(url) = request.url.as_mut() {
        *url = rewrite_path_segments(url, |name| {
            if name == old_name.as_str() {
                PathSegmentAction::ReplaceName(new_name.to_owned())
            } else {
                PathSegmentAction::Keep
            }
        });
    }
    if let Some(parameter) = request.path_parameters.get_mut(index) {
        parameter.name = new_name.to_owned();
    }
    synchronize_path_parameters_with_policy(request, StaleParamPolicy::Keep)
}

/// Removes a path parameter and, when active, its URL placeholders.
pub fn remove_path_parameter_at(request: &mut HttpRequest, index: usize) -> bool {
    let Some(parameter) = request.path_parameters.get(index).cloned() else {
        return false;
    };
    request.path_parameters.remove(index);
    if !parameter.disabled && !parameter.name.is_empty() {
        if let Some(url) = request.url.as_mut() {
            *url = rewrite_path_segments(url, |name| {
                if name == parameter.name.as_str() {
                    PathSegmentAction::Remove
                } else {
                    PathSegmentAction::Keep
                }
            });
        }
        synchronize_path_parameters_with_policy(request, StaleParamPolicy::Remove);
    }
    true
}

/// Appends a new `:param` placeholder to the URL and creates a matching row.
pub fn add_path_parameter(request: &mut HttpRequest) {
    let name = unique_path_parameter_name(request);
    if let Some(url) = request.url.as_mut() {
        *url = append_path_variable(url, &name);
    } else {
        request.url = Some(format!("/:{name}"));
    }
    synchronize_path_parameters_with_policy(request, StaleParamPolicy::Keep);
}

fn synchronize_path_parameters_with_policy(
    request: &mut HttpRequest,
    stale_policy: StaleParamPolicy,
) -> bool {
    let before = request.path_parameters.clone();
    let names = request
        .url
        .as_deref()
        .map(path_variable_names)
        .unwrap_or_default();
    let mut existing = std::mem::take(&mut request.path_parameters);
    let mut synchronized = Vec::with_capacity(names.len() + existing.len());
    for name in names {
        if let Some(index) = existing.iter().position(|parameter| parameter.name == name) {
            synchronized.push(existing.remove(index));
        } else {
            synchronized.push(QueryParameter {
                name,
                value: String::new(),
                disabled: false,
            });
        }
    }
    match stale_policy {
        StaleParamPolicy::Remove => {
            synchronized.extend(existing.into_iter().filter(|parameter| parameter.disabled));
        }
        StaleParamPolicy::Keep => synchronized.extend(existing),
    }
    request.path_parameters = synchronized;
    request.path_parameters != before
}

fn path_bounds(url: &str) -> Range<usize> {
    let path_end = url.find(['?', '#']).unwrap_or(url.len());
    let path_start = url.find("://").map_or(0, |scheme| {
        url.get(scheme + 3..path_end)
            .and_then(|rest| rest.find('/'))
            .map_or(path_end, |path| scheme + 3 + path)
    });
    path_start..path_end
}

fn parse_placeholder_at(path: &str, colon: usize) -> Option<(usize, &str)> {
    let name_start = colon + 1;
    let rest = path.get(name_start..)?;
    let name_end = rest
        .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .map_or(path.len(), |end| name_start + end);
    let name = path.get(name_start..name_end)?;
    is_valid_path_variable_name(name).then_some((name_end, name))
}

fn is_valid_path_variable_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
}

fn unique_path_parameter_name(request: &HttpRequest) -> String {
    let url_names = request
        .url
        .as_deref()
        .map(path_variable_names)
        .unwrap_or_default();
    for index in 1.. {
        let candidate = if index == 1 {
            "param".to_owned()
        } else {
            format!("param{index}")
        };
        if !request
            .path_parameters
            .iter()
            .any(|parameter| parameter.name == candidate)
            && !url_names.iter().any(|name| name == &candidate)
        {
            return candidate;
        }
    }
    unreachable!("path parameter names are bounded")
}

fn append_path_variable(url: &str, name: &str) -> String {
    let (without_fragment, fragment) = url.split_once('#').unwrap_or((url, ""));
    let (base, query) = without_fragment
        .split_once('?')
        .unwrap_or((without_fragment, ""));
    let mut path = base.to_owned();
    if path.ends_with('/') {
        path.push_str(&format!(":{name}"));
    } else {
        path.push_str(&format!("/:{name}"));
    }
    let query_part = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let fragment_part = if fragment.is_empty() {
        String::new()
    } else {
        format!("#{fragment}")
    };
    format!("{path}{query_part}{fragment_part}")
}

fn match_placeholder_segment(path: &str, cursor: usize) -> Option<(usize, &str, &str)> {
    let byte = *path.as_bytes().get(cursor)?;
    let has_slash = byte == b'/';
    let colon = if has_slash { cursor + 1 } else { cursor };
    if path.as_bytes().get(colon) != Some(&b':') {
        return None;
    }
    let (name_end, name) = parse_placeholder_at(path, colon)?;
    Some((name_end, if has_slash { "/" } else { "" }, name))
}

fn rewrite_path_segments(
    url: &str,
    mut transform: impl FnMut(&str) -> PathSegmentAction,
) -> String {
    let bounds = path_bounds(url);
    let Some((prefix, path, suffix)) = url
        .get(..bounds.start)
        .zip(url.get(bounds.clone()))
        .zip(url.get(bounds.end..))
        .map(|((p, m), s)| (p, m, s))
    else {
        return url.to_owned();
    };
    let mut result = String::with_capacity(url.len());
    result.push_str(prefix);
    let mut cursor = 0;
    loop {
        if let Some((name_end, slash_prefix, name)) = match_placeholder_segment(path, cursor) {
            write_segment_action(
                &mut result,
                path.get(cursor..name_end).unwrap_or_default(),
                slash_prefix,
                transform(name),
            );
            cursor = name_end;
            continue;
        }
        let Some(character) = path.get(cursor..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        result.push(character);
        cursor += character.len_utf8();
    }
    result.push_str(suffix);
    result
}

fn write_segment_action(
    result: &mut String,
    original: &str,
    slash_prefix: &str,
    action: PathSegmentAction,
) {
    match action {
        PathSegmentAction::Keep => result.push_str(original),
        PathSegmentAction::ReplaceValue(value) => {
            result.push_str(slash_prefix);
            result.push_str(&value);
        }
        PathSegmentAction::ReplaceName(new_name) => {
            result.push_str(slash_prefix);
            result.push(':');
            result.push_str(&new_name);
        }
        PathSegmentAction::Remove => {}
    }
}

fn encode_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(
                HEX.get(usize::from(byte >> 4)).copied().unwrap_or(b'0'),
            ));
            encoded.push(char::from(
                HEX.get(usize::from(byte & 0x0f)).copied().unwrap_or(b'0'),
            ));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use crate::{HttpRequest, QueryParameter};

    use super::{
        add_path_parameter, apply_path_parameters, ensure_path_parameters_from_url,
        path_variable_names, path_variable_ranges, remove_path_parameter_at,
        rename_path_parameter_at, synchronize_path_parameters,
    };

    fn enabled(name: &str, value: &str) -> QueryParameter {
        QueryParameter {
            name: name.to_owned(),
            value: value.to_owned(),
            disabled: false,
        }
    }

    fn disabled(name: &str, value: &str) -> QueryParameter {
        QueryParameter {
            name: name.to_owned(),
            value: value.to_owned(),
            disabled: true,
        }
    }

    #[test]
    fn path_variable_ranges_ignore_ports_query_strings_and_invalid_names() {
        let short = "https://a/:id";
        assert_eq!(path_variable_ranges(short), vec![(10..13, "id".to_owned())]);
        let value = "https://api.example.com:8443/users/:userId/posts/:post_id/:123?next=:ignored";
        let ranges = path_variable_ranges(value);
        assert_eq!(ranges.len(), 2);
        assert_eq!(
            ranges
                .first()
                .and_then(|(range, _)| value.get(range.clone())),
            Some(":userId")
        );
        assert_eq!(
            ranges.first().map(|(_, name)| name.as_str()),
            Some("userId")
        );
        assert_eq!(
            ranges
                .get(1)
                .and_then(|(range, _)| value.get(range.clone())),
            Some(":post_id")
        );
        assert_eq!(
            path_variable_names(value),
            vec!["userId".to_owned(), "post_id".to_owned()]
        );
    }

    #[test]
    fn apply_path_parameters_handles_enabled_disabled_missing_and_unicode() {
        assert_eq!(
            apply_path_parameters(
                "https://api.example.com/café/:userId/:keep/:skip",
                &[enabled("userId", "probe/user"), disabled("skip", "ignored"),],
            ),
            "https://api.example.com/café/probe%2Fuser/:keep/:skip"
        );
        assert_eq!(
            apply_path_parameters(":id/items", &[enabled("id", "a b")]),
            "a%20b/items"
        );
        assert_eq!(
            apply_path_parameters("https://api.example.com/users/:123", &[]),
            "https://api.example.com/users/:123"
        );
    }

    #[test]
    fn synchronize_and_ensure_path_parameters_respect_stale_rows() {
        let mut request = HttpRequest {
            url: Some("https://api.example.com/users/:userId".to_owned()),
            path_parameters: vec![enabled("stale", "old"), disabled("kept", "x")],
            ..HttpRequest::default()
        };
        assert!(synchronize_path_parameters(&mut request));
        assert_eq!(
            request
                .path_parameters
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["userId", "kept"]
        );

        let mut extra = HttpRequest {
            url: Some("https://api.example.com/users/:userId".to_owned()),
            path_parameters: vec![enabled("ownerId", "42")],
            ..HttpRequest::default()
        };
        assert!(ensure_path_parameters_from_url(&mut extra));
        assert_eq!(
            extra
                .path_parameters
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            vec!["userId", "ownerId"]
        );
    }

    #[test]
    fn rename_remove_and_add_path_parameters_cover_edge_cases() {
        let mut request = HttpRequest {
            url: Some("https://api.example.com/users/:userId/posts/:userId".to_owned()),
            path_parameters: vec![enabled("userId", "42"), enabled("postId", "7")],
            ..HttpRequest::default()
        };
        assert!(!rename_path_parameter_at(&mut request, 9, "missing"));
        assert!(!rename_path_parameter_at(&mut request, 0, "userId"));
        rename_path_parameter_at(&mut request, 0, "accountId");
        assert_eq!(
            request.url.as_deref(),
            Some("https://api.example.com/users/:accountId/posts/:accountId")
        );
        assert!(!remove_path_parameter_at(&mut request, 9));
        assert!(remove_path_parameter_at(&mut request, 0));
        assert_eq!(
            request.url.as_deref(),
            Some("https://api.example.com/users/posts")
        );

        let mut bare = HttpRequest::default();
        add_path_parameter(&mut bare);
        assert_eq!(bare.url.as_deref(), Some("/:param"));
        add_path_parameter(&mut bare);
        assert_eq!(bare.url.as_deref(), Some("/:param/:param2"));
    }

    #[test]
    fn append_and_remove_preserve_query_and_fragment_and_handle_trailing_slash() {
        let mut request = HttpRequest {
            url: Some("https://api.example.com/users/?a=1#frag".to_owned()),
            ..HttpRequest::default()
        };
        add_path_parameter(&mut request);
        assert_eq!(
            request.url.as_deref(),
            Some("https://api.example.com/users/:param?a=1#frag")
        );
        let mut rename_bare = HttpRequest {
            url: Some(":old/posts".to_owned()),
            path_parameters: vec![enabled("old", "1")],
            ..HttpRequest::default()
        };
        rename_path_parameter_at(&mut rename_bare, 0, "new");
        assert_eq!(rename_bare.url.as_deref(), Some(":new/posts"));
        let mut off = HttpRequest {
            url: Some("https://api.example.com/:id".to_owned()),
            path_parameters: vec![disabled("id", "1")],
            ..HttpRequest::default()
        };
        assert!(remove_path_parameter_at(&mut off, 0));
        assert_eq!(off.url.as_deref(), Some("https://api.example.com/:id"));
    }
}
