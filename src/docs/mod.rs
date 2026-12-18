pub mod markdown;

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use regex::Regex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;
use tracing::{debug, warn};
use url::Url;

use crate::error::{AppError, AppResult};
use crate::http::{
    AllowedSource, CREATOR_DOCS_BASE, CREATOR_DOCS_ORIGIN, CREATOR_SEARCH_API, LiveHttpClient,
    paginate_text, validate_allowed_url,
};

pub use markdown::{
    MarkdownHeading, extract_headings, extract_section, html_to_clean_markdown, parse_frontmatter,
    slugify_heading,
};

pub const DEFAULT_MAX_CHARS: usize = 24_000;
pub const DEFAULT_INDEX_LIMIT: usize = 50;
pub const MAX_INDEX_LIMIT: usize = 500;
pub const DEFAULT_SEARCH_LIMIT: usize = 10;
pub const MAX_SEARCH_LIMIT: usize = 100;

pub const DOCS_PAGE_TTL: Duration = Duration::from_secs(5 * 60);
pub const DOCS_INDEX_TTL: Duration = Duration::from_secs(30 * 60);
pub const LATEST_FEATURES_TTL: Duration = Duration::from_secs(30 * 60);
pub const NEXT_DATA_TTL: Duration = Duration::from_secs(10 * 60);
pub const SEARCH_FALLBACK_TTL: Duration = Duration::from_secs(2 * 60);

// Keep the legacy MCP names while requesting the JSON feed listed by Creator Docs.
pub const LATEST_FEATURES_URL: &str = "https://create.roblox.com/docs/best-practices.json";
pub const DOCS_SEARCH_FALLBACK_URL: &str = "https://create.roblox.com/docs/api/search";
pub const DEFAULT_NAVIGATION_PATH: &str = "scripting/events/remote";

pub const SUPPORTED_CONTENT_TYPES: &[&str] = &[
    "LuaApi",
    "Article",
    "CloudApi",
    "DevForum",
    "Video",
    "CreatorHub",
];

/// Normalizes a relative Roblox Creator Docs path or full `create.roblox.com/docs` URL into
/// `(normalized_path, optional_fragment)`.
///
/// Examples:
/// - `scripting/events/remote` -> `("scripting/events/remote", None)`
/// - `/docs/reference/engine/classes/Part` -> `("reference/engine/classes/Part", None)`
/// - `en-us/cloud` -> `("cloud", None)`
/// - `reference/engine/classes/Humanoid.md#TakeDamage` -> `("reference/engine/classes/Humanoid", Some("TakeDamage"))`
/// - `https://create.roblox.com/docs/reference/engine/datatypes/Vector3#one` -> `("reference/engine/datatypes/Vector3", Some("one"))`
pub fn normalize_docs_path(input: &str) -> AppResult<(String, Option<String>)> {
    let trimmed = input.trim();

    let (raw_path, fragment) = if trimmed.contains("://") || trimmed.starts_with("//") {
        let candidate = if trimmed.starts_with("//") {
            format!("https:{trimmed}")
        } else {
            trimmed.to_string()
        };
        let parsed = canonical_creator_docs_url(&candidate)?;

        let frag = parsed
            .fragment()
            .filter(|f| !f.is_empty())
            .map(ToString::to_string);
        (parsed.path().to_string(), frag)
    } else {
        let (before_hash, frag) = match trimmed.split_once('#') {
            Some((p, f)) => {
                let f = f.trim();
                (
                    p,
                    if f.is_empty() {
                        None
                    } else {
                        Some(f.to_string())
                    },
                )
            }
            None => (trimmed, None),
        };
        let without_query = before_hash
            .split_once('?')
            .map(|(p, _)| p)
            .unwrap_or(before_hash);
        (without_query.to_string(), frag)
    };

    let mut path = raw_path.trim().trim_start_matches('/');

    // Strip leading `docs/` and `en-us/` prefixes in either order (e.g. `/docs/en-us/...`).
    loop {
        let prev = path;
        if let Some(rest) = strip_prefix_segment_ci(path, "docs") {
            path = rest;
        }
        if let Some(rest) = strip_prefix_segment_ci(path, "en-us") {
            path = rest;
        }
        if path == prev {
            break;
        }
    }

    path = path.trim_matches('/');

    // Strip trailing `.md` (case-insensitive)
    if let Some((stem, ext)) = path.rsplit_once('.')
        && ext.eq_ignore_ascii_case("md")
    {
        path = stem;
    }

    path = path.trim_matches('/');

    // Guard against path traversal segments
    if path.split('/').any(|seg| seg == "..") {
        return Err(AppError::InvalidInput(format!(
            "path traversal ('..') is not allowed in docs path: '{input}'"
        )));
    }

    Ok((path.to_string(), fragment))
}

fn strip_prefix_segment_ci<'a>(path: &'a str, segment: &str) -> Option<&'a str> {
    let trimmed = path.trim_start_matches('/');
    if trimmed.eq_ignore_ascii_case(segment) {
        return Some("");
    }
    let (prefix, rest) = trimmed.split_once('/')?;
    prefix
        .eq_ignore_ascii_case(segment)
        .then(|| rest.trim_start_matches('/'))
}

fn canonical_creator_docs_url(raw: &str) -> AppResult<Url> {
    let (url, source) = validate_allowed_url(raw)?;
    if source == AllowedSource::CreatorDocs {
        Ok(url)
    } else {
        Err(AppError::DisallowedUrl(url.origin().ascii_serialization()))
    }
}

/// Returns the canonical HTML URL for a normalized docs path.
pub fn docs_html_url(normalized_path: &str) -> String {
    if normalized_path.is_empty() {
        CREATOR_DOCS_BASE.to_string()
    } else {
        format!("{CREATOR_DOCS_BASE}/{normalized_path}")
    }
}

/// Returns the direct Markdown URL for a normalized docs path.
/// When `normalized_path` is empty, returns `https://create.roblox.com/docs/llms.txt`.
pub fn docs_md_url(normalized_path: &str) -> String {
    if normalized_path.is_empty() {
        format!("{CREATOR_DOCS_BASE}/llms.txt")
    } else {
        format!("{CREATOR_DOCS_BASE}/{normalized_path}.md")
    }
}

fn canonicalize_content_type(raw: &str) -> AppResult<&'static str> {
    let trimmed = raw.trim();
    SUPPORTED_CONTENT_TYPES
        .iter()
        .copied()
        .find(|ct| ct.eq_ignore_ascii_case(trimmed))
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "unsupported content_type '{trimmed}'; expected one of: {}",
                SUPPORTED_CONTENT_TYPES.join(", ")
            ))
        })
}

fn is_html_content_type(ct: Option<&str>) -> bool {
    ct.map(|v| {
        let lower = v.to_ascii_lowercase();
        lower.contains("text/html") || lower.contains("application/xhtml")
    })
    .unwrap_or(false)
}

