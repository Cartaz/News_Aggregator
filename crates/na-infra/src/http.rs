//! Pooled async HTTP transport with conditional caching, bounded streaming,
//! instant CancellationToken abort, and lazy tier-2 WAF fallback.

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use futures_util::StreamExt;
use na_core::constants::FeedDefaults;
use na_core::error::FeedError;
use na_core::feed_discovery::looks_like_cloudflare_challenge;
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED, USER_AGENT,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFetchResult {
    pub content: Vec<u8>,
    pub etag: String,
    pub last_modified: String,
    pub not_modified: bool,
    pub final_url: String,
    pub content_type: String,
}

#[derive(Debug, Clone)]
pub struct FeedRequest<'a> {
    pub url: &'a str,
    pub timeout_secs: u64,
    pub etag: &'a str,
    pub last_modified: &'a str,
    pub max_bytes: usize,
}

/// Abstract HTTP transport so `feed_fetcher` and `site_icon_service` are
/// 100% deterministically testable without real network I/O.
pub trait HttpClient: Send + Sync {
    fn fetch_feed<'a>(
        &'a self,
        req: FeedRequest<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>>;

    fn fetch_resource<'a>(
        &'a self,
        url: &'a str,
        accept: &'a str,
        timeout_secs: u64,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>>;
}

/// Production pooled HTTP client (`reqwest` primary + lazy `curl` / `curl-impersonate` WAF tier-2).
pub struct ReqwestHttpClient {
    client: reqwest::Client,
}

impl ReqwestHttpClient {
    pub fn new() -> Result<Self, FeedError> {
        // reqwest uses the process-wide provider; an earlier client may have set it.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = Self::builder()
            .build()
            .or_else(|err| {
                // Without system certificates saved articles must stay readable.
                warn!("Certificati di sistema non disponibili, HTTPS non funzionerà: {err}");
                Self::builder().tls_certs_only([]).build()
            })
            .map_err(|e| {
                FeedError::Generic(format!("Impossibile inizializzare client HTTP: {e}"))
            })?;

        Ok(Self { client })
    }

