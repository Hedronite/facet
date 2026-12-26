use std::{borrow::Cow, future::Future, future::pending, path::Path, time::Instant};

use probe_core::{HttpRequest, RequestSettings};
use reqwest::{Client, Request, header::HeaderMap, redirect::Policy};

use crate::{
    ClusterTls, ExecutionOptions, HttpError, HttpResponse, ResponseHeader,
    request::build_request,
    response::{CollectedBody, collect_bounded, map_reqwest_error, stream_to_file},
};

const DEFAULT_MAX_REDIRECTS: usize = 10;

#[derive(Clone, Copy)]
enum TransportMode {
    Standard,
    Locked,
}

#[derive(Clone, Copy)]
enum RedirectMode {
    Follow(usize),
    None,
}

#[derive(Clone, Copy)]
enum ProxyMode {
    Environment,
    Disabled,
}

/// Reusable asynchronous HTTP engine shared by every interface.
#[derive(Clone)]
pub struct HttpEngine {
    default_client: Client,
    cluster_tls: Option<ClusterTls>,
}

impl std::fmt::Debug for HttpEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpEngine")
            .field("cluster_tls", &self.cluster_tls)
            .finish_non_exhaustive()
    }
}

impl HttpEngine {
    /// Creates an engine with the default redirect policy.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::ClientConfiguration`] if the underlying HTTP client
    /// cannot be constructed.
    pub fn new() -> Result<Self, HttpError> {
        Ok(Self {
            default_client: build_client(
                RedirectMode::Follow(DEFAULT_MAX_REDIRECTS),
                None,
                ProxyMode::Environment,
            )?,
            cluster_tls: None,
        })
    }

    /// Creates a verified client-certificate engine restricted to one cluster.
    /// Credential material remains in the transport and is never added to the
    /// request model, persisted history, or presentation output.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::ClientConfiguration`] if the TLS-configured client
    /// cannot be constructed.
    pub fn with_cluster_tls(cluster_tls: ClusterTls) -> Result<Self, HttpError> {
        Ok(Self {
            default_client: build_client(
                RedirectMode::Follow(DEFAULT_MAX_REDIRECTS),
                Some(&cluster_tls),
                ProxyMode::Disabled,
            )?,
            cluster_tls: Some(cluster_tls),
        })
    }

    /// Executes a request until completion.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`] when request construction, validation, or
    /// transport fails.
    pub async fn execute(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
    ) -> Result<HttpResponse, HttpError> {
        self.execute_cancellable(request, options, pending::<()>())
            .await
    }

    /// Executes a request while streaming its response body to a file.
    ///
    /// The destination is replaced only after the full response body has been written.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`] when request execution or output file writing
    /// fails.
    pub async fn execute_to_file(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        output: &Path,
    ) -> Result<HttpResponse, HttpError> {
        self.execute_cancellable_to_file(request, options, output, pending::<()>())
            .await
    }

    /// Executes a request, cancelling it when `cancellation` completes.
    ///
    /// Dropping the execution future also cancels the underlying reqwest request.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Cancelled`] when `cancellation` completes first, or
    /// the execution error otherwise.
    pub async fn execute_cancellable<C>(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        cancellation: C,
    ) -> Result<HttpResponse, HttpError>
    where
        C: Future + Send,
    {
        self.execute_with_cancellation(
            request,
            options,
            None,
            TransportMode::Standard,
            cancellation,
        )
        .await
    }

    /// Executes a cancellable request while streaming its response body to a file.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Cancelled`] when `cancellation` completes first, or
    /// the execution/output error otherwise.
    pub async fn execute_cancellable_to_file<C>(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        output: &Path,
        cancellation: C,
    ) -> Result<HttpResponse, HttpError>
    where
        C: Future + Send,
    {
        self.execute_with_cancellation(
            request,
            options,
            Some(output),
            TransportMode::Standard,
            cancellation,
        )
        .await
    }

    /// Secret-request send: no redirects and no proxy environment.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Cancelled`] when `cancellation` completes first, or
    /// the execution error otherwise.
    pub async fn execute_cancellable_locked<C>(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        cancellation: C,
    ) -> Result<HttpResponse, HttpError>
    where
        C: Future + Send,
    {
        self.execute_with_cancellation(request, options, None, TransportMode::Locked, cancellation)
            .await
    }