fn looks_like_html_document(text: &str) -> bool {
    let prefix = text.trim_start();
    let head: String = prefix.chars().take(64).collect();
    let lower = head.to_ascii_lowercase();
    lower.starts_with("<!doctype html") || lower.starts_with("<html")
}

/// Parameters for `CreatorDocsClient::search`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct CreatorSearchParams {
    pub query: String,
    pub content_type: Option<String>,
    pub sub_type: Option<String>,
    pub limit: Option<usize>,
    pub is_fuzzy_match: Option<bool>,
    pub include_deprecated: Option<bool>,
}

/// A single normalized search result from Roblox Creator Docs search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CreatorSearchHit {
    pub title: String,
    pub summary: String,
    pub url: String,
    pub md_url: Option<String>,
    pub doc_path: Option<String>,
    pub fragment: Option<String>,
    pub content_type: Option<String>,
    pub sub_type: Option<String>,
    pub third_type: Option<String>,
    pub breadcrumb: Option<String>,
    pub tags: Vec<String>,
    pub labels: Vec<String>,
    pub deprecated: bool,
}

/// Output from `CreatorDocsClient::search`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CreatorSearchOutput {
    pub query: String,
    pub source: String,
    pub total_results: usize,
    pub results: Vec<CreatorSearchHit>,
}

/// Parameters for `CreatorDocsClient::get_page`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct DocsPageParams {
    pub path_or_url: String,
    pub section: Option<String>,
    pub offset: Option<usize>,
    pub max_chars: Option<usize>,
    pub force_refresh: Option<bool>,
}

/// Output from `CreatorDocsClient::get_page`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsPageOutput {
    pub path: String,
    pub url: String,
    pub md_url: String,
    pub source_format: String,
    pub frontmatter: BTreeMap<String, Value>,
    pub section_matched: Option<String>,
    pub headings: Vec<MarkdownHeading>,
    pub content: String,
    pub offset: usize,
    pub total_chars: usize,
    pub truncated: bool,
}

/// Official Roblox Creator Docs index kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DocsIndexKind {
    All,
    Engine,
    Cloud,
    Deprecated,
}

impl DocsIndexKind {
    pub fn url(self) -> &'static str {
        match self {
            DocsIndexKind::All => "https://create.roblox.com/docs/llms.txt",
            DocsIndexKind::Engine => "https://create.roblox.com/docs/reference/engine/llms.txt",
            DocsIndexKind::Cloud => "https://create.roblox.com/docs/cloud/llms.txt",
            DocsIndexKind::Deprecated => {
                "https://create.roblox.com/docs/reference/engine/deprecated.md"
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DocsIndexKind::All => "all",
            DocsIndexKind::Engine => "engine",
            DocsIndexKind::Cloud => "cloud",
            DocsIndexKind::Deprecated => "deprecated",
        }
    }
}

/// Parameters for `CreatorDocsClient::list_index`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsIndexParams {
    pub kind: DocsIndexKind,
    pub category: Option<String>,
    pub query: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub force_refresh: Option<bool>,
}

/// A parsed entry from an official Roblox Creator Docs index (`llms.txt` or `deprecated.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DocsIndexEntry {
    pub title: String,
    pub url: String,
    pub doc_path: Option<String>,
    pub category: String,
    pub summary: Option<String>,
}

/// Output from `CreatorDocsClient::list_index`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsIndexOutput {
    pub kind: DocsIndexKind,
    pub source_url: String,
    pub total_entries: usize,
    pub matched_entries: usize,
    pub offset: usize,
    pub limit: usize,
    pub truncated: bool,
    pub categories: Vec<String>,
    pub entries: Vec<DocsIndexEntry>,
}

/// An individual feature entry from the Creator Docs best-practices JSON feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LatestFeature {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub area: String,
    #[serde(default)]
    pub released_at: Option<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub apis: Vec<String>,
    #[serde(default)]
    pub replaces: Vec<String>,
    #[serde(default)]
    pub guidance: Option<String>,
    #[serde(default)]
    pub docs_url: Option<String>,
}

/// Parameters for `CreatorDocsClient::latest_features`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct LatestFeaturesParams {
    pub status: Option<String>,
    pub area: Option<String>,
    pub query: Option<String>,
    pub force_refresh: Option<bool>,
}

/// Output from `CreatorDocsClient::latest_features`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct LatestFeaturesOutput {
    pub schema_version: u32,
    pub updated_at: String,
    pub total_features: usize,
    pub matched_features: usize,
    pub areas: Vec<String>,
    pub statuses: Vec<String>,
    pub features: Vec<LatestFeature>,
}

/// Output from `CreatorDocsClient::get_navigation`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsNavigationOutput {
    pub section_path: String,
    pub build_id: String,
    pub source_url: String,
    pub menu_data: Value,
    pub navigation_content: Value,
    pub breadcrumbs: Value,
}

/// Output from `CreatorDocsClient::get_structured_page`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsStructuredPageOutput {
    pub path: String,
    pub url: String,
    pub build_id: String,
    pub source_url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub page_type: Option<String>,
    pub has_api_reference: bool,
    pub data: Value,
}

