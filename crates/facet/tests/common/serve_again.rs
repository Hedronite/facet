//! Re-serve a mock request on the address a previous [`serve_once`] used.

use std::{io, thread::JoinHandle};

use crate::serve_once::serve_once_at;

/// Serves one request again on the address a previous `serve_once` used,
/// so a replay resolves to the identical URL (and request hash).
pub(crate) fn serve_again(url: &str, body: Vec<u8>) -> io::Result<JoinHandle<Vec<u8>>> {
    let address = url.strip_prefix("http://").unwrap_or(url);
    Ok(serve_once_at(address, body, "application/json")?.1)
}
