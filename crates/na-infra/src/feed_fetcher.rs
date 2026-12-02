//! Feed fetch orchestration: HTTP download, HTML auto-discovery,
//! conditional 304 short-circuit, and RSS/Atom parsing.

use jiff::Timestamp;
use na_core::constants::FeedDefaults;
use na_core::error::FeedError;
use na_core::feed_discovery::{candidate_feed_urls, is_feed_url, looks_like_html, looks_like_xml};
use na_core::feed_link_extractor::extract_feed_links;
use na_core::feed_parser::parse_feed_bytes;
use na_core::models::FeedItem;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::http::{FeedRequest, HttpClient, HttpFetchResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedFetchResult {
    pub title: String,
    pub items: Vec<FeedItem>,
    pub resolved_url: String,
    pub etag: String,
    pub last_modified: String,
    pub not_modified: bool,
}

fn final_url_or<'a>(response: &'a HttpFetchResult, requested: &'a str) -> &'a str {
    if response.final_url.is_empty() {
        requested
    } else {
        &response.final_url
    }
}

fn result_from_http(
    response: HttpFetchResult,
    source_id: &str,
    resolved_url: &str,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
    if response.not_modified {
        return Ok(FeedFetchResult {
            title: String::new(),
            items: Vec::new(),
            resolved_url: resolved_url.to_string(),
            etag: response.etag,
            last_modified: response.last_modified,
            not_modified: true,
        });
    }
    // Relative links belong to the document actually served, after redirects.
    let base = final_url_or(&response, resolved_url);
    let (title, items) = parse_feed_bytes(&response.content, source_id, base, now)?;
    // An untitled feed is named after the address the user knows, not the redirect.
    let title = if title == base {
        resolved_url.to_string()
    } else {
        title
    };
    Ok(FeedFetchResult {
        title,
        items,
        resolved_url: resolved_url.to_string(),
        etag: response.etag,
        last_modified: response.last_modified,
        not_modified: false,
    })
}

/// Fetch and parse a feed URL, running HTML auto-discovery and site-specific
/// candidate fallback when the URL points to an HTML page or non-feed root.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_and_parse_resolved(
    client: &dyn HttpClient,
    url: &str,
    source_id: &str,
    timeout_secs: Option<u64>,
    etag: &str,
    last_modified: &str,
    cancel: CancellationToken,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }
    let actual_timeout = timeout_secs.unwrap_or(FeedDefaults::REQUEST_TIMEOUT_SECONDS);

    let req = FeedRequest {
        url,
        timeout_secs: actual_timeout,
        etag,
        last_modified,
        max_bytes: FeedDefaults::MAX_FEED_BYTES,
    };

    let response = match client.fetch_feed(req, cancel.clone()).await {
        Ok(resp) => resp,
        Err(err) => {
            if matches!(err, FeedError::Cancelled) || err.is_transient() || is_feed_url(url) {
                return Err(err);
            }
            debug!("Fetch iniziale fallito per {url}, provo i percorsi noti: {err}");
            return try_candidates(
                client,
                &candidate_feed_urls(url),
                source_id,
                actual_timeout,
                cancel,
                now,
                err,
            )
            .await;
        }
    };

    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }

    if response.not_modified || looks_like_xml(&response.content) {
        return result_from_http(response, source_id, url, now);
    }

    let mut candidates = extract_feed_links(&response.content, final_url_or(&response, url));
    if !is_feed_url(url) {
        for cand in candidate_feed_urls(url) {
            if !candidates.contains(&cand) {
                candidates.push(cand);
            }
        }
    }

    try_candidates(
        client,
        &candidates,
        source_id,
        actual_timeout,
        cancel,
        now,
        FeedError::parse(
            url,
            "contenuto non è un feed RSS/Atom né una pagina HTML con link a un feed. \
             Verifica che l'URL sia corretto.",
        ),
    )
    .await
}

async fn try_candidates(
    client: &dyn HttpClient,
    candidates: &[String],
    source_id: &str,
    timeout_secs: u64,
    cancel: CancellationToken,
    now: Timestamp,
    failure: FeedError,
) -> Result<FeedFetchResult, FeedError> {
    let mut temporary_failure = None;
    for candidate in candidates {
        if cancel.is_cancelled() {
            return Err(FeedError::Cancelled);
        }
        info!("Auto-discovery: provo {candidate}");
        match fetch_candidate(
            client,
            candidate,
            source_id,
            timeout_secs,
            cancel.clone(),
            now,
        )
        .await
        {
            Ok(mut result) => {
                info!("Auto-discovery: feed trovato a {candidate}");
                if temporary_failure.is_some() {
                    // A better candidate may be back later: do not settle on this one.
                    result.resolved_url.clear();
                    result.etag.clear();
                    result.last_modified.clear();
                }
                return Ok(result);
            }
            Err(err) if err.stops_discovery() => return Err(err),
            Err(err) => {
                debug!("Candidato {candidate} non utilizzabile: {err}");
                // An oversized document does not shrink back.
                if err.is_transient() && !matches!(err, FeedError::TooLarge { .. }) {
                    temporary_failure.get_or_insert(err);
                }
            }
        }
    }
    Err(temporary_failure.unwrap_or(failure))
}

async fn fetch_candidate(
    client: &dyn HttpClient,
    url: &str,
    source_id: &str,
    timeout_secs: u64,
    cancel: CancellationToken,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }
    let response = client
        .fetch_feed(
            FeedRequest {
                url,
                timeout_secs,
                etag: "",
                last_modified: "",
                max_bytes: FeedDefaults::MAX_FEED_BYTES,
            },
            cancel.clone(),
        )
        .await?;

    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }
    if looks_like_html(&response.content) {
        return Err(FeedError::parse(
            url,
            "il server ha risposto con HTML, non con un feed RSS/Atom. \
             Possibile causa: WAF/bot-detection che serve una challenge \
             page, oppure l'URL non punta a un feed reale.",
        ));
    }
    result_from_http(response, source_id, url, now)
}