    fn builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .pool_max_idle_per_host(4)
            .pool_idle_timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::limited(10))
            .user_agent(FeedDefaults::USER_AGENT)
    }

    async fn fetch_with_curl_fallback(
        &self,
        req: &FeedRequest<'_>,
        blocked: FeedError,
        cancel: &CancellationToken,
    ) -> Result<HttpFetchResult, FeedError> {
        if cancel.is_cancelled() {
            return Err(FeedError::Cancelled);
        }

        // Prefer curl-impersonate binary if installed, otherwise system curl (OpenSSL/HTTP2).
        let binary = detect_curl_fallback_binary().ok_or_else(|| blocked.clone())?;
        debug!("GET {} (tier-2 fallback: {binary})", req.url);

        let mut cmd = Command::new(binary);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .arg("--silent")
            // The proxy's "200 Connection established" is not the site's response.
            .arg("--suppress-connect-headers")
            // stdout carries headers and body, so the final URL goes to stderr.
            .arg("--write-out")
            .arg("%{stderr}%{url_effective}")
            .arg("--location")
            .arg("--compressed")
            .arg("--max-time")
            .arg(req.timeout_secs.max(1).to_string())
            .arg("--max-redirs")
            .arg("10")
            .arg("--include")
            .arg("-A")
            .arg(FeedDefaults::USER_AGENT)
            .arg("-H")
            .arg("Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
            .arg("-H")
            .arg("Accept-Language: en-US,en;q=0.9,it;q=0.8");

        if !req.etag.is_empty() {
            cmd.arg("-H").arg(format!("If-None-Match: {}", req.etag));
        }
        if !req.last_modified.is_empty() {
            cmd.arg("-H")
                .arg(format!("If-Modified-Since: {}", req.last_modified));
        }
        cmd.arg(req.url);

        let mut child = cmd.spawn().map_err(|_| blocked.clone())?;
        let mut stdout = child.stdout.take().ok_or_else(|| blocked.clone())?;
        let mut stderr = child.stderr.take().ok_or_else(|| blocked.clone())?;

        // Read bounded headers + body (allow up to 64 KiB for redirect header blocks)
        let hard_cap = req.max_bytes.saturating_add(64 * 1024);
        let mut raw = Vec::new();
        let mut buf = [0u8; 16 * 1024];

        loop {
            let n = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    return Err(FeedError::Cancelled);
                }
                res = stdout.read(&mut buf) => res.map_err(|e| {
                    FeedError::fetch(req.url, format!("fallback curl: {e}"), blocked.status_code())
                })?,
            };
            if n == 0 {
                break;
            }
            if raw.len() + n > hard_cap {
                let _ = child.kill().await;
                return Err(too_large(req.url, req.max_bytes));
            }
            raw.extend_from_slice(&buf[..n]);
        }

        let exit = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                return Err(FeedError::Cancelled);
            }
            st = child.wait() => st.map_err(|e| {
                FeedError::fetch(req.url, format!("fallback curl: {e}"), blocked.status_code())
            })?,
        };

        if !exit.success() {
            // The original cause says more than curl's exit status.
            debug!("Fallback {binary} fallito per {} ({exit})", req.url);
            return Err(blocked);
        }
        let mut notes = String::new();
        let _ = stderr.read_to_string(&mut notes).await;
        let final_url = effective_url(&notes).unwrap_or_else(|| req.url.to_string());

        let (status, headers, body) = parse_curl_http_response(&raw).ok_or_else(|| {
            FeedError::fetch(req.url, "risposta HTTP non valida", blocked.status_code())
        })?;

        if body.len() > req.max_bytes {
            return Err(too_large(req.url, req.max_bytes));
        }

        let etag = find_header(&headers, "etag");
        let last_modified = find_header(&headers, "last-modified");
        let content_type = find_header(&headers, "content-type");

        if status == 304 {
            return Ok(HttpFetchResult {
                content: Vec::new(),
                etag: if etag.is_empty() {
                    req.etag.to_string()
                } else {
                    etag
                },
                last_modified: if last_modified.is_empty() {
                    req.last_modified.to_string()
                } else {
                    last_modified
                },
                not_modified: true,
                final_url,
                content_type,
            });
        }

        if status != 200 {
            return Err(FeedError::fetch(
                req.url,
                format!(
                    "bloccato anche dal fallback browser (HTTP {status}). \
                     Prova con l'URL diretto del feed."
                ),
                Some(status),
            ));
        }

        if body.is_empty() {
            return Err(FeedError::fetch(req.url, "risposta vuota", Some(200)));
        }

        if looks_like_cloudflare_challenge(body) {
            return Err(FeedError::fetch(
                req.url,
                "Cloudflare JS challenge non superabile senza browser reale. \
                 Prova con un URL diretto del feed RSS.",
                Some(200),
            ));
        }

        Ok(HttpFetchResult {
            content: body.to_vec(),
            etag,
            last_modified,
            not_modified: false,
            final_url,
            content_type,
        })
    }
}

enum PrimaryOutcome {
    WafBlocked(FeedError),
    Fatal(FeedError),
}

fn classify_reqwest_error(url: &str, timeout_secs: u64, err: reqwest::Error) -> PrimaryOutcome {
    if err.is_timeout() {
        return PrimaryOutcome::Fatal(FeedError::fetch(
            url,
            format!("timeout ({timeout_secs}s)"),
            None,
        ));
    }
    let status = err.status().map(|s| s.as_u16());
    let is_connect = err.is_connect();
    let cause = describe_reqwest_error(err);
    if is_connect && is_tls_failure(&cause) {
        return PrimaryOutcome::WafBlocked(FeedError::fetch(
            url,
            format!("errore TLS: {cause}"),
            None,
        ));
    }
    PrimaryOutcome::Fatal(FeedError::fetch(url, cause, status))
}

/// Describe a transport error by its innermost cause: reqwest's own message
/// only says "error sending request" for DNS, TLS and refused connections alike.
fn describe_reqwest_error(err: reqwest::Error) -> String {
    let err = err.without_url();
    let mut innermost: &dyn std::error::Error = &err;
    while let Some(source) = innermost.source() {
        innermost = source;
    }
    innermost.to_string()
}