/// Output from `CreatorDocsClient::fetch_url`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsFetchUrlOutput {
    pub requested_url: String,
    pub fetched_url: String,
    pub content_type: Option<String>,
    pub source_format: String,
    pub content: String,
    pub offset: usize,
    pub total_chars: usize,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PrimarySearchRequest<'a> {
    query: &'a str,
    locale: &'a str,
    limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_type: Option<Vec<&'a str>>,
    is_fuzzy_match: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrimarySearchResponse {
    #[serde(default)]
    total_results: usize,
    #[serde(default)]
    results: Vec<PrimarySearchItem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrimarySearchItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    displayed_summary: String,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    sub_type: Option<String>,
    #[serde(default)]
    third_type: Option<String>,
    #[serde(default)]
    result_target_reference: String,
    #[serde(default)]
    breadcrumb: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    deprecated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FallbackSearchResponse {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    total_results: usize,
    #[serde(default)]
    results: Vec<FallbackSearchItem>,
}

#[derive(Debug, Deserialize)]
struct FallbackSearchItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    summary: String,
    #[serde(rename = "type", default)]
    content_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLatestFeaturesResponse {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    features: Vec<LatestFeature>,
}

/// Live HTTP client for Roblox Creator Docs (`https://create.roblox.com/docs`).
#[derive(Clone)]
pub struct CreatorDocsClient {
    http: LiveHttpClient,
    build_id: Arc<RwLock<Option<String>>>,
}

impl CreatorDocsClient {
    pub fn new(http: LiveHttpClient) -> Self {
        Self {
            http,
            build_id: Arc::new(RwLock::new(None)),
        }
    }

    /// Searches Roblox Creator Docs via the primary `creator-resources-search-api` POST endpoint,
    /// falling back automatically to `GET /docs/api/search` if the primary endpoint fails.
    pub async fn search(&self, params: CreatorSearchParams) -> AppResult<CreatorSearchOutput> {
        let query = params.query.trim();
        if query.is_empty() {
            return Err(AppError::InvalidInput(
                "search query must not be empty".to_string(),
            ));
        }

        let content_type = match params.content_type.as_deref() {
            Some(ct) if !ct.trim().is_empty() => Some(canonicalize_content_type(ct)?),
            _ => None,
        };
        let sub_type = params
            .sub_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let limit = params
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let is_fuzzy_match = params.is_fuzzy_match.unwrap_or(false);
        let include_deprecated = params.include_deprecated.unwrap_or(true);

        // Over-fetch slightly when applying client-side filtering so we still fill `limit`.
        let upstream_limit = if sub_type.is_some() || !include_deprecated {
            limit.saturating_mul(3).clamp(20, MAX_SEARCH_LIMIT)
        } else {
            limit
        };

        let request_body = PrimarySearchRequest {
            query,
            locale: "en-us",
            limit: upstream_limit,
            content_type: content_type.map(|ct| vec![ct]),
            is_fuzzy_match,
        };

        match self
            .http
            .post_json::<_, PrimarySearchResponse>(CREATOR_SEARCH_API, &request_body)
            .await
        {
            Ok(resp) => {
                let mut hits: Vec<CreatorSearchHit> = resp
                    .results
                    .into_iter()
                    .filter(|item| include_deprecated || !item.deprecated)
                    .filter(|item| match sub_type {
                        Some(wanted) => {
                            item.sub_type
                                .as_deref()
                                .is_some_and(|s| s.eq_ignore_ascii_case(wanted))
                                || item
                                    .third_type
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(wanted))
                        }
                        None => true,
                    })
                    .map(normalize_primary_hit)
                    .collect();

                hits.truncate(limit);

                Ok(CreatorSearchOutput {
                    query: query.to_string(),
                    source: "creator-resources-search-api".to_string(),
                    total_results: resp.total_results,
                    results: hits,
                })
            }
            Err(primary_err) => {
                warn!(
                    error = %primary_err,
                    %query,
                    "primary Creator Docs search failed; falling back to /docs/api/search"
                );
                self.search_fallback(query, content_type, limit).await
            }
        }
    }

    async fn search_fallback(
        &self,
        query: &str,
        content_type: Option<&str>,
        limit: usize,
    ) -> AppResult<CreatorSearchOutput> {
        let fetch_limit = if content_type.is_some() {
            limit.saturating_mul(3).clamp(20, MAX_SEARCH_LIMIT)
        } else {
            limit
        };
        let url = Url::parse_with_params(
            DOCS_SEARCH_FALLBACK_URL,
            &[("q", query), ("limit", &fetch_limit.to_string())],
        )
        .map_err(|e| AppError::InvalidInput(format!("failed to build fallback search URL: {e}")))?;

        let resp: FallbackSearchResponse = self
            .http
            .get_json(url.as_str(), SEARCH_FALLBACK_TTL)
            .await?;

        if let Some(err_msg) = resp.error {
            return Err(AppError::InvalidInput(format!(
                "Creator Docs fallback search returned error: {err_msg}"
            )));
        }

        let mut hits: Vec<CreatorSearchHit> = resp
            .results
            .into_iter()
            .filter(|item| match content_type {
                Some(wanted) => item
                    .content_type
                    .as_deref()
                    .is_some_and(|ct| ct.eq_ignore_ascii_case(wanted)),
                None => true,
            })
            .map(normalize_fallback_hit)
            .collect();

        hits.truncate(limit);

        Ok(CreatorSearchOutput {
            query: query.to_string(),
            source: "docs-api-search".to_string(),
            total_results: resp.total_results,
            results: hits,
        })
    }

    /// Fetches a Roblox Creator Docs page as clean Markdown (preferring the direct `.md` endpoint
    /// with automatic HTML-to-Markdown fallback), extracts frontmatter and heading outline,
    /// optionally slices a requested section, and paginates the output.
    pub async fn get_page(&self, params: DocsPageParams) -> AppResult<DocsPageOutput> {
        let (normalized_path, url_fragment) = normalize_docs_path(&params.path_or_url)?;
        let page_url = docs_html_url(&normalized_path);
        let md_url = docs_md_url(&normalized_path);
        let force_refresh = params.force_refresh.unwrap_or(false);

        let (raw_markdown, source_format) = match self
            .http
            .get_cached(&md_url, DOCS_PAGE_TTL, force_refresh)
            .await
        {
            Ok(resp) => {
                let text = resp.text();
                if is_html_content_type(resp.content_type.as_deref())
                    || looks_like_html_document(&text)
                {
                    debug!(%md_url, "direct .md returned HTML; falling back to HTML page");
                    self.fetch_html_page_as_markdown(&page_url, force_refresh)
                        .await?
                } else {
                    (text, "markdown".to_string())
                }
            }
            Err(AppError::NotFound(_)) => {
                debug!(%md_url, "direct .md returned 404; falling back to HTML page");
                self.fetch_html_page_as_markdown(&page_url, force_refresh)
                    .await?
            }
            Err(primary_err) => {
                warn!(
                    error = %primary_err,
                    %md_url,
                    "direct .md fetch failed; attempting HTML fallback"
                );
                match self
                    .fetch_html_page_as_markdown(&page_url, force_refresh)
                    .await
                {
                    Ok(res) => res,
                    Err(_) => return Err(primary_err),
                }
            }
        };

        let (frontmatter, body) = parse_frontmatter(&raw_markdown);
        let outline = markdown::MarkdownOutline::parse(body);
        let explicit_section = params
            .section
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let selected = explicit_section
            .or(url_fragment.as_deref())
            .and_then(|target| {
                outline
                    .section(target, explicit_section.is_none())
                    .map(|text| (target, text))
            });
        let (section_matched, effective_text) = match selected {
            Some((target, section)) => (Some(target.to_string()), section),
            None => (None, body),
        };

        let offset = params.offset.unwrap_or(0);
        let max_chars = params.max_chars.unwrap_or(DEFAULT_MAX_CHARS);
        let (content, total_chars, truncated) = paginate_text(effective_text, offset, max_chars);
        let headings = outline.into_headings();

        Ok(DocsPageOutput {
            path: normalized_path,
            url: page_url,
            md_url,
            source_format,
            frontmatter,
            section_matched,
            headings,
            content,
            offset,
            total_chars,
            truncated,
        })
    }

    async fn fetch_html_page_as_markdown(
        &self,
        page_url: &str,
        force_refresh: bool,
    ) -> AppResult<(String, String)> {
        let resp = self
            .http
            .get_cached(page_url, DOCS_PAGE_TTL, force_refresh)
            .await?;
        let text = resp.text();
        let md = html_to_clean_markdown(&text);
        Ok((md, "html-fallback".to_string()))
    }

    /// Returns the raw text of an official Creator Docs index (`llms.txt` or `deprecated.md`),
    /// suitable for exposing as an MCP resource.
    pub async fn get_raw_index(
        &self,
        kind: DocsIndexKind,
        force_refresh: bool,
    ) -> AppResult<String> {
        let resp = self
            .http
            .get_cached(kind.url(), DOCS_INDEX_TTL, force_refresh)
            .await?;
        Ok(resp.text())
    }

    /// Parses, filters, and paginates entries from an official Roblox Creator Docs index.
    pub async fn list_index(&self, params: DocsIndexParams) -> AppResult<DocsIndexOutput> {
        let force_refresh = params.force_refresh.unwrap_or(false);
        let raw = self.get_raw_index(params.kind, force_refresh).await?;
        let all_entries = parse_index_entries(&raw, params.kind);

        let mut categories = Vec::new();
        for entry in &all_entries {
            if !entry.category.is_empty() && !categories.contains(&entry.category) {
                categories.push(entry.category.clone());
            }
        }

        let total_entries = all_entries.len();
        let filtered = filter_index_entries(
            &all_entries,
            params.category.as_deref(),
            params.query.as_deref(),
        );
        let matched_entries = filtered.len();

        let offset = params.offset.unwrap_or(0);
        let limit = params
            .limit
            .unwrap_or(DEFAULT_INDEX_LIMIT)
            .clamp(1, MAX_INDEX_LIMIT);

        let entries: Vec<DocsIndexEntry> = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        let truncated = offset.saturating_add(entries.len()) < matched_entries;

        Ok(DocsIndexOutput {
            kind: params.kind,
            source_url: params.kind.url().to_string(),
            total_entries,
            matched_entries,
            offset,
            limit,
            truncated,
            categories,
            entries,
        })
    }

    /// Returns the raw JSON of `https://create.roblox.com/docs/best-practices.json`,
    /// suitable for exposing as an MCP resource.
    pub async fn get_raw_latest_features(&self, force_refresh: bool) -> AppResult<String> {
        let resp = self
            .http
            .get_cached(LATEST_FEATURES_URL, LATEST_FEATURES_TTL, force_refresh)
            .await?;
        Ok(resp.text())
    }

    /// Fetches and optionally filters Roblox's `best-practices.json` feed.
    pub async fn latest_features(
        &self,
        params: LatestFeaturesParams,
    ) -> AppResult<LatestFeaturesOutput> {
        let force_refresh = params.force_refresh.unwrap_or(false);
        let raw = self.get_raw_latest_features(force_refresh).await?;
        let parsed: RawLatestFeaturesResponse = serde_json::from_str(&raw)
            .map_err(|e| AppError::parse(LATEST_FEATURES_URL, e.to_string()))?;

        let mut areas = Vec::new();
        let mut statuses = Vec::new();
        for feature in &parsed.features {
            if !feature.area.is_empty() && !areas.contains(&feature.area) {
                areas.push(feature.area.clone());
            }
            if !feature.status.is_empty() && !statuses.contains(&feature.status) {
                statuses.push(feature.status.clone());
            }
        }

        let total_features = parsed.features.len();
        let features = filter_latest_features(
            parsed.features,
            params.status.as_deref(),
            params.area.as_deref(),
            params.query.as_deref(),
        );
        let matched_features = features.len();

        Ok(LatestFeaturesOutput {
            schema_version: parsed.schema_version,
            updated_at: parsed.updated_at,
            total_features,
            matched_features,
            areas,
            statuses,
            features,
        })
    }

    /// Discovers (and caches) the current Next.js `buildId` from `https://create.roblox.com/docs`.
    pub async fn discover_build_id(&self, force_refresh: bool) -> AppResult<String> {
        if !force_refresh && let Some(cached) = self.build_id.read().await.clone() {
            return Ok(cached);
        }

        let resp = self
            .http
            .get_cached(CREATOR_DOCS_BASE, DOCS_INDEX_TTL, force_refresh)
            .await?;
        let html = resp.text();
        let build_id = extract_next_build_id(&html).ok_or_else(|| {
            AppError::parse(
                CREATOR_DOCS_BASE,
                "could not locate Next.js buildId in /docs HTML",
            )
        })?;

        *self.build_id.write().await = Some(build_id.clone());
        Ok(build_id)
    }

    async fn fetch_next_data(
        &self,
        normalized_path: &str,
        force_refresh: bool,
    ) -> AppResult<(String, String, Value)> {
        let build_id = self.discover_build_id(false).await?;
        let url = next_data_url(&build_id, normalized_path);

        let (used_build_id, used_url, resp) = match self
            .http
            .get_cached(&url, NEXT_DATA_TTL, force_refresh)
            .await
        {
            Ok(resp) => (build_id, url, resp),
            Err(AppError::NotFound(_)) => {
                debug!(%url, "Next.js data returned 404; refreshing buildId and retrying once");
                let fresh_build_id = self.discover_build_id(true).await?;
                let retry_url = next_data_url(&fresh_build_id, normalized_path);
                let retry_resp = self
                    .http
                    .get_cached(&retry_url, NEXT_DATA_TTL, true)
                    .await?;
                (fresh_build_id, retry_url, retry_resp)
            }
            Err(err) => return Err(err),
        };

        let json: Value = serde_json::from_slice(&resp.body)
            .map_err(|e| AppError::parse(&used_url, e.to_string()))?;
        Ok((used_build_id, used_url, json))
    }

    /// Fetches Roblox Creator Docs navigation tree (`pageProps.menuData` and
    /// `pageProps.navigation.navigationContent`) via Next.js `_next/data`.
    pub async fn get_navigation(
        &self,
        section_path: Option<&str>,
        force_refresh: bool,
    ) -> AppResult<DocsNavigationOutput> {
        let resolved_path = match section_path.map(str::trim).filter(|s| !s.is_empty()) {
            None => DEFAULT_NAVIGATION_PATH.to_string(),
            Some(raw) if raw.eq_ignore_ascii_case("engine") => {
                "reference/engine/classes/Part".to_string()
            }
            Some(raw) => {
                let (norm, _) = normalize_docs_path(raw)?;
                if norm.is_empty() {
                    DEFAULT_NAVIGATION_PATH.to_string()
                } else {
                    norm
                }
            }
        };

        let (build_id, source_url, json) =
            self.fetch_next_data(&resolved_path, force_refresh).await?;

        let page_props = json.get("pageProps").ok_or_else(|| {
            AppError::parse(&source_url, "missing pageProps in Next.js JSON payload")
        })?;

        let menu_data = page_props.get("menuData").cloned().unwrap_or(Value::Null);
        let navigation_content = page_props
            .get("navigation")
            .and_then(|n| n.get("navigationContent"))
            .cloned()
            .unwrap_or(Value::Null);
        let breadcrumbs = page_props
            .get("breadcrumbs")
            .cloned()
            .unwrap_or(Value::Null);

        Ok(DocsNavigationOutput {
            section_path: resolved_path,
            build_id,
            source_url,
            menu_data,
            navigation_content,
            breadcrumbs,
        })
    }

    /// Fetches the structured Next.js `pageProps.data` payload for a docs page (including
    /// `apiReference` for Engine API pages such as `reference/engine/classes/Humanoid`).
    pub async fn get_structured_page(
        &self,
        path_or_url: &str,
        force_refresh: bool,
    ) -> AppResult<DocsStructuredPageOutput> {
        let (normalized_path, _) = normalize_docs_path(path_or_url)?;
        let (build_id, source_url, json) = self
            .fetch_next_data(&normalized_path, force_refresh)
            .await?;

        let data = json
            .get("pageProps")
            .and_then(|p| p.get("data"))
            .cloned()
            .ok_or_else(|| {
                AppError::parse(
                    &source_url,
                    "missing pageProps.data in Next.js JSON payload",
                )
            })?;

        let title = data
            .get("title")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let description = data
            .get("description")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let page_type = data
            .get("type")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let has_api_reference = data.get("apiReference").is_some_and(|v| !v.is_null());

        Ok(DocsStructuredPageOutput {
            url: docs_html_url(&normalized_path),
            path: normalized_path,
            build_id,
            source_url,
            title,
            description,
            page_type,
            has_api_reference,
            data,
        })
    }

    /// Fetches an arbitrary validated `https://create.roblox.com/docs*` URL.
    ///
    /// When `raw_html` is `false` and the path does not end with `.json`, `.xml`, `.txt`, or `.md`,
    /// tries the corresponding `.md` URL first and falls back to HTML-to-Markdown conversion.
    /// Otherwise returns the raw response text, paginated.
    pub async fn fetch_url(
        &self,
        url: &Url,
        raw_html: bool,
        offset: usize,
        max_chars: usize,
        force_refresh: bool,
    ) -> AppResult<DocsFetchUrlOutput> {
        let normalized_url = canonical_creator_docs_url(url.as_str())?;
        let requested_url = normalized_url.to_string();

        let path_lower = normalized_url.path().to_ascii_lowercase();
        let is_raw_ext = path_lower.ends_with(".json")
            || path_lower.ends_with(".xml")
            || path_lower.ends_with(".txt")
            || path_lower.ends_with(".md");

        let (fetched_url, content_type, source_format, full_text) = if raw_html || is_raw_ext {
            let resp = self
                .http
                .get_cached(&requested_url, DOCS_PAGE_TTL, force_refresh)
                .await?;
            let fmt = if raw_html { "raw-html" } else { "raw" };
            (
                resp.url.clone(),
                resp.content_type.clone(),
                fmt.to_string(),
                resp.text(),
            )
        } else {
            let (norm_path, _) = normalize_docs_path(&requested_url)?;
            let md_url = docs_md_url(&norm_path);

            match self
                .http
                .get_cached(&md_url, DOCS_PAGE_TTL, force_refresh)
                .await
            {
                Ok(resp)
                    if !is_html_content_type(resp.content_type.as_deref())
                        && !looks_like_html_document(&resp.text()) =>
                {
                    (
                        resp.url.clone(),
                        resp.content_type.clone(),
                        "markdown".to_string(),
                        resp.text(),
                    )
                }
                _ => {
                    let resp = self
                        .http
                        .get_cached(&requested_url, DOCS_PAGE_TTL, force_refresh)
                        .await?;
                    let text = resp.text();
                    if is_html_content_type(resp.content_type.as_deref())
                        || looks_like_html_document(&text)
                    {
                        (
                            resp.url.clone(),
                            resp.content_type.clone(),
                            "html-to-markdown".to_string(),
                            html_to_clean_markdown(&text),
                        )
                    } else {
                        (
                            resp.url.clone(),
                            resp.content_type.clone(),
                            "raw".to_string(),
                            text,
                        )
                    }
                }
            }
        };

        let effective_max = if max_chars == 0 {
            DEFAULT_MAX_CHARS
        } else {
            max_chars
        };
        let (content, total_chars, truncated) = paginate_text(&full_text, offset, effective_max);

        Ok(DocsFetchUrlOutput {
            requested_url,
            fetched_url,
            content_type,
            source_format,
            content,
            offset,
            total_chars,
            truncated,
        })
    }
}

