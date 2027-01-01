//! Import-source fixture path helpers.

use std::path::PathBuf;

pub(crate) fn yaak_fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/yaak")
        .join(path)
}

pub(crate) fn postman_fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/postman")
        .join(path)
}