    /// Secret-request send to a file: no redirects and no proxy environment.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Cancelled`] when `cancellation` completes first, or
    /// the execution/output error otherwise.
    pub async fn execute_cancellable_to_file_locked<C>(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        output: &Path,
        cancellation: C,
    ) -> Result<HttpResponse, HttpError>
    where
        C: Future + Send,
    {
        self.execute_with_cancellation(
            request,
            options,
            Some(output),
            TransportMode::Locked,
            cancellation,
        )
        .await
    }

    async fn execute_with_cancellation<C>(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        output: Option<&Path>,
        mode: TransportMode,
        cancellation: C,
    ) -> Result<HttpResponse, HttpError>
    where
        C: Future + Send,
    {
        tokio::pin!(cancellation);
        tokio::select! {
            biased;
            _ = &mut cancellation => Err(HttpError::Cancelled),
            response = self.execute_inner(request, options, output, mode) => response,
        }
    }

    async fn execute_inner(
        &self,
        request: &HttpRequest,
        options: &ExecutionOptions,
        output: Option<&Path>,
        mode: TransportMode,
    ) -> Result<HttpResponse, HttpError> {
        let client = self.client_for(&request.settings, mode)?;
        let builder = build_request(&client, request, options).await?;
        let built = builder.build().map_err(|error| map_reqwest_error(&error))?;
        if let Some(tls) = &self.cluster_tls {
            validate_cluster_request(tls, &built)?;
        }
        let started = Instant::now();
        let mut response = client
            .execute(built)
            .await
            .map_err(|error| map_reqwest_error(&error))?;
        let status = response.status();
        let url = response.url().to_string();
        let headers = response_headers(response.headers());
        let body = receive_body(&mut response, output, options).await?;
        Ok(HttpResponse {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or_default().to_owned(),
            url,
            duration: started.elapsed(),
            size: body.size,
            headers,
            body: body.preview,
            body_complete: body.complete,
            body_file: body.file,
            body_retention_error: body.retention_error,
        })
    }

    fn client_for(
        &self,
        settings: &RequestSettings,
        mode: TransportMode,
    ) -> Result<Cow<'_, Client>, HttpError> {
        if matches!(mode, TransportMode::Locked) {
            return build_client(
                RedirectMode::None,
                self.cluster_tls.as_ref(),
                ProxyMode::Disabled,
            )
            .map(Cow::Owned);
        }
        let follow = settings.follow_redirects.unwrap_or(true);
        let maximum = settings.max_redirects.unwrap_or(DEFAULT_MAX_REDIRECTS);
        if follow && maximum == DEFAULT_MAX_REDIRECTS {
            Ok(Cow::Borrowed(&self.default_client))
        } else {
            let redirect = if follow {
                RedirectMode::Follow(maximum)
            } else {
                RedirectMode::None
            };
            let proxy = if self.cluster_tls.is_some() {
                ProxyMode::Disabled
            } else {
                ProxyMode::Environment
            };
            build_client(redirect, self.cluster_tls.as_ref(), proxy).map(Cow::Owned)
        }
    }
}

async fn receive_body(
    response: &mut reqwest::Response,
    output: Option<&Path>,
    options: &ExecutionOptions,
) -> Result<CollectedBody, HttpError> {
    match output {
        Some(output) => Ok(CollectedBody {
            preview: Vec::new(),
            size: stream_to_file(response, output).await?,
            complete: false,
            file: None,
            retention_error: None,
        }),
        None => {
            let expected_size = response.content_length();
            collect_bounded(response, options.response_cache.as_ref(), expected_size).await
        }
    }
}

fn validate_cluster_request(tls: &ClusterTls, built: &Request) -> Result<(), HttpError> {
    // Validate the final URL after path/query substitution, not the
    // template URL. Never send certificate credentials to another origin.
    if !tls.permits(built.url()) {
        return Err(crate::cluster_tls::configuration(
            "request is outside the configured cluster origin",
        ));
    }
    if built.headers().keys().any(|name| {
        matches!(
            name.as_str(),
            "authorization" | "proxy-authorization" | "host"
        ) || name.as_str().starts_with("impersonate-")
    }) {
        return Err(crate::cluster_tls::configuration(
            "cluster certificate profile cannot be combined with authentication, Host or impersonation headers",
        ));
    }
    Ok(())
}

