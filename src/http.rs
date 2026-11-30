use std::sync::Arc;
use std::time::{Duration, Instant};

use moka::future::Cache;
use reqwest::header::{ACCEPT, CONTENT_TYPE, ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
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
            .user_agent(format!("romcp/{} (Roblox Live MCP Server)", env!("CARGO_PKG_VERSION")))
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
            entry.fetched_at = Instant::now();
            entry.ttl = ttl;
            self.cache.insert(url.to_string(), entry.clone()).await;
            return Ok(entry);
        }

        if status == StatusCode::NOT_FOUND {
            return Err(AppError::NotFound(format!("HTTP 404 for {url}")));
        }

        if !status.is_success() {
            let body_preview = resp.text().await.unwrap_or_default();
            let snippet: String = body_preview.chars().take(300).collect();
            return Err(AppError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let last_modified = resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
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
            let text = resp.text().await.unwrap_or_default();
            let snippet: String = text.chars().take(300).collect();
            warn!(%url, status = status.as_u16(), "POST JSON failed");
            return Err(AppError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let bytes = resp.bytes().await.map_err(|source| AppError::Http {
            url: url.to_string(),
            source,
        })?;
        serde_json::from_slice(&bytes).map_err(|e| AppError::parse(url, e.to_string()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedSource {
    CreatorDocs,
    RobloxApiRef,
}

/// Validates that a URL strictly belongs to `https://create.roblox.com/docs` or
/// `https://robloxapi.github.io/ref`.
pub fn validate_allowed_url(raw: &str) -> AppResult<(Url, AllowedSource)> {
    let parsed = Url::parse(raw.trim())
        .map_err(|e| AppError::InvalidInput(format!("invalid URL '{raw}': {e}")))?;

    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(AppError::DisallowedUrl(raw.to_string()));
    }

    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = parsed.path();

    if host == "create.roblox.com" && (path == "/docs" || path.starts_with("/docs/")) {
        let mut https_url = parsed;
        let _ = https_url.set_scheme("https");
        return Ok((https_url, AllowedSource::CreatorDocs));
    }

    if host == "robloxapi.github.io" && (path == "/ref" || path.starts_with("/ref/")) {
        let mut https_url = parsed;
        let _ = https_url.set_scheme("https");
        return Ok((https_url, AllowedSource::RobloxApiRef));
    }

    Err(AppError::DisallowedUrl(raw.to_string()))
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
    (text[start_byte..end_byte].to_string(), total_chars, truncated)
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
    fn paginates_unicode_safely() {
        let s = "héllo 🌍 world";
        let (chunk, total, truncated) = paginate_text(s, 1, 6);
        assert_eq!(chunk, "éllo 🌍");
        assert_eq!(total, 13);
        assert!(truncated);
    }
}
