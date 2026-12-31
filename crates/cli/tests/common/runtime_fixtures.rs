//! Runtime-generated HTTP fixture helpers.

use std::{fs, io, path::PathBuf};

use crate::{fixture_helper::fixture, temp_helper::temporary_path};

pub(crate) fn runtime_fixture(server_url: &str) -> io::Result<PathBuf> {
    let source = fs::read_to_string(fixture("phase5-http.yml"))?;
    let path = temporary_path("workspace.yml");
    fs::write(&path, source.replace("__SERVER_URL__", server_url))?;
    Ok(path)
}

pub(crate) fn runtime_variables_fixture(server_url: &str) -> io::Result<PathBuf> {
    let source = fs::read_to_string(fixture("phase-runtime-variables.yml"))?;
    let path = temporary_path("runtime-variables.yml");
    fs::write(&path, source.replace("__SERVER_URL__", server_url))?;
    Ok(path)
}
