use std::sync::Arc;
use std::time::{Duration, Instant};

use moka::future::Cache;
use reqwest::header::{
    ACCEPT, CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED,
};
use reqwest::{Client, Response, StatusCode, redirect::Policy};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tracing::{debug, warn};
use url::Url;

use crate::error::{AppError, AppResult};

pub const CREATOR_DOCS_ORIGIN: &str = "https://create.roblox.com";
pub const CREATOR_DOCS_BASE: &str = "https://create.roblox.com/docs";
pub const CREATOR_SEARCH_API: &str =
    "https://apis.roblox.com/creator-resources-search-api/v1/search";
pub const REF_BASE: &str = "https://robloxapi.github.io/ref";

#[derive(Debug, Clone)]
pub struct CachedResponse {
    pub url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub body: Arc<Vec<u8>>,
    pub fetched_at: Instant,
    pub ttl: Duration,
}

impl CachedResponse {
    pub fn is_fresh(&self) -> bool {
        self.fetched_at.elapsed() < self.ttl
    }

    fn revalidate(&mut self, resp: &Response, ttl: Duration) {
        // On a 304, replace validators that were sent and retain omitted ones.
        if let Some(value) = header_value(resp, ETAG) {
            self.etag = Some(value);
        }
        if let Some(value) = header_value(resp, LAST_MODIFIED) {
            self.last_modified = Some(value);
        }
        self.fetched_at = Instant::now();
        self.ttl = ttl;
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Shared live HTTP client with conditional ETag / Last-Modified caching.
#[derive(Clone)]
pub struct LiveHttpClient {
    client: Client,
    cache: Cache<String, CachedResponse>,
}

impl LiveHttpClient {
    pub fn new() -> AppResult<Self> {
        let client = Client::builder()
            .user_agent(format!(
                "romcp/{} (Roblox Live MCP Server)",
                env!("CARGO_PKG_VERSION")
            ))
            .redirect(Policy::custom(|attempt| {
                if let Some(first) = attempt.previous().first()
                    && !allows_redirect(first, attempt.url())
                {
                    return attempt.error("redirect is outside the requested source");
                }
                Policy::default().redirect(attempt)
            }))
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(8)
            .build()
            .map_err(|e| AppError::Internal(format!("failed to build HTTP client: {e}")))?;

        let cache = Cache::builder()
            .max_capacity(512)
            .time_to_idle(Duration::from_secs(3600))
            .build();

        Ok(Self { client, cache })
    }

    pub fn inner(&self) -> &Client {
        &self.client
    }

    /// Populate the real cache for deterministic client tests without contacting upstream services.
    #[cfg(test)]
    pub(crate) async fn seed_text(&self, url: &str, content_type: &str, body: &str) {
        self.cache
            .insert(
                url.to_owned(),
                CachedResponse {
                    url: url.to_owned(),
                    status: 200,
                    content_type: Some(content_type.to_owned()),
                    etag: None,
                    last_modified: None,
                    body: Arc::new(body.as_bytes().to_vec()),
                    fetched_at: Instant::now(),
                    ttl: Duration::from_secs(3600),
                },
            )
            .await;
    }

    /// Fetch raw bytes with TTL + HTTP conditional revalidation (`If-None-Match` / `If-Modified-Since`).
    /// Pass `force_refresh = true` to bypass local freshness TTL (still uses conditional ETag if available).
    pub async fn get_cached(
        &self,
        url: &str,
        ttl: Duration,
        force_refresh: bool,
    ) -> AppResult<CachedResponse> {
        let existing = self.cache.get(url).await;
        if let Some(ref entry) = existing
            && !force_refresh
            && entry.is_fresh()
            && entry.fetched_at.elapsed() < ttl
        {
            debug!(%url, "cache hit (fresh)");
            return Ok(entry.clone());
        }

        let mut req = self.client.get(url);
        if let Some(ref entry) = existing {
            if let Some(ref etag) = entry.etag {
                req = req.header(IF_NONE_MATCH, etag);
            }
            if let Some(ref lm) = entry.last_modified {
                req = req.header(IF_MODIFIED_SINCE, lm);
            }
        }

        let resp = req.send().await.map_err(|source| AppError::Http {
            url: url.to_string(),
            source,
        })?;

        let status = resp.status();
        if status == StatusCode::NOT_MODIFIED
            && let Some(mut entry) = existing
        {
            debug!(%url, "cache revalidated (304 Not Modified)");
            entry.revalidate(&resp, ttl);
            self.cache.insert(url.to_string(), entry.clone()).await;
            return Ok(entry);
        }

        if status == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("HTTP 404 for {url}")));
        }