fn is_tls_failure(cause: &str) -> bool {
    let lower = cause.to_ascii_lowercase();
    ["certificate", "handshake", "tls", "ssl", "fatal alert"]
        .iter()
        .any(|marker| lower.contains(marker))
}

/// The URL curl ended at: the last line of stderr, after any warning of the
/// shell wrappers shipped with curl-impersonate.
fn effective_url(stderr: &str) -> Option<String> {
    let line = stderr.lines().last()?.trim();
    let url = url::Url::parse(line).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| line.to_string())
}

fn too_large(url: &str, max_bytes: usize) -> FeedError {
    FeedError::TooLarge {
        url: url.to_string(),
        max_bytes,
    }
}

async fn read_limited_stream(
    response: reqwest::Response,
    url: &str,
    max_bytes: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, FeedError> {
    if let Some(len) = response.content_length()
        && len as usize > max_bytes
    {
        return Err(too_large(url, max_bytes));
    }

    let mut collected = Vec::new();
    let mut stream = response.bytes_stream();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(FeedError::Cancelled),
            chunk = stream.next() => chunk,
        };
        let Some(chunk_res) = next else {
            break;
        };
        let chunk =
            chunk_res.map_err(|e| FeedError::fetch(url, describe_reqwest_error(e), None))?;
        if chunk.is_empty() {
            continue;
        }
        if collected.len() + chunk.len() > max_bytes {
            return Err(too_large(url, max_bytes));
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(collected)
}

fn header_str(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

type ParsedCurlResponse<'a> = (u16, Vec<(String, String)>, &'a [u8]);

fn detect_curl_fallback_binary() -> Option<&'static str> {
    use std::os::unix::fs::PermissionsExt;

    let path_var = std::env::var_os("PATH")?;
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path_var).collect();
    ["curl_chrome120", "curl-impersonate-chrome", "curl"]
        .into_iter()
        .find(|&candidate| {
            dirs.iter().any(|dir| {
                let full = dir.join(candidate);
                full.is_file()
                    && std::fs::metadata(&full).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
            })
        })
}

fn parse_curl_http_response(raw: &[u8]) -> Option<ParsedCurlResponse<'_>> {
    // Skip any 1xx / 3xx redirect header blocks emitted by `curl --include --location`
    let mut slice = raw;
    loop {
        let sep_pos = slice
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4))
            .or_else(|| slice.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)))?;
        let header_block = &slice[..sep_pos.0];
        let body = &slice[sep_pos.0 + sep_pos.1..];

        let header_text = String::from_utf8_lossy(header_block);
        let mut lines = header_text.lines();
        let status_line = lines.next()?;
        let status: u16 = status_line.split_whitespace().nth(1)?.parse().ok()?;

        // If this was a 1xx or 3xx (other than 304) followed by another HTTP/ header block, advance.
        if (matches!(status, 100..=199) || matches!(status, 300..=303 | 307 | 308))
            && body.starts_with(b"HTTP/")
        {
            slice = body;
            continue;
        }

        let mut headers = Vec::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
            }
        }
        return Some((status, headers, body));
    }
}

fn find_header(headers: &[(String, String)], name: &str) -> String {
    headers
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
        .unwrap_or_default()
}

impl HttpClient for ReqwestHttpClient {
    fn fetch_feed<'a>(
        &'a self,
        req: FeedRequest<'a>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>> {
        Box::pin(async move {
            match self.fetch_primary_exact(&req, &cancel).await {
                Ok(res) => Ok(res),
                Err(PrimaryOutcome::Fatal(err)) => Err(err),
                Err(PrimaryOutcome::WafBlocked(blocked)) => {
                    self.fetch_with_curl_fallback(&req, blocked, &cancel).await
                }
            }
        })
    }

    fn fetch_resource<'a>(
        &'a self,
        url: &'a str,
        accept: &'a str,
        timeout_secs: u64,
        max_bytes: usize,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<HttpFetchResult, FeedError>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(FeedError::Cancelled);
            }
            let builder = self
                .client
                .get(url)
                .timeout(Duration::from_secs(timeout_secs.max(1)))
                .header(USER_AGENT, FeedDefaults::USER_AGENT)
                .header(ACCEPT, accept);

            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(FeedError::Cancelled),
                res = builder.send() => res,
            }
            .map_err(|e| FeedError::fetch(url, describe_reqwest_error(e), None))?;

            let status = response.status().as_u16();
            if !response.status().is_success() {
                return Err(FeedError::fetch(
                    url,
                    format!("HTTP {status}"),
                    Some(status),
                ));
            }
            let final_url = response.url().to_string();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let content = read_limited_stream(response, url, max_bytes, &cancel).await?;
            Ok(HttpFetchResult {
                content,
                etag: String::new(),
                last_modified: String::new(),
                not_modified: false,
                final_url,
                content_type,
            })
        })
    }
}