fn next_data_url(build_id: &str, normalized_path: &str) -> String {
    if normalized_path.is_empty() {
        format!("{CREATOR_DOCS_BASE}/_next/data/{build_id}/en-us.json")
    } else {
        format!("{CREATOR_DOCS_BASE}/_next/data/{build_id}/en-us/{normalized_path}.json")
    }
}

fn extract_next_build_id(html: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#""buildId"\s*:\s*"([^"]+)""#).expect("valid regex"));
    re.captures(html)
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str().to_string())
}

fn normalize_primary_hit(item: PrimarySearchItem) -> CreatorSearchHit {
    let target = item.result_target_reference.trim();
    let (url, md_url, doc_path, fragment) = if target.starts_with('/') {
        let (norm_path, frag) = normalize_docs_path(target).unwrap_or_else(|_| {
            let (p, f) = match target.split_once('#') {
                Some((p, f)) => (p, Some(f.to_string())),
                None => (target, None),
            };
            (p.trim_start_matches('/').to_string(), f)
        });
        let base_url = docs_html_url(&norm_path);
        let full_url = match &frag {
            Some(f) => format!("{base_url}#{f}"),
            None => base_url,
        };
        let md = Some(docs_md_url(&norm_path));
        (full_url, md, Some(norm_path), frag)
    } else if let Ok((norm_path, frag)) = normalize_docs_path(target)
        && target.contains("create.roblox.com/docs")
    {
        let base_url = docs_html_url(&norm_path);
        let full_url = match &frag {
            Some(f) => format!("{base_url}#{f}"),
            None => base_url,
        };
        let md = Some(docs_md_url(&norm_path));
        (full_url, md, Some(norm_path), frag)
    } else {
        let frag = target
            .split_once('#')
            .map(|(_, f)| f.trim())
            .filter(|f| !f.is_empty())
            .map(ToString::to_string);
        (target.to_string(), None, None, frag)
    };

    CreatorSearchHit {
        title: item.title.trim().to_string(),
        summary: item.displayed_summary.trim().to_string(),
        url,
        md_url,
        doc_path,
        fragment,
        content_type: item.content_type.filter(|s| !s.is_empty()),
        sub_type: item.sub_type.filter(|s| !s.is_empty()),
        third_type: item.third_type.filter(|s| !s.is_empty()),
        breadcrumb: item.breadcrumb.filter(|s| !s.is_empty()),
        tags: item.tags,
        labels: item.labels,
        deprecated: item.deprecated,
    }
}