        if !status.is_success() {
            return Err(AppError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
                message: error_preview(resp).await,
            });
        }

        let content_type = header_value(&resp, CONTENT_TYPE);
        let etag = header_value(&resp, ETAG);
        let last_modified = header_value(&resp, LAST_MODIFIED);
        let final_url = resp.url().to_string();

        let bytes = resp.bytes().await.map_err(|source| AppError::Http {
            url: url.to_string(),
            source,
        })?;

        let entry = CachedResponse {
            url: final_url,
            status: status.as_u16(),
            content_type,
            etag,
            last_modified,
            body: Arc::new(bytes.to_vec()),
            fetched_at: Instant::now(),
            ttl,
        };

        self.cache.insert(url.to_string(), entry.clone()).await;
        Ok(entry)
    }

    pub async fn get_text(&self, url: &str, ttl: Duration) -> AppResult<String> {
        Ok(self.get_cached(url, ttl, false).await?.text())
    }

    pub async fn get_json<T: DeserializeOwned>(&self, url: &str, ttl: Duration) -> AppResult<T> {
        let resp = self.get_cached(url, ttl, false).await?;
        serde_json::from_slice(&resp.body).map_err(|e| AppError::parse(url, e.to_string()))
    }

    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        url: &str,
        body: &B,
    ) -> AppResult<T> {
        let resp = self
            .client
            .post(url)
            .header(ACCEPT, "application/json")
            .json(body)
            .send()
            .await
            .map_err(|source| AppError::Http {
                url: url.to_string(),
                source,
            })?;

        let status = resp.status();
        if !status.is_success() {
            warn!(%url, status = status.as_u16(), "POST JSON failed");
            return Err(AppError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
                message: error_preview(resp).await,
            });
        }

        let bytes = resp.bytes().await.map_err(|source| AppError::Http {
            url: url.to_string(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|e| AppError::parse(url, e.to_string()))
    }
}

fn header_value(resp: &Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers().get(name)?.to_str().ok().map(str::to_owned)
}

