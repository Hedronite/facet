//! Deterministic performance fixture generators shared by tests, benches, and examples.

pub(crate) const WORKSPACE_SIZES: [usize; 3] = [100, 1_000, 10_000];

const REQUESTS_PER_FOLDER: usize = 100;

/// Builds a deterministic, bundled OpenCollection workspace representative of
/// an API collection with folders, headers, query parameters, and JSON bodies.
pub(crate) fn bundled_workspace(request_count: usize) -> String {
    assert!(request_count > 0, "request count must be positive");

    let mut source = String::with_capacity(request_count * 600);
    source.push_str(
        "opencollection: 1.0.0\ninfo:\n  name: Performance fixture\nbundled: true\nitems:\n",
    );

    let mut folder_start = 0;
    while folder_start < request_count {
        append_folder(&mut source, folder_start, request_count);
        folder_start += REQUESTS_PER_FOLDER;
    }
    source
}

fn append_folder(source: &mut String, folder_start: usize, request_count: usize) {
    let folder_index = folder_start / REQUESTS_PER_FOLDER;
    source.push_str(&format!(
        "  - info:\n      name: Resource {folder_index:04}\n      type: folder\n      seq: {folder_index}\n    items:\n"
    ));

    let folder_end = (folder_start + REQUESTS_PER_FOLDER).min(request_count);
    for request_index in folder_start..folder_end {
        append_request(source, request_index);
    }
}

fn append_request(source: &mut String, request_index: usize) {
    source.push_str(&format!(
        concat!(
            "      - info:\n",
            "          name: Request {request_index:05}\n",
            "          type: http\n",
            "          seq: {request_index}\n",
            "        http:\n",
            "          method: POST\n",
            "          url: https://api.example.com/resources/{request_index}\n",
            "          headers:\n",
            "            - name: Accept\n",
            "              value: application/json\n",
            "            - name: X-Request-Id\n",
            "              value: request-{request_index:05}\n",
            "          params:\n",
            "            - name: page\n",
            "              value: \"1\"\n",
            "              type: query\n",
            "            - name: limit\n",
            "              value: \"50\"\n",
            "              type: query\n",
            "          body:\n",
            "            type: json\n",
            "            data: '{{\"request\":{request_index},\"active\":true}}'\n",
        ),
        request_index = request_index,
    ));
}