fn normalize_fallback_hit(item: FallbackSearchItem) -> CreatorSearchHit {
    let raw_url = item.url.trim();
    let (url, md_url, doc_path, fragment) = if raw_url.contains("create.roblox.com/docs") {
        match normalize_docs_path(raw_url) {
            Ok((norm_path, frag)) => {
                let base_url = docs_html_url(&norm_path);
                let full_url = match &frag {
                    Some(f) => format!("{base_url}#{f}"),
                    None => base_url,
                };
                let md = Some(docs_md_url(&norm_path));
                (full_url, md, Some(norm_path), frag)
            }
            Err(_) => (raw_url.to_string(), None, None, None),
        }
    } else {
        let frag = raw_url
            .split_once('#')
            .map(|(_, f)| f.trim())
            .filter(|f| !f.is_empty())
            .map(ToString::to_string);
        (raw_url.to_string(), None, None, frag)
    };

    CreatorSearchHit {
        title: item.title.trim().to_string(),
        summary: item.summary.trim().to_string(),
        url,
        md_url,
        doc_path,
        fragment,
        content_type: item.content_type.filter(|s| !s.is_empty()),
        sub_type: None,
        third_type: None,
        breadcrumb: None,
        tags: Vec::new(),
        labels: Vec::new(),
        deprecated: false,
    }
}