/// Do not download a complete upstream error page just to display its first few lines.
async fn error_preview(mut response: Response) -> String {
    const CHARS: usize = 300;
    // One UTF-8 character occupies at most four bytes.
    const BYTES: usize = CHARS * 4;
    let fallback = response
        .status()
        .canonical_reason()
        .unwrap_or("no error details");
    let mut bytes = Vec::new();
    while bytes.len() < BYTES {
        let Ok(Some(chunk)) = response.chunk().await else {
            break;
        };
        bytes.extend_from_slice(&chunk[..chunk.len().min(BYTES - bytes.len())]);
        // A chunk may split the last character. Wait for one more scalar
        // before returning early so a partial UTF-8 sequence never replaces it.
        if bytes.len() > CHARS && String::from_utf8_lossy(&bytes).chars().nth(CHARS).is_some() {
            break;
        }
    }
    let preview: String = String::from_utf8_lossy(&bytes)
        .chars()
        .take(CHARS)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = preview.trim();
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedSource {
    CreatorDocs,
    RobloxApiRef,
}

fn documentation_source(url: &Url) -> Option<AllowedSource> {
    let (root, source) = match url.host_str()? {
        "create.roblox.com" => ("/docs", AllowedSource::CreatorDocs),
        "robloxapi.github.io" => ("/ref", AllowedSource::RobloxApiRef),
        _ => return None,
    };
    let suffix = url.path().strip_prefix(root)?;
    (suffix.is_empty() || suffix.starts_with('/')).then_some(source)
}

fn allows_redirect(first: &Url, next: &Url) -> bool {
    first.origin() == next.origin()
        && next.username().is_empty()
        && next.password().is_none()
        && documentation_source(first)
            .is_none_or(|source| documentation_source(next) == Some(source))
}

/// Accept only the two documentation sources, without credentials or a custom port.
/// Plain HTTP documentation links are upgraded before any request is made.
pub fn validate_allowed_url(raw: &str) -> AppResult<(Url, AllowedSource)> {
    let mut url =
        Url::parse(raw.trim()).map_err(|e| AppError::InvalidInput(format!("invalid URL: {e}")))?;
    if matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && let Some(source) = documentation_source(&url)
    {
        let _ = url.set_scheme("https");
        return Ok((url, source));
    }
    // The origin describes the rejected destination without echoing credentials/query strings.
    Err(AppError::DisallowedUrl(url.origin().ascii_serialization()))
}

/// Safely slices UTF-8 text by character offsets without splitting multi-byte chars.
pub fn paginate_text(text: &str, offset: usize, max_chars: usize) -> (String, usize, bool) {
    let total_chars = text.chars().count();
    if offset >= total_chars || max_chars == 0 {
        return (String::new(), total_chars, false);
    }

    let mut start_byte = 0;
    let mut end_byte = text.len();
    let mut found_start = false;
    let end_char = offset.saturating_add(max_chars);

    for (idx, (byte_idx, _)) in text.char_indices().enumerate() {
        if idx == offset {
            start_byte = byte_idx;
            found_start = true;
        }
        if idx == end_char {
            end_byte = byte_idx;
            break;
        }
    }

    if !found_start {
        return (String::new(), total_chars, false);
    }

    let truncated = end_char < total_chars;
    (
        text[start_byte..end_byte].to_string(),
        total_chars,
        truncated,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowed_urls() {
        let (u, src) = validate_allowed_url("https://create.roblox.com/docs/cloud").unwrap();
        assert_eq!(src, AllowedSource::CreatorDocs);
        assert_eq!(u.as_str(), "https://create.roblox.com/docs/cloud");

        let (_, src) =
            validate_allowed_url("https://robloxapi.github.io/ref/class/Part.html").unwrap();
        assert_eq!(src, AllowedSource::RobloxApiRef);

        assert!(validate_allowed_url("https://create.roblox.com/dashboard").is_err());
        assert!(validate_allowed_url("https://example.com/docs").is_err());
        assert!(validate_allowed_url("http://127.0.0.1/docs").is_err());
    }

    #[test]
    fn normalizes_http_links_and_validates_redirect_scope() {
        let (url, _) = validate_allowed_url("http://create.roblox.com/docs/old").unwrap();
        assert_eq!(url.scheme(), "https");
        assert!(allows_redirect(&url, &url.join("new").unwrap()));
        assert!(!allows_redirect(&url, &url.join("/dashboard").unwrap()));
        assert!(!allows_redirect(&url, &Url::parse(REF_BASE).unwrap()));
        assert!(validate_allowed_url("https://create.roblox.com:8443/docs").is_err());
        let err =
            validate_allowed_url("https://reader:private@create.roblox.com/docs").unwrap_err();
        assert!(!err.to_string().contains("private"));
    }

    #[tokio::test]
    async fn error_previews_are_short_printable_and_have_a_fallback() {
        let response = http::Response::builder()
            .status(500)
            .body("á".repeat(500))
            .unwrap();
        assert_eq!(error_preview(response.into()).await, "á".repeat(300));
        let response = http::Response::builder()
            .status(403)
            .body("  denied\r\n")
            .unwrap();
        assert_eq!(error_preview(response.into()).await, "denied");
        let response = http::Response::builder().status(503).body("").unwrap();
        assert_eq!(error_preview(response.into()).await, "Service Unavailable");
    }

    #[tokio::test]
    async fn revalidation_updates_validators_without_replacing_the_body() {
        let http = LiveHttpClient::new().unwrap();
        let url = "fixture:etag";
        http.seed_text(url, "text/plain", "unchanged").await;
        let mut entry = http.cache.get(url).await.unwrap();
        entry.etag = Some("old".into());
        entry.last_modified = Some("Mon, 01 Jun 2026 00:00:00 GMT".into());
        let response = http::Response::builder()
            .status(304)
            .header(ETAG, "new")
            .body("")
            .unwrap();
        entry.revalidate(&response.into(), Duration::from_secs(90));
        assert_eq!(entry.etag.as_deref(), Some("new"));
        assert_eq!(
            entry.last_modified.as_deref(),
            Some("Mon, 01 Jun 2026 00:00:00 GMT")
        );
        assert_eq!(entry.ttl, Duration::from_secs(90));
        assert_eq!(entry.text(), "unchanged");
    }

    #[tokio::test]
    async fn fresh_cache_obeys_callers_ttl() {
        let http = LiveHttpClient::new().unwrap();
        // A non-network URL makes an attempted fetch an immediate, deterministic error.
        let url = "fixture:cached";
        http.seed_text(url, "text/plain", "fixture").await;
        assert_eq!(
            http.get_text(url, Duration::from_secs(10)).await.unwrap(),
            "fixture"
        );
        assert!(matches!(
            http.get_text(url, Duration::ZERO).await,
            Err(AppError::Http { .. })
        ));
    }

    #[test]
    fn paginates_unicode_safely() {
        let s = "héllo 🌍 world";
        let (chunk, total, truncated) = paginate_text(s, 1, 6);
        assert_eq!(chunk, "éllo 🌍");
        assert_eq!(total, 13);
        assert!(truncated);
    }
}
