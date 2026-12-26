//! Verified, origin-scoped client-certificate transport. No credential bytes are
//! exposed to request serialization, recording or Debug output.

use reqwest::{Certificate, Identity, Url};

use crate::HttpError;

/// Client-certificate credentials restricted to one HTTPS origin.
#[derive(Clone)]
pub struct ClusterTls {
    pub(crate) origin: Url,
    pub(crate) roots: Vec<Certificate>,
    pub(crate) identity: Identity,
}

impl std::fmt::Debug for ClusterTls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClusterTls")
            .field("origin", &self.origin.as_str())
            .finish_non_exhaustive()
    }
}

impl ClusterTls {
    /// Parses an HTTPS server origin, trusted CA PEM bundle, and combined client
    /// certificate/private-key PEM. Rejects insecure or ambiguous server URLs.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::ClientConfiguration`] when the server URL is not a
    /// bare HTTPS origin or when either PEM input cannot be parsed.
    pub fn from_pem(server: &str, ca: &[u8], client_identity: &[u8]) -> Result<Self, HttpError> {
        let origin = parse_cluster_origin(server)?;
        let roots = Certificate::from_pem_bundle(ca)
            .map_err(|_| configuration("invalid cluster CA PEM bundle"))?;
        if roots.is_empty() {
            return Err(configuration("cluster CA PEM bundle is empty"));
        }
        let identity = Identity::from_pem(client_identity)
            .map_err(|_| configuration("invalid cluster client certificate/private-key PEM"))?;
        Ok(Self {
            origin,
            roots,
            identity,
        })
    }

    pub(crate) fn permits(&self, url: &Url) -> bool {
        url.origin() == self.origin.origin()
            && url.username().is_empty()
            && url.password().is_none()
    }
}

fn parse_cluster_origin(server: &str) -> Result<Url, HttpError> {
    let origin = Url::parse(server)
        .map_err(|error| configuration(&format!("invalid cluster server URL: {error}")))?;
    if is_plain_https_origin(&origin) && has_only_origin_components(&origin) {
        Ok(origin)
    } else {
        Err(configuration(
            "cluster server must be an HTTPS origin without userinfo, path, query or fragment",
        ))
    }
}

fn is_plain_https_origin(origin: &Url) -> bool {
    origin.scheme() == "https" && origin.host_str().is_some()
}

fn has_only_origin_components(origin: &Url) -> bool {
    origin.username().is_empty()
        && origin.password().is_none()
        && origin.query().is_none()
        && origin.fragment().is_none()
        && origin.path() == "/"
}

pub(crate) fn configuration(message: &str) -> HttpError {
    HttpError::ClientConfiguration(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_pem_rejects_invalid_origins_and_pem_bundles() {
        assert!(parse_cluster_origin("https://127.0.0.1:8443").is_ok());
        for bad in [
            "not-a-url",
            "http://127.0.0.1:8443",
            "https://user:pass@127.0.0.1:8443",
            "https://127.0.0.1:8443/sub",
            "https://127.0.0.1:8443?a=1",
            "https://127.0.0.1:8443#frag",
        ] {
            assert!(
                parse_cluster_origin(bad).is_err(),
                "expected origin rejection for {bad}"
            );
        }
        assert!(ClusterTls::from_pem("https://127.0.0.1:8443", b"", b"").is_err());
        assert!(ClusterTls::from_pem("https://127.0.0.1:8443", b"not pem", b"").is_err());
    }
}