fn index_link_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*[-*]\s+\[([^\]]+)\]\(([^)]+)\)(?:\s*[:—–-]\s*(.*))?$")
            .expect("valid index link regex")
    })
}

/// Parses an official Roblox Creator Docs index (`llms.txt` or `deprecated.md`) into entries.
pub fn parse_index_entries(raw: &str, kind: DocsIndexKind) -> Vec<DocsIndexEntry> {
    let mut entries = Vec::new();
    let mut h2_category = String::new();
    let mut h3_category = String::new();
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();

        // Track fenced code blocks
        if in_fence {
            let count = trimmed.chars().take_while(|&c| c == fence_char).count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                in_fence = false;
            }
            continue;
        }
        if let Some(ch @ ('`' | '~')) = trimmed.chars().next() {
            let count = trimmed.chars().take_while(|&c| c == ch).count();
            if count >= 3 {
                in_fence = true;
                fence_char = ch;
                fence_len = count;
                continue;
            }
        }

        // Track ## and ### category headings
        if let Some(rest) = trimmed.strip_prefix("### ") {
            h3_category = rest.trim().to_string();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("## ") {
            h2_category = rest.trim().to_string();
            h3_category.clear();
            continue;
        }

        let current_category = match (h2_category.is_empty(), h3_category.is_empty()) {
            (false, false) => format!("{h2_category} > {h3_category}"),
            (false, true) => h2_category.clone(),
            (true, false) => h3_category.clone(),
            (true, true) => String::new(),
        };

        // Parse markdown link list items: `- [Title](URL): summary`
        if let Some(caps) = index_link_regex().captures(line) {
            let title = caps[1].trim().to_string();
            let raw_target = caps[2].trim();
            let summary = caps
                .get(3)
                .map(|m| m.as_str().trim().to_string())
                .filter(|s| !s.is_empty());

            let full_url = resolve_index_url(raw_target);
            let doc_path = if full_url.contains("create.roblox.com/docs") {
                normalize_docs_path(&full_url).ok().map(|(p, _)| p)
            } else {
                None
            };

            entries.push(DocsIndexEntry {
                title,
                url: full_url,
                doc_path,
                category: current_category,
                summary,
            });
            continue;
        }

        // Parse Markdown table rows for `deprecated.md`
        if kind == DocsIndexKind::Deprecated
            && trimmed.starts_with('|')
            && trimmed.ends_with('|')
            && let Some(entry) = parse_deprecated_table_row(trimmed, &current_category)
        {
            entries.push(entry);
        }
    }

    entries
}

fn resolve_index_url(raw_target: &str) -> String {
    if raw_target.starts_with("http://") || raw_target.starts_with("https://") {
        raw_target.to_string()
    } else if raw_target.starts_with('/') {
        format!("{CREATOR_DOCS_ORIGIN}{raw_target}")
    } else {
        format!("{CREATOR_DOCS_BASE}/{raw_target}")
    }
}

fn parse_deprecated_table_row(line: &str, category: &str) -> Option<DocsIndexEntry> {
    let cols: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
    if cols.len() < 4 {
        return None;
    }

    // Skip header and separator rows
    if cols[0].eq_ignore_ascii_case("Class/Type")
        || cols
            .iter()
            .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '))
    {
        return None;
    }

    let class_or_type = cols[0].trim_matches('`').trim();
    let member = cols[1].trim_matches('`').trim();
    let replacement = cols[2].trim();
    let note = cols[3].trim();

    if class_or_type.is_empty() || member.is_empty() {
        return None;
    }

    let is_enum = category.to_ascii_lowercase().contains("enum");
    let doc_path = if is_enum {
        format!("reference/engine/enums/{class_or_type}")
    } else {
        format!("reference/engine/classes/{class_or_type}")
    };

    let url = format!("{CREATOR_DOCS_BASE}/{doc_path}#{member}");
    let title = format!("{class_or_type}.{member}");

    let clean_replacement = replacement.trim_matches('*').trim();
    let has_replacement = !clean_replacement.is_empty()
        && !clean_replacement.eq_ignore_ascii_case("(none)")
        && !clean_replacement.eq_ignore_ascii_case("(see note)");

    let summary = match (has_replacement, !note.is_empty()) {
        (true, true) => Some(format!("Replacement: {replacement}. {note}")),
        (true, false) => Some(format!("Replacement: {replacement}")),
        (false, true) => Some(note.to_string()),
        (false, false) => None,
    };

    Some(DocsIndexEntry {
        title,
        url,
        doc_path: Some(doc_path),
        category: category.to_string(),
        summary,
    })
}