fn redirect_url_allowed(origin: &reqwest::Url, target: &reqwest::Url) -> bool {
    target.origin() == origin.origin()
        && target.username().is_empty()
        && target.password().is_none()
}

fn build_cluster_redirect_policy(tls: &ClusterTls, maximum: usize) -> Policy {
    let origin = tls.origin.clone();
    Policy::custom(move |attempt| {
        if !redirect_url_allowed(&origin, attempt.url()) {
            attempt.error("redirect is outside the configured cluster origin")
        } else if attempt.previous().len() >= maximum {
            attempt.error("too many redirects")
        } else {
            attempt.follow()
        }
    })
}

fn build_client(
    redirect: RedirectMode,
    cluster_tls: Option<&ClusterTls>,
    proxy: ProxyMode,
) -> Result<Client, HttpError> {
    let policy = match (redirect, cluster_tls) {
        (RedirectMode::None, _) => Policy::none(),
        (RedirectMode::Follow(maximum), Some(tls)) => build_cluster_redirect_policy(tls, maximum),
        (RedirectMode::Follow(maximum), None) => Policy::limited(maximum),
    };
    let mut builder = Client::builder().redirect(policy);
    if matches!(proxy, ProxyMode::Disabled) {
        builder = builder.no_proxy();
    }
    if let Some(tls) = cluster_tls {
        builder = builder
            .tls_certs_only(tls.roots.clone())
            .identity(tls.identity.clone())
            .tls_sslkeylogfile(false);
    }
    builder
        .build()
        .map_err(|error| HttpError::ClientConfiguration(error.to_string()))
}

fn response_headers(headers: &HeaderMap) -> Vec<ResponseHeader> {
    let mut headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| ResponseHeader {
            name: name.as_str().to_owned(),
            value: String::from_utf8_lossy(value.as_bytes()).into_owned(),
        })
        .collect();
    headers.sort_by(|left, right| (&left.name, &left.value).cmp(&(&right.name, &right.value)));
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_for_reuses_default_and_builds_locked_or_custom_clients() {
        let Ok(engine) = HttpEngine::new() else {
            return;
        };
        let default = engine.client_for(&RequestSettings::default(), TransportMode::Standard);
        assert!(matches!(default, Ok(Cow::Borrowed(_))));
        let locked = engine.client_for(&RequestSettings::default(), TransportMode::Locked);
        assert!(matches!(locked, Ok(Cow::Owned(_))));
        let no_redirect = engine.client_for(
            &RequestSettings {
                follow_redirects: Some(false),
                ..RequestSettings::default()
            },
            TransportMode::Standard,
        );
        assert!(matches!(no_redirect, Ok(Cow::Owned(_))));
        let limited = engine.client_for(
            &RequestSettings {
                max_redirects: Some(2),
                ..RequestSettings::default()
            },
            TransportMode::Standard,
        );
        assert!(matches!(limited, Ok(Cow::Owned(_))));
        assert!(format!("{engine:?}").contains("HttpEngine"));
    }

    #[tokio::test]
    async fn locked_file_execution_honors_immediate_cancellation() {
        let Ok(engine) = HttpEngine::new() else {
            return;
        };
        let res = engine
            .execute_cancellable_to_file_locked(
                &HttpRequest::default(),
                &ExecutionOptions::default(),
                Path::new("unused.bin"),
                std::future::ready(()),
            )
            .await;
        assert_eq!(res, Err(HttpError::Cancelled));
    }

    #[test]
    fn redirect_url_allowed_checks_origin_and_userinfo() {
        let (Ok(origin), Ok(same), Ok(foreign), Ok(user), Ok(pass)) = (
            reqwest::Url::parse("https://127.0.0.1:8443"),
            reqwest::Url::parse("https://127.0.0.1:8443/next"),
            reqwest::Url::parse("https://other.example:8443/next"),
            reqwest::Url::parse("https://u@127.0.0.1:8443/next"),
            reqwest::Url::parse("https://:p@127.0.0.1:8443/next"),
        ) else {
            return;
        };
        assert!(redirect_url_allowed(&origin, &same));
        assert!(!redirect_url_allowed(&origin, &foreign));
        assert!(!redirect_url_allowed(&origin, &user));
        assert!(!redirect_url_allowed(&origin, &pass));
    }
}
