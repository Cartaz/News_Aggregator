//! Feed fetch orchestration: HTTP download, HTML auto-discovery,
//! conditional 304 short-circuit, and RSS/Atom parsing.

use futures_util::stream::{FuturesUnordered, StreamExt};
use jiff::Timestamp;
use na_core::constants::FeedDefaults;
use na_core::error::FeedError;
use na_core::feed_discovery::{candidate_feed_urls, is_feed_url, looks_like_html, looks_like_xml};
use na_core::feed_link_extractor::extract_feed_links;
use na_core::feed_parser::parse_feed_bytes;
use na_core::models::FeedItem;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::http::{DiscoveryFallbackGuard, FeedRequest, HttpClient, HttpFetchResult, host_key};

/// Maximum concurrent discovery candidate probes per feed.
const DISCOVERY_MAX_CONCURRENCY: usize = FeedDefaults::MAX_FEED_CANDIDATES;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedFetchResult {
    pub title: String,
    pub items: Vec<FeedItem>,
    pub resolved_url: String,
    pub etag: String,
    pub last_modified: String,
    pub not_modified: bool,
    /// A better candidate failed temporarily: use this one only for a while.
    pub provisional: bool,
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
            provisional: false,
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
        provisional: false,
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

    let guard = DiscoveryFallbackGuard::new();
    let response = match client.fetch_feed_guarded(req, &guard, cancel.clone()).await {
        Ok(resp) => resp,
        Err(err) => {
            if matches!(err, FeedError::Cancelled) || err.is_transient() || is_feed_url(url) {
                return Err(err);
            }
            let mut candidates = candidate_feed_urls(url);
            // If the root host already rejected both primary and curl fallback (or
            // returned 403), skip probing standard paths on that same host while
            // still allowing explicit cross-host overrides (e.g. feeds.bloomberg.com).
            if guard.is_host_blocked(url) || err.status_code() == Some(403) {
                let origin_host = host_key(url);
                candidates.retain(|cand| host_key(cand) != origin_host);
                if candidates.is_empty() {
                    debug!("Host bloccato per {url} ({err}), evito tempesta di discovery");
                    return Err(err);
                }
            }
            debug!("Fetch iniziale fallito per {url}, provo i percorsi noti: {err}");
            let mut temporary_failure = None;
            if let Some(result) = try_candidate_group(
                client,
                &candidates,
                source_id,
                actual_timeout,
                &guard,
                cancel,
                now,
                &mut temporary_failure,
            )
            .await?
            {
                return Ok(result);
            }
            return Err(temporary_failure.unwrap_or(err));
        }
    };

    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }

    if response.not_modified || looks_like_xml(&response.content) {
        return result_from_http(response, source_id, url, now);
    }

    let link_candidates = extract_feed_links(&response.content, final_url_or(&response, url));
    let fallback_candidates: Vec<String> = if !is_feed_url(url) {
        candidate_feed_urls(url)
            .into_iter()
            .filter(|cand| !link_candidates.contains(cand))
            .collect()
    } else {
        Vec::new()
    };

    let mut temporary_failure = None;
    if let Some(result) = try_candidate_group(
        client,
        &link_candidates,
        source_id,
        actual_timeout,
        &guard,
        cancel.clone(),
        now,
        &mut temporary_failure,
    )
    .await?
    {
        return Ok(result);
    }
    if let Some(result) = try_candidate_group(
        client,
        &fallback_candidates,
        source_id,
        actual_timeout,
        &guard,
        cancel,
        now,
        &mut temporary_failure,
    )
    .await?
    {
        return Ok(result);
    }

    Err(temporary_failure.unwrap_or_else(|| {
        FeedError::parse(
            url,
            "contenuto non è un feed RSS/Atom né una pagina HTML con link a un feed. \
             Verifica che l'URL sia corretto.",
        )
    }))
}