fn filter_index_entries<'a>(
    entries: &'a [DocsIndexEntry],
    category: Option<&str>,
    query: Option<&str>,
) -> Vec<&'a DocsIndexEntry> {
    let cat_lower = category
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let tokens: Vec<String> = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| q.split_whitespace().map(str::to_ascii_lowercase).collect())
        .unwrap_or_default();

    entries
        .iter()
        .filter(|entry| {
            if let Some(ref cat) = cat_lower
                && !entry.category.to_ascii_lowercase().contains(cat)
            {
                return false;
            }
            if !tokens.is_empty() {
                let title_l = entry.title.to_ascii_lowercase();
                let path_l = entry
                    .doc_path
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let summary_l = entry
                    .summary
                    .as_deref()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let cat_l = entry.category.to_ascii_lowercase();

                if !tokens.iter().all(|tok| {
                    title_l.contains(tok)
                        || path_l.contains(tok)
                        || summary_l.contains(tok)
                        || cat_l.contains(tok)
                }) {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn filter_latest_features(
    features: Vec<LatestFeature>,
    status: Option<&str>,
    area: Option<&str>,
    query: Option<&str>,
) -> Vec<LatestFeature> {
    let status_filter = status
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let area_filter = area
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let tokens: Vec<String> = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|q| q.split_whitespace().map(str::to_ascii_lowercase).collect())
        .unwrap_or_default();

    features
        .into_iter()
        .filter(|f| {
            if let Some(ref wanted_status) = status_filter
                && f.status.to_ascii_lowercase() != *wanted_status
            {
                return false;
            }
            if let Some(ref wanted_area) = area_filter
                && !f.area.to_ascii_lowercase().contains(wanted_area)
            {
                return false;
            }
            if !tokens.is_empty() {
                let haystack = format!(
                    "{} {} {} {} {} {} {}",
                    f.id,
                    f.name,
                    f.area,
                    f.summary,
                    f.guidance.as_deref().unwrap_or_default(),
                    f.apis.join(" "),
                    f.replaces.join(" ")
                )
                .to_ascii_lowercase();
                if !tokens.iter().all(|tok| haystack.contains(tok)) {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_relative_paths_and_urls() {
        assert_eq!(
            normalize_docs_path("scripting/events/remote").unwrap(),
            ("scripting/events/remote".to_string(), None)
        );
        assert_eq!(
            normalize_docs_path("/docs/reference/engine/classes/Part").unwrap(),
            ("reference/engine/classes/Part".to_string(), None)
        );
        assert_eq!(
            normalize_docs_path("en-us/cloud/").unwrap(),
            ("cloud".to_string(), None)
        );
        assert_eq!(
            normalize_docs_path("reference/engine/classes/Humanoid.md#TakeDamage").unwrap(),
            (
                "reference/engine/classes/Humanoid".to_string(),
                Some("TakeDamage".to_string())
            )
        );
        assert_eq!(
            normalize_docs_path(
                "https://create.roblox.com/docs/reference/engine/datatypes/Vector3#one"
            )
            .unwrap(),
            (
                "reference/engine/datatypes/Vector3".to_string(),
                Some("one".to_string())
            )
        );
        assert_eq!(
            normalize_docs_path("https://create.roblox.com/docs/en-us/ai/build.md").unwrap(),
            ("ai/build".to_string(), None)
        );
        assert_eq!(
            normalize_docs_path("https://create.roblox.com/docs/").unwrap(),
            (String::new(), None)
        );
        assert_eq!(docs_md_url(""), "https://create.roblox.com/docs/llms.txt");
        assert_eq!(
            docs_md_url("scripting/events/remote"),
            "https://create.roblox.com/docs/scripting/events/remote.md"
        );
    }

    #[test]
    fn normalizes_multilingual_doc_paths() {
        for path in ["hướng-dẫn", "đồ", "日本語", "docs/đồ.MD"] {
            let expected = path.trim_start_matches("docs/").trim_end_matches(".MD");
            assert_eq!(
                normalize_docs_path(path).unwrap(),
                (expected.to_string(), None)
            );
        }
    }

    #[tokio::test]
    async fn get_page_selects_and_paginates_the_requested_outline_entry_offline() {
        let body =
            "# Guide\n## Usage\nFirst.\n~~~\n## Usage\n~~~\n## Usage\nMột lần.\n## usage-1\nThird.";
        let markdown = format!("---\ntitle: Guide\n---\n{body}");
        let http = LiveHttpClient::new().unwrap();
        http.seed_text(&docs_md_url("test/guide"), "text/markdown", &markdown)
            .await;
        let client = CreatorDocsClient::new(http);
        let params = DocsPageParams {
            path_or_url: "/docs/test/guide#usage-1".to_owned(),
            ..Default::default()
        };
        let page = client
            .get_page(DocsPageParams {
                offset: Some("## Usage\n".chars().count()),
                max_chars: Some(3),
                ..params.clone()
            })
            .await
            .unwrap();
        assert_eq!(page.source_format, "markdown");
        assert_eq!(page.frontmatter["title"], "Guide");
        assert_eq!(page.headings.len(), 4); // Not the pseudo-heading in the fenced example.
        assert_eq!(page.section_matched.as_deref(), Some("usage-1"));
        assert_eq!(page.content, "Một");
        assert_eq!(page.total_chars, "## Usage\nMột lần.".chars().count());
        assert!(page.truncated);

        // An explicit, unhashed title still takes precedence over the URL fragment.
        let explicit = client
            .get_page(DocsPageParams {
                section: Some("usage-1".to_owned()),
                ..params.clone()
            })
            .await
            .unwrap();
        assert_eq!(explicit.content, "## usage-1\nThird.");

        let missing = client
            .get_page(DocsPageParams {
                section: Some("Unknown".to_owned()),
                ..params
            })
            .await
            .unwrap();
        assert_eq!(missing.section_matched, None);
        assert_eq!(missing.content, body);
    }

    #[test]
    fn rejects_external_domains_and_traversal() {
        assert!(matches!(
            normalize_docs_path("https://example.com/docs/foo"),
            Err(AppError::DisallowedUrl(_))
        ));
        assert!(matches!(
            normalize_docs_path("https://create.roblox.com/dashboard"),
            Err(AppError::DisallowedUrl(_))
        ));
        assert!(matches!(
            normalize_docs_path("../secret"),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn normalizes_primary_search_hits_with_md_urls() {
        let internal = PrimarySearchItem {
            title: "TweenService:Create".to_string(),
            displayed_summary: "Creates a new Tween.".to_string(),
            content_type: Some("LuaApi".to_string()),
            sub_type: Some("Class".to_string()),
            third_type: Some("Method".to_string()),
            result_target_reference: "/reference/engine/classes/TweenService#Create".to_string(),
            breadcrumb: Some(String::new()),
            tags: vec!["Service".to_string()],
            labels: vec!["Engine API".to_string()],
            deprecated: false,
        };
        let hit = normalize_primary_hit(internal);
        assert_eq!(
            hit.url,
            "https://create.roblox.com/docs/reference/engine/classes/TweenService#Create"
        );
        assert_eq!(
            hit.md_url.as_deref(),
            Some("https://create.roblox.com/docs/reference/engine/classes/TweenService.md")
        );
        assert_eq!(
            hit.doc_path.as_deref(),
            Some("reference/engine/classes/TweenService")
        );
        assert_eq!(hit.fragment.as_deref(), Some("Create"));
        assert_eq!(hit.breadcrumb, None);

        let external = PrimarySearchItem {
            title: "DevForum Post".to_string(),
            displayed_summary: "Guide".to_string(),
            content_type: Some("DevForum".to_string()),
            sub_type: None,
            third_type: None,
            result_target_reference: "https://devforum.roblox.com/t/example/12345".to_string(),
            breadcrumb: None,
            tags: vec![],
            labels: vec![],
            deprecated: false,
        };
        let ext_hit = normalize_primary_hit(external);
        assert_eq!(ext_hit.url, "https://devforum.roblox.com/t/example/12345");
        assert_eq!(ext_hit.md_url, None);
        assert_eq!(ext_hit.doc_path, None);
    }

    #[test]
    fn parses_llms_txt_and_deprecated_table_entries() {
        let llms = "\
# Roblox Engine API Reference

## Classes

### Physics
- [AlignOrientation](/docs/reference/engine/classes/AlignOrientation.md): Constraint which applies torque.
- [LinearVelocity](/docs/reference/engine/classes/LinearVelocity.md)

```markdown
- [Ignored](/docs/ignored.md)
```
";
        let entries = parse_index_entries(llms, DocsIndexKind::Engine);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title, "AlignOrientation");
        assert_eq!(
            entries[0].url,
            "https://create.roblox.com/docs/reference/engine/classes/AlignOrientation.md"
        );
        assert_eq!(
            entries[0].doc_path.as_deref(),
            Some("reference/engine/classes/AlignOrientation")
        );
        assert_eq!(entries[0].category, "Classes > Physics");
        assert_eq!(
            entries[0].summary.as_deref(),
            Some("Constraint which applies torque.")
        );
        assert_eq!(entries[1].summary, None);

        let deprecated = "\
# Deprecated Roblox Engine APIs

## Deprecated Properties (2)

| Class/Type | Member | Replacement | Note |
|------------|--------|-------------|------|
| Attachment | `Rotation` | `Orientation` | Use Orientation instead. |
| BasePart | `Velocity` | `AssemblyLinearVelocity` | Deprecated. |

## Deprecated Enum Items (1)

| Class/Type | Member | Replacement | Note |
|------------|--------|-------------|------|
| MeshType | `Prism` | *(none)* | Deprecated enum item. |
";
        let dep_entries = parse_index_entries(deprecated, DocsIndexKind::Deprecated);
        assert_eq!(dep_entries.len(), 3);
        assert_eq!(dep_entries[0].title, "Attachment.Rotation");
        assert_eq!(
            dep_entries[0].doc_path.as_deref(),
            Some("reference/engine/classes/Attachment")
        );
        assert!(
            dep_entries[0]
                .summary
                .as_deref()
                .unwrap()
                .contains("Replacement: `Orientation`")
        );
        assert_eq!(
            dep_entries[2].doc_path.as_deref(),
            Some("reference/engine/enums/MeshType")
        );
        assert_eq!(
            dep_entries[2].summary.as_deref(),
            Some("Deprecated enum item.")
        );

        let filtered = filter_index_entries(&dep_entries, Some("properties"), Some("velocity"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "BasePart.Velocity");
    }

    #[tokio::test]
    async fn reads_and_filters_the_best_practices_feed() {
        let source = "https://create.roblox.com/docs/best-practices.json";
        assert_eq!(LATEST_FEATURES_URL, source, "use the Creator Docs feed");
        let raw = r#"{
            "schemaVersion": 1,
            "updatedAt": "2026-11-23",
            "extraTopField": true,
            "features": [
                {
                    "id": "orthographic-camera",
                    "name": "Orthographic camera",
                    "status": "beta",
                    "area": "camera",
                    "releasedAt": "2026-10-30",
                    "summary": "Removes perspective",
                    "apis": ["Camera.ProjectionType"],
                    "replaces": ["FieldOfView of 1"],
                    "guidance": "Enable beta feature",
                    "docsUrl": "https://create.roblox.com/docs/reference/engine/classes/Camera.md",
                    "announcementUrl": "https://devforum.roblox.com/"
                },
                {
                    "id": "textchatservice",
                    "name": "TextChatService",
                    "status": "stable",
                    "area": "chat",
                    "summary": "Modern chat",
                    "apis": ["TextChatService"]
                }
            ]
        }"#;
        let http = LiveHttpClient::new().unwrap();
        http.seed_text(source, "application/json", raw).await;
        let docs = CreatorDocsClient::new(http);

        // The resource keeps the original JSON, including unknown fields and casing.
        assert_eq!(docs.get_raw_latest_features(false).await.unwrap(), raw);

        let all = docs
            .latest_features(LatestFeaturesParams::default())
            .await
            .unwrap();
        assert_eq!(all.schema_version, 1);
        assert_eq!(all.updated_at, "2026-11-23");
        assert_eq!(all.total_features, 2);
        assert_eq!(all.matched_features, 2);

        let only_beta = docs
            .latest_features(LatestFeaturesParams {
                status: Some(" BETA ".into()),
                area: Some("CAM".into()),
                query: Some("ProjectionType Enable".into()),
                ..LatestFeaturesParams::default()
            })
            .await
            .unwrap();
        assert_eq!(only_beta.total_features, 2);
        assert_eq!(only_beta.matched_features, 1);
        assert_eq!(only_beta.areas, ["camera", "chat"]);
        assert_eq!(only_beta.statuses, ["beta", "stable"]);
        let [feature] = only_beta.features.as_slice() else {
            panic!("expected exactly one matched feature");
        };
        assert_eq!(feature.id, "orthographic-camera");

        let wire = serde_json::to_value(only_beta).unwrap();
        assert_eq!(wire["schema_version"], 1);
        assert_eq!(wire["features"][0]["releasedAt"], "2026-10-30");
        assert!(wire["features"][0].get("announcementUrl").is_none());

        for params in [
            LatestFeaturesParams {
                status: Some("bet".into()),
                ..LatestFeaturesParams::default()
            },
            LatestFeaturesParams {
                area: Some("networking".into()),
                ..LatestFeaturesParams::default()
            },
            LatestFeaturesParams {
                query: Some("ProjectionType absent-token".into()),
                ..LatestFeaturesParams::default()
            },
        ] {
            let no_match = docs.latest_features(params).await.unwrap();
            assert_eq!(no_match.total_features, 2);
            assert_eq!(no_match.matched_features, 0);
            assert!(no_match.features.is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_feature_feed_is_a_parse_error_not_an_empty_result() {
        let http = LiveHttpClient::new().unwrap();
        http.seed_text(LATEST_FEATURES_URL, "text/html", "<html>Not JSON</html>")
            .await;
        let docs = CreatorDocsClient::new(http);
        let error = docs
            .latest_features(LatestFeaturesParams::default())
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            AppError::Parse { context, .. } if context == LATEST_FEATURES_URL
        ));
    }

    #[test]
    fn extracts_nextjs_build_id() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{},"page":"/","buildId":"OaeZT_UFviUF2AGWJ0sSf","isFallback":false}</script>"#;
        assert_eq!(
            extract_next_build_id(html).as_deref(),
            Some("OaeZT_UFviUF2AGWJ0sSf")
        );
        assert_eq!(extract_next_build_id("<html>no build id</html>"), None);
    }

    #[test]
    fn serializes_primary_search_request_content_type_as_array() {
        let with_ct = PrimarySearchRequest {
            query: "TweenService",
            locale: "en-us",
            limit: 10,
            content_type: Some(vec!["LuaApi"]),
            is_fuzzy_match: false,
        };
        let v = serde_json::to_value(&with_ct).unwrap();
        assert_eq!(v["contentType"], serde_json::json!(["LuaApi"]));
        assert_eq!(v["isFuzzyMatch"], serde_json::json!(false));

        let without_ct = PrimarySearchRequest {
            query: "TweenService",
            locale: "en-us",
            limit: 10,
            content_type: None,
            is_fuzzy_match: true,
        };
        let v2 = serde_json::to_value(&without_ct).unwrap();
        assert!(v2.get("contentType").is_none());
    }
}