impl ReqwestHttpClient {
    async fn fetch_primary_exact(
        &self,
        req: &FeedRequest<'_>,
        cancel: &CancellationToken,
    ) -> Result<HttpFetchResult, PrimaryOutcome> {
        if cancel.is_cancelled() {
            return Err(PrimaryOutcome::Fatal(FeedError::Cancelled));
        }

        let mut builder = self
            .client
            .get(req.url)
            .timeout(Duration::from_secs(req.timeout_secs.max(1)))
            .header(USER_AGENT, FeedDefaults::USER_AGENT)
            .header(
                ACCEPT,
                "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
            )
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9,it;q=0.8")
            .header("Upgrade-Insecure-Requests", "1");

        if !req.etag.is_empty() {
            builder = builder.header(IF_NONE_MATCH, req.etag);
        }
        if !req.last_modified.is_empty() {
            builder = builder.header(IF_MODIFIED_SINCE, req.last_modified);
        }

        debug!("GET {} (reqwest, timeout={}s)", req.url, req.timeout_secs);
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PrimaryOutcome::Fatal(FeedError::Cancelled)),
            res = builder.send() => res,
        }
        .map_err(|err| classify_reqwest_error(req.url, req.timeout_secs, err))?;

        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        let header_etag = header_str(response.headers(), ETAG);
        let header_lm = header_str(response.headers(), LAST_MODIFIED);
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if status == 304 {
            return Ok(HttpFetchResult {
                content: Vec::new(),
                etag: header_etag.unwrap_or_else(|| req.etag.to_string()),
                last_modified: header_lm.unwrap_or_else(|| req.last_modified.to_string()),
                not_modified: true,
                final_url,
                content_type,
            });
        }

        if matches!(status, 403 | 503) {
            return Err(PrimaryOutcome::WafBlocked(FeedError::fetch(
                req.url,
                format!("HTTP {status} (possibile blocco anti-bot)"),
                Some(status),
            )));
        }

        if !response.status().is_success() {
            return Err(PrimaryOutcome::Fatal(FeedError::fetch(
                req.url,
                format!("HTTP {status}"),
                Some(status),
            )));
        }

        let content = read_limited_stream(response, req.url, req.max_bytes, cancel)
            .await
            .map_err(PrimaryOutcome::Fatal)?;

        if content.is_empty() {
            return Err(PrimaryOutcome::Fatal(FeedError::fetch(
                req.url,
                "risposta vuota",
                Some(status),
            )));
        }

        if looks_like_cloudflare_challenge(&content) {
            return Err(PrimaryOutcome::WafBlocked(FeedError::fetch(
                req.url,
                "challenge anti-bot Cloudflare",
                Some(status),
            )));
        }

        // On 200 OK, use only the server's new validators (empty clears stale values!).
        Ok(HttpFetchResult {
            content,
            etag: header_etag.unwrap_or_default(),
            last_modified: header_lm.unwrap_or_default(),
            not_modified: false,
            final_url,
            content_type,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::effective_url;

    #[test]
    fn effective_url_ignores_other_text_on_stderr() {
        let url = "https://example.com/feed";
        assert_eq!(effective_url(url).as_deref(), Some(url));
        let noisy = format!("/bin/bash: warning: setlocale: LC_ALL\n{url}");
        assert_eq!(effective_url(&noisy).as_deref(), Some(url));
        assert_eq!(effective_url("bash: warning"), None);
        assert_eq!(effective_url(""), None);
    }
}