/// Probe candidate URLs with bounded parallelism while preserving exact
/// deterministic index priority, provisional marking, error precedence, and
/// immediate cancellation of lower-priority probes once a winner settles.
#[allow(clippy::too_many_arguments)]
async fn try_candidate_group(
    client: &dyn HttpClient,
    candidates: &[String],
    source_id: &str,
    timeout_secs: u64,
    guard: &DiscoveryFallbackGuard,
    cancel: CancellationToken,
    now: Timestamp,
    temporary_failure: &mut Option<FeedError>,
) -> Result<Option<FeedFetchResult>, FeedError> {
    if candidates.is_empty() {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }

    let total = candidates.len();
    let max_concurrency = DISCOVERY_MAX_CONCURRENCY.min(total);
    let tokens: Vec<CancellationToken> = (0..total).map(|_| cancel.child_token()).collect();
    let mut results: Vec<Option<Result<FeedFetchResult, FeedError>>> =
        (0..total).map(|_| None).collect();
    let mut next_to_launch = 0usize;
    let mut next_to_commit = 0usize;
    // Exclusive upper bound on candidate indices still relevant; shrinks to
    // `winner + 1` as soon as an index produces a feed or stops discovery.
    let mut stop_before = total;
    let mut in_flight = FuturesUnordered::new();

    loop {
        while in_flight.len() < max_concurrency && next_to_launch < stop_before {
            if cancel.is_cancelled() {
                for tok in &tokens {
                    tok.cancel();
                }
                return Err(FeedError::Cancelled);
            }
            let idx = next_to_launch;
            next_to_launch += 1;
            let candidate = &candidates[idx];
            let tok = tokens[idx].clone();
            info!("Auto-discovery: provo {candidate}");
            in_flight.push(async move {
                let res = fetch_feed_only_guarded(
                    client,
                    FeedRequest {
                        url: candidate,
                        timeout_secs,
                        etag: "",
                        last_modified: "",
                        max_bytes: FeedDefaults::MAX_FEED_BYTES,
                    },
                    source_id,
                    guard,
                    tok,
                    now,
                )
                .await;
                (idx, res)
            });
        }

        let Some((idx, outcome)) = (tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                for tok in &tokens {
                    tok.cancel();
                }
                return Err(FeedError::Cancelled);
            }
            item = in_flight.next() => item,
        }) else {
            break;
        };

        if idx >= stop_before {
            continue;
        }

        let is_terminal = match &outcome {
            Ok(_) => true,
            Err(err) => err.stops_discovery(),
        };
        if is_terminal && idx + 1 < stop_before {
            for tok in &tokens[(idx + 1)..stop_before] {
                tok.cancel();
            }
            stop_before = idx + 1;
        }
        results[idx] = Some(outcome);

        while next_to_commit < stop_before {
            let Some(settled) = results[next_to_commit].take() else {
                break;
            };
            let candidate = &candidates[next_to_commit];
            next_to_commit += 1;
            match settled {
                Ok(mut result) => {
                    for tok in &tokens[next_to_commit..] {
                        tok.cancel();
                    }
                    info!("Auto-discovery: feed trovato a {candidate}");
                    result.provisional = temporary_failure.is_some();
                    return Ok(Some(result));
                }
                Err(err) if err.stops_discovery() => {
                    for tok in &tokens[next_to_commit..] {
                        tok.cancel();
                    }
                    return Err(err);
                }
                Err(err) => {
                    debug!("Candidato {candidate} non utilizzabile: {err}");
                    // An oversized document does not shrink back.
                    if err.is_transient() && !matches!(err, FeedError::TooLarge { .. }) {
                        temporary_failure.get_or_insert(err);
                    }
                }
            }
        }
    }

    Ok(None)
}

/// Fetch a URL that must be a feed itself: no discovery.
pub(crate) async fn fetch_feed_only(
    client: &dyn HttpClient,
    request: FeedRequest<'_>,
    source_id: &str,
    cancel: CancellationToken,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }
    let url = request.url;
    let response = client.fetch_feed(request, cancel.clone()).await?;
    parse_feed_only_response(response, url, source_id, cancel, now)
}

async fn fetch_feed_only_guarded(
    client: &dyn HttpClient,
    request: FeedRequest<'_>,
    source_id: &str,
    guard: &DiscoveryFallbackGuard,
    cancel: CancellationToken,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
    if cancel.is_cancelled() {
        return Err(FeedError::Cancelled);
    }
    let url = request.url;
    let response = client
        .fetch_feed_guarded(request, guard, cancel.clone())
        .await?;
    parse_feed_only_response(response, url, source_id, cancel, now)
}

fn parse_feed_only_response(
    response: HttpFetchResult,
    url: &str,
    source_id: &str,
    cancel: CancellationToken,
    now: Timestamp,
) -> Result<FeedFetchResult, FeedError> {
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
