pub mod binary;
pub mod html;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tracing::debug;
use url::Url;

use crate::error::{AppError, AppResult};
use crate::http::{AllowedSource, LiveHttpClient, REF_BASE, paginate_text, validate_allowed_url};
use crate::refdb::binary::ParsedRefDb;
use crate::refdb::types::{
    RefCallbackInfo, RefClassHtmlDocs, RefClassInfo, RefDbStats, RefEntityKind, RefEnumHtmlDocs,
    RefEnumInfo, RefEnumItemInfo, RefEventInfo, RefFunctionInfo, RefParameter, RefPropertyInfo,
    RefSearchHit, RefTypeInfo, RefTypeRef, RefUpdateEntry, sanitize_ref_entity_name,
};

const SEARCH_DB_TTL: Duration = Duration::from_secs(600);
const HTML_TTL: Duration = Duration::from_secs(600);
const UPDATES_TTL: Duration = Duration::from_secs(300);
const DEFAULT_SEARCH_LIMIT: usize = 30;
const MAX_SEARCH_LIMIT: usize = 200;
const DEFAULT_USAGE_LIMIT: usize = 50;
const DEFAULT_UPDATES_LIMIT: usize = 10;
const MAX_UPDATES_LIMIT: usize = 200;
const DEFAULT_FETCH_MAX_CHARS: usize = 20_000;

struct CachedParsedDb {
    db: Arc<ParsedRefDb>,
    body: Arc<Vec<u8>>,
    etag: Option<String>,
    #[allow(dead_code)]
    fetched_at: Instant,
}

/// Live client and in-memory query engine for `https://robloxapi.github.io/ref/`.
#[derive(Clone)]
pub struct RefClient {
    http: LiveHttpClient,
    parsed: Arc<RwLock<Option<CachedParsedDb>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefSearchQuery {
    pub query: Option<String>,
    pub kinds: Option<Vec<RefEntityKind>>,
    pub class_name: Option<String>,
    pub enum_name: Option<String>,
    pub tags: Option<Vec<String>>,
    pub exclude_tags: Option<Vec<String>>,
    pub security: Option<String>,
    pub thread_safety: Option<String>,
    pub value_type: Option<String>,
    #[serde(default)]
    pub include_removed: bool,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_search_limit() -> usize {
    DEFAULT_SEARCH_LIMIT
}

impl Default for RefSearchQuery {
    fn default() -> Self {
        Self {
            query: None,
            kinds: None,
            class_name: None,
            enum_name: None,
            tags: None,
            exclude_tags: None,
            security: None,
            thread_safety: None,
            value_type: None,
            include_removed: false,
            offset: 0,
            limit: DEFAULT_SEARCH_LIMIT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefSearchOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub total_matches: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub hits: Vec<RefSearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InheritedMembersGroup {
    pub class_name: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub properties: Vec<RefPropertyInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub functions: Vec<RefFunctionInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub events: Vec<RefEventInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub callbacks: Vec<RefCallbackInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefClassDetail {
    pub class: RefClassInfo,
    pub properties: Vec<RefPropertyInfo>,
    pub functions: Vec<RefFunctionInfo>,
    pub events: Vec<RefEventInfo>,
    pub callbacks: Vec<RefCallbackInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub inherited: Vec<InheritedMembersGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html_docs: Option<RefClassHtmlDocs>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEnumItemDetail {
    #[serde(flatten)]
    pub item: RefEnumItemInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEnumDetail {
    pub r#enum: RefEnumInfo,
    pub items: Vec<RefEnumItemDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html_docs: Option<RefEnumHtmlDocs>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefTypeUsageHit {
    pub kind: RefEntityKind,
    pub class_name: String,
    pub member_name: String,
    pub role: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefTypeUsageOutput {
    pub type_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_info: Option<RefTypeInfo>,
    pub total_matches: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub usages: Vec<RefTypeUsageHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefHierarchyNode {
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub member_count: u16,
    pub subclass_count: usize,
    pub ref_url: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub children: Vec<RefHierarchyNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefHierarchyOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class_name: Option<String>,
    pub max_depth: usize,
    pub services_only: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub ancestors: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub siblings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub services: Vec<RefClassInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tree: Vec<RefHierarchyNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefUpdatesOutput {
    pub source_url: String,
    pub total_updates_matched: usize,
    pub updates: Vec<RefUpdateEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefArbitraryPage {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub format: String,
    pub content: String,
    pub offset: usize,
    pub total_chars: usize,
    pub truncated: bool,
}

impl RefClient {
    pub fn new(http: LiveHttpClient) -> Self {
        Self {
            http,
            parsed: Arc::new(RwLock::new(None)),
        }
    }

    /// Fetches and caches the parsed `/ref/search.db` binary index.
    /// Re-parses only when the underlying HTTP response bytes actually change.
    pub async fn get_db(&self, force_refresh: bool) -> AppResult<Arc<ParsedRefDb>> {
        let url = format!("{REF_BASE}/search.db");
        let resp = self
            .http
            .get_cached(&url, SEARCH_DB_TTL, force_refresh)
            .await?;

        {
            let guard = self.parsed.read().await;
            if let Some(ref cached) = *guard
                && Arc::ptr_eq(&cached.body, &resp.body)
                && cached.etag == resp.etag
            {
                return Ok(Arc::clone(&cached.db));
            }
        }

        debug!(
            bytes = resp.body.len(),
            etag = ?resp.etag,
            "parsing live /ref/search.db binary"
        );
        let db = Arc::new(ParsedRefDb::parse(&resp.body)?);

        let mut guard = self.parsed.write().await;
        *guard = Some(CachedParsedDb {
            db: Arc::clone(&db),
            body: Arc::clone(&resp.body),
            etag: resp.etag,
            fetched_at: Instant::now(),
        });

        Ok(db)
    }

    pub async fn stats(&self, force_refresh: bool) -> AppResult<RefDbStats> {
        let db = self.get_db(force_refresh).await?;
        Ok(db.stats())
    }

    pub async fn search(&self, req: RefSearchQuery) -> AppResult<RefSearchOutput> {
        let db = self.get_db(false).await?;
        Ok(search_db(&db, req))
    }

    pub async fn get_class(
        &self,
        name: &str,
        include_inherited: bool,
        member_filter: Option<&str>,
        include_docs: bool,
        include_history: bool,
        include_removed: bool,
    ) -> AppResult<RefClassDetail> {
        let db = self.get_db(false).await?;
        let class_idx = resolve_class_index(&db, name)
            .ok_or_else(|| AppError::NotFound(format!("Roblox class '{name}' not found")))?;
        let class = db.classes[class_idx].clone();

        let filter_lower = member_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let (properties, functions, events, callbacks) =
            collect_class_members(&db, &class.name, filter_lower.as_deref(), include_removed);

        let mut inherited = Vec::new();
        if include_inherited {
            for ancestor in &class.superclasses {
                let (a_props, a_funcs, a_events, a_cbs) =
                    collect_class_members(&db, ancestor, filter_lower.as_deref(), include_removed);
                if !a_props.is_empty()
                    || !a_funcs.is_empty()
                    || !a_events.is_empty()
                    || !a_cbs.is_empty()
                {
                    inherited.push(InheritedMembersGroup {
                        class_name: ancestor.clone(),
                        properties: a_props,
                        functions: a_funcs,
                        events: a_events,
                        callbacks: a_cbs,
                    });
                }
            }
        }

        let html_docs = if include_docs || include_history {
            let page_url = format!(
                "{REF_BASE}/class/{}.html",
                sanitize_ref_entity_name(&class.name)
            );
            match self.http.get_text(&page_url, HTML_TTL).await {
                Ok(raw_html) => Some(html::parse_class_html(
                    &raw_html,
                    member_filter,
                    include_docs,
                    include_history,
                )),
                Err(AppError::NotFound(_)) => {
                    debug!(%page_url, "class HTML page not found; omitting html_docs");
                    None
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };

        Ok(RefClassDetail {
            class,
            properties,
            functions,
            events,
            callbacks,
            inherited,
            html_docs,
        })
    }

    pub async fn get_enum(
        &self,
        name: &str,
        include_docs: bool,
        include_history: bool,
        include_removed: bool,
    ) -> AppResult<RefEnumDetail> {
        let db = self.get_db(false).await?;
        let cleaned = strip_enum_prefix(name.trim());
        let key = cleaned.to_ascii_lowercase();
        let &enum_idx = db
            .enum_index
            .get(&key)
            .ok_or_else(|| AppError::NotFound(format!("Roblox enum '{name}' not found")))?;
        let enum_info = db.enums[enum_idx].clone();

        let html_docs = if include_docs || include_history {
            let page_url = format!(
                "{REF_BASE}/enum/{}.html",
                sanitize_ref_entity_name(&enum_info.name)
            );
            match self.http.get_text(&page_url, HTML_TTL).await {
                Ok(raw_html) => Some(html::parse_enum_html(
                    &raw_html,
                    include_docs,
                    include_history,
                )),
                Err(AppError::NotFound(_)) => {
                    debug!(%page_url, "enum HTML page not found; omitting html_docs");
                    None
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };

        let desc_map_lower: HashMap<String, String> = html_docs
            .as_ref()
            .filter(|_| include_docs)
            .map(|d| {
                d.item_descriptions
                    .iter()
                    .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let mut raw_items: Vec<RefEnumItemInfo> = db
            .items_by_enum
            .get(&enum_info.name.to_ascii_lowercase())
            .map(|indices| {
                indices
                    .iter()
                    .map(|&idx| &db.enum_items[idx])
                    .filter(|it| include_removed || !it.removed)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        raw_items.sort_by(|a, b| a.value.cmp(&b.value).then_with(|| a.name.cmp(&b.name)));

        let items = raw_items
            .into_iter()
            .map(|item| {
                let description = if include_docs {
                    desc_map_lower.get(&item.name.to_ascii_lowercase()).cloned()
                } else {
                    None
                };
                RefEnumItemDetail { item, description }
            })
            .collect();

        Ok(RefEnumDetail {
            r#enum: enum_info,
            items,
            html_docs,
        })
    }

    pub async fn get_type_usage(
        &self,
        type_name: &str,
        kinds: Option<Vec<RefEntityKind>>,
        include_removed: bool,
        offset: usize,
        limit: usize,
    ) -> AppResult<RefTypeUsageOutput> {
        let db = self.get_db(false).await?;
        Ok(find_type_usage(
            &db,
            type_name,
            kinds,
            include_removed,
            offset,
            limit,
        ))
    }

    pub async fn get_hierarchy(
        &self,
        class_name: Option<&str>,
        max_depth: usize,
        services_only: bool,
        include_removed: bool,
    ) -> AppResult<RefHierarchyOutput> {
        let db = self.get_db(false).await?;
        build_hierarchy(&db, class_name, max_depth, services_only, include_removed)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_updates(
        &self,
        year: Option<u16>,
        version: Option<&str>,
        entity: Option<&str>,
        action: Option<&str>,
        include_diffs: bool,
        limit: usize,
        max_changes_per_update: usize,
    ) -> AppResult<RefUpdatesOutput> {
        let (source_url, mut entries) = if let Some(y) = year {
            if !(2011..=2026).contains(&y) {
                return Err(AppError::InvalidInput(format!(
                    "update year must be between 2011 and 2026 (got {y})"
                )));
            }
            let url = format!("{REF_BASE}/updates/{y}.html");
            let raw = self.http.get_text(&url, UPDATES_TTL).await?;
            (url, html::parse_updates_html(&raw))
        } else if include_diffs {
            let url = format!("{REF_BASE}/updates/index.html");
            let raw = self.http.get_text(&url, UPDATES_TTL).await?;
            (url, html::parse_updates_html(&raw))
        } else {
            let url = format!("{REF_BASE}/updates/index.xml");
            let raw = self.http.get_text(&url, UPDATES_TTL).await?;
            (url, html::parse_updates_rss(&raw)?)
        };

        let version_lower = version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let entity_lower = entity
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let action_lower = action
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let has_change_filter = entity_lower.is_some() || action_lower.is_some();

        entries.retain_mut(|entry| {
            if let Some(ref vq) = version_lower
                && !entry.version.to_ascii_lowercase().contains(vq.as_str())
            {
                return false;
            }

            if has_change_filter {
                entry.changes.retain(|ch| {
                    if let Some(ref aq) = action_lower
                        && !ch.action.to_ascii_lowercase().starts_with(aq.as_str())
                    {
                        return false;
                    }
                    if let Some(ref eq) = entity_lower {
                        let in_text = ch.text.to_ascii_lowercase().contains(eq.as_str());
                        let in_entity = ch
                            .entity
                            .as_deref()
                            .is_some_and(|e| e.to_ascii_lowercase().contains(eq.as_str()));
                        let in_link = ch
                            .link
                            .as_deref()
                            .is_some_and(|l| l.to_ascii_lowercase().contains(eq.as_str()));
                        if !(in_text || in_entity || in_link) {
                            return false;
                        }
                    }
                    true
                });
                entry.total_changes = entry.changes.len();
                if entry.changes.is_empty() {
                    return false;
                }
            }

            if entry.changes.len() > max_changes_per_update {
                entry.changes.truncate(max_changes_per_update);
            }
            true
        });

        let total_updates_matched = entries.len();
        let eff_limit = if limit == 0 {
            DEFAULT_UPDATES_LIMIT
        } else {
            limit.min(MAX_UPDATES_LIMIT)
        };
        entries.truncate(eff_limit);

        Ok(RefUpdatesOutput {
            source_url,
            total_updates_matched,
            updates: entries,
        })
    }

    pub async fn fetch_url(
        &self,
        url: &Url,
        raw_html: bool,
        offset: usize,
        max_chars: usize,
    ) -> AppResult<RefArbitraryPage> {
        self.fetch_url_with_refresh(url, raw_html, offset, max_chars, false)
            .await
    }

    /// As `fetch_url`, optionally bypassing freshness checks for either a page or the index.
    pub async fn fetch_url_with_refresh(
        &self,
        url: &Url,
        raw_html: bool,
        offset: usize,
        max_chars: usize,
        force_refresh: bool,
    ) -> AppResult<RefArbitraryPage> {
        let (validated, source) = validate_allowed_url(url.as_str())?;
        if source != AllowedSource::RobloxApiRef {
            return Err(AppError::DisallowedUrl(url.to_string()));
        }

        let eff_max = if max_chars == 0 {
            DEFAULT_FETCH_MAX_CHARS
        } else {
            max_chars
        };

        if validated.path() == "/ref/search.db" {
            let stats = self.stats(force_refresh).await?;
            let json = serde_json::to_string_pretty(&stats)
                .map_err(|e| AppError::Internal(format!("failed to serialize stats: {e}")))?;
            let (content, total_chars, truncated) = paginate_text(&json, offset, eff_max);
            return Ok(RefArbitraryPage {
                url: validated.to_string(),
                content_type: Some("application/json".to_owned()),
                format: "json".to_owned(),
                content,
                offset,
                total_chars,
                truncated,
            });
        }

        let resp = self
            .http
            .get_cached(validated.as_str(), HTML_TTL, force_refresh)
            .await?;

        let raw_text = resp.text();
        let path_lower = validated.path().to_ascii_lowercase();
        let ct_lower = resp
            .content_type
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();

        let is_plain_or_structured = path_lower.ends_with(".xml")
            || path_lower.ends_with(".json")
            || path_lower.ends_with(".txt")
            || ct_lower.contains("xml")
            || ct_lower.contains("json")
            || ct_lower.contains("text/plain");

        let (format, full_content) = if is_plain_or_structured {
            let fmt = if path_lower.ends_with(".json") || ct_lower.contains("json") {
                "json"
            } else if path_lower.ends_with(".xml") || ct_lower.contains("xml") {
                "xml"
            } else {
                "text"
            };
            (fmt.to_owned(), raw_text)
        } else if raw_html {
            ("html".to_owned(), raw_text)
        } else {
            (
                "markdown".to_owned(),
                html::convert_ref_html_to_markdown(&raw_text),
            )
        };

        let (content, total_chars, truncated) = paginate_text(&full_content, offset, eff_max);

        Ok(RefArbitraryPage {
            url: resp.url,
            content_type: resp.content_type,
            format,
            content,
            offset,
            total_chars,
            truncated,
        })
    }
}

fn strip_enum_prefix(name: &str) -> &str {
    match name.split_once('.') {
        Some((prefix, rest)) if prefix.eq_ignore_ascii_case("enum") => rest,
        _ => name,
    }
}

fn resolve_class_index(db: &ParsedRefDb, name: &str) -> Option<usize> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(&idx) = db.class_index.get(&lower) {
        return Some(idx);
    }
    if lower == "root" || lower == "<<<root>>>" {
        return db
            .class_index
            .get("<<<root>>>")
            .or_else(|| db.class_index.get("root"))
            .copied();
    }
    None
}

fn matches_member_filter(name: &str, filter_lower: Option<&str>) -> bool {
    match filter_lower {
        None => true,
        Some(flt) => name.to_ascii_lowercase().contains(flt),
    }
}

fn collect_class_members(
    db: &ParsedRefDb,
    class_name: &str,
    filter_lower: Option<&str>,
    include_removed: bool,
) -> (
    Vec<RefPropertyInfo>,
    Vec<RefFunctionInfo>,
    Vec<RefEventInfo>,
    Vec<RefCallbackInfo>,
) {
    let key = class_name.to_ascii_lowercase();

    let properties = db
        .props_by_class
        .get(&key)
        .map(|idxs| {
            idxs.iter()
                .map(|&i| &db.properties[i])
                .filter(|p| {
                    (include_removed || !p.removed) && matches_member_filter(&p.name, filter_lower)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let functions = db
        .funcs_by_class
        .get(&key)
        .map(|idxs| {
            idxs.iter()
                .map(|&i| &db.functions[i])
                .filter(|f| {
                    (include_removed || !f.removed) && matches_member_filter(&f.name, filter_lower)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let events = db
        .events_by_class
        .get(&key)
        .map(|idxs| {
            idxs.iter()
                .map(|&i| &db.events[i])
                .filter(|e| {
                    (include_removed || !e.removed) && matches_member_filter(&e.name, filter_lower)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let callbacks = db
        .callbacks_by_class
        .get(&key)
        .map(|idxs| {
            idxs.iter()
                .map(|&i| &db.callbacks[i])
                .filter(|c| {
                    (include_removed || !c.removed) && matches_member_filter(&c.name, filter_lower)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    (properties, functions, events, callbacks)
}

fn format_type_ref(t: &RefTypeRef) -> String {
    if t.optional {
        format!("{}?", t.name)
    } else {
        t.name.clone()
    }
}

fn format_params(params: &[RefParameter]) -> String {
    params
        .iter()
        .map(|p| {
            let mut s = format!("{}: {}", p.name, format_type_ref(&p.value_type));
            if let Some(ref def) = p.default {
                s.push_str(" = ");
                s.push_str(def);
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_returns(returns: &[RefTypeRef]) -> String {
    match returns.len() {
        0 => "void".to_owned(),
        1 => format_type_ref(&returns[0]),
        _ => format!(
            "({})",
            returns
                .iter()
                .map(format_type_ref)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

enum ParsedQuery {
    Empty,
    EnumName(String),
    Qualified {
        owner: String,
        member: String,
        enum_item: bool,
    },
    General {
        full: String,
        tokens: Vec<String>,
    },
}

fn parse_search_query(raw: Option<&str>) -> ParsedQuery {
    let Some(q) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return ParsedQuery::Empty;
    };
    let lower = q.to_ascii_lowercase();

    if !lower.contains(char::is_whitespace) {
        let enum_path = lower.strip_prefix("enum.");
        let path = enum_path.unwrap_or(&lower);
        if let Some((owner, member)) = path.split_once(['.', ':']) {
            if !owner.is_empty() && !member.is_empty() {
                return ParsedQuery::Qualified {
                    owner: owner.to_owned(),
                    member: member.to_owned(),
                    enum_item: enum_path.is_some(),
                };
            }
        } else if enum_path.is_some() && !path.is_empty() {
            return ParsedQuery::EnumName(path.to_owned());
        }
    }

    let tokens = lower
        .split(|c: char| c.is_whitespace() || c == '.' || c == ':')
        .filter(|t| !t.is_empty())
        .map(ToString::to_string)
        .collect();
    ParsedQuery::General {
        full: lower,
        tokens,
    }
}

#[allow(clippy::too_many_arguments)]
fn score_candidate(
    pq: &ParsedQuery,
    kind: RefEntityKind,
    primary: &str,
    secondary: Option<&str>,
    full_name: &str,
    summary: Option<&str>,
    tags: &[String],
    removed: bool,
) -> Option<i32> {
    let base_score = match pq {
        ParsedQuery::Empty => 0,
        ParsedQuery::EnumName(name) => {
            let candidate = primary.to_ascii_lowercase();
            if candidate == *name {
                1025
            } else if candidate.starts_with(name) {
                725
            } else if candidate.contains(name) {
                485
            } else {
                return None;
            }
        }
        ParsedQuery::Qualified { owner, member, .. } => {
            let sec = secondary?;
            let p_low = primary.to_ascii_lowercase();
            let s_low = sec.to_ascii_lowercase();

            let owner_score = if p_low == *owner {
                500
            } else if p_low.starts_with(owner.as_str()) {
                300
            } else if p_low.contains(owner.as_str()) {
                150
            } else {
                return None;
            };

            let member_score = if s_low == *member {
                500
            } else if s_low.starts_with(member.as_str()) {
                320
            } else if s_low.contains(member.as_str()) {
                180
            } else {
                return None;
            };

            owner_score + member_score
        }
        ParsedQuery::General { full, tokens } => {
            let name_low = secondary.unwrap_or(primary).to_ascii_lowercase();
            let full_low = full_name.to_ascii_lowercase();
            let top_level_boost = match kind {
                RefEntityKind::Class | RefEntityKind::Enum | RefEntityKind::Type => 25,
                _ => 0,
            };

            if full_low == *full {
                1000 + top_level_boost
            } else if name_low == *full {
                900 + top_level_boost
            } else if name_low.starts_with(full.as_str()) {
                700 + top_level_boost
            } else if full_low.starts_with(full.as_str()) {
                620 + top_level_boost
            } else if name_low.contains(full.as_str()) {
                460 + top_level_boost
            } else if full_low.contains(full.as_str()) {
                380 + top_level_boost
            } else if tokens.len() > 1 {
                let sum_low = summary.unwrap_or_default().to_ascii_lowercase();
                let mut token_score = 0i32;
                for tok in tokens {
                    if name_low == *tok {
                        token_score += 180;
                    } else if full_low.contains(tok.as_str()) {
                        token_score += 110;
                    } else if sum_low.contains(tok.as_str())
                        || tags
                            .iter()
                            .any(|t| t.to_ascii_lowercase().contains(tok.as_str()))
                    {
                        token_score += 50;
                    } else {
                        return None;
                    }
                }
                token_score
            } else {
                return None;
            }
        }
    };

    let mut score = base_score;
    if removed {
        score -= 50;
    }
    if tags.iter().any(|t| t.eq_ignore_ascii_case("Deprecated")) {
        score -= 10;
    }
    Some(score)
}

fn matches_tags(entity_tags: &[String], req_tags: &[String], exclude_tags: &[String]) -> bool {
    for req in req_tags {
        if !entity_tags.iter().any(|t| t.eq_ignore_ascii_case(req)) {
            return false;
        }
    }
    for ex in exclude_tags {
        if entity_tags.iter().any(|t| t.eq_ignore_ascii_case(ex)) {
            return false;
        }
    }
    true
}

fn matches_opt_filter(actual: Option<&str>, filter: Option<&str>) -> bool {
    let Some(flt) = filter else {
        return true;
    };
    if flt.eq_ignore_ascii_case("none") {
        return actual.is_none();
    }
    actual.is_some_and(|v| v.eq_ignore_ascii_case(flt))
}

fn matches_security_pair(
    read_sec: Option<&str>,
    write_sec: Option<&str>,
    filter: Option<&str>,
) -> bool {
    let Some(flt) = filter else {
        return true;
    };
    if flt.eq_ignore_ascii_case("none") {
        return read_sec.is_none() && write_sec.is_none();
    }
    read_sec.is_some_and(|v| v.eq_ignore_ascii_case(flt))
        || write_sec.is_some_and(|v| v.eq_ignore_ascii_case(flt))
}

fn format_prop_security(read_sec: Option<&str>, write_sec: Option<&str>) -> Option<String> {
    match (read_sec, write_sec) {
        (None, None) => None,
        (Some(r), Some(w)) if r == w => Some(r.to_owned()),
        (Some(r), Some(w)) => Some(format!("Read: {r}, Write: {w}")),
        (Some(r), None) => Some(format!("Read: {r}")),
        (None, Some(w)) => Some(format!("Write: {w}")),
    }
}

pub(crate) fn search_db(db: &ParsedRefDb, req: RefSearchQuery) -> RefSearchOutput {
    let eff_limit = if req.limit == 0 {
        DEFAULT_SEARCH_LIMIT
    } else {
        req.limit.min(MAX_SEARCH_LIMIT)
    };

    let pq = parse_search_query(req.query.as_deref());
    let kind_filter: Option<HashSet<RefEntityKind>> = req
        .kinds
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.iter().copied().collect());
    let allows_kind = |k: RefEntityKind| {
        let query_allows = match &pq {
            ParsedQuery::EnumName(_) => k == RefEntityKind::Enum,
            ParsedQuery::Qualified {
                enum_item: true, ..
            } => k == RefEntityKind::EnumItem,
            _ => true,
        };
        query_allows && kind_filter.as_ref().is_none_or(|set| set.contains(&k))
    };

    let class_filter = req
        .class_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let enum_filter = req
        .enum_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(strip_enum_prefix);
    let req_tags: Vec<String> = req
        .tags
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let exclude_tags: Vec<String> = req
        .exclude_tags
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let sec_filter = req
        .security
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let safe_filter = req
        .thread_safety
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let vtype_filter = req
        .value_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(strip_enum_prefix);

    let mut hits = Vec::new();

    // Classes
    if allows_kind(RefEntityKind::Class)
        && enum_filter.is_none()
        && sec_filter.is_none()
        && safe_filter.is_none()
        && vtype_filter.is_none()
    {
        for c in &db.classes {
            if !req.include_removed && c.removed {
                continue;
            }
            if let Some(cf) = class_filter
                && !c.name.eq_ignore_ascii_case(cf)
            {
                continue;
            }
            if !matches_tags(&c.tags, &req_tags, &exclude_tags) {
                continue;
            }
            let summary = match c.superclasses.first() {
                Some(parent) => format!("Inherits {parent}; {} members", c.member_count),
                None => format!("Root class; {} members", c.member_count),
            };
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Class,
                &c.name,
                None,
                &c.name,
                Some(&summary),
                &c.tags,
                c.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Class,
                    primary: c.name.clone(),
                    secondary: None,
                    full_name: c.name.clone(),
                    removed: c.removed,
                    tags: c.tags.clone(),
                    summary: Some(summary),
                    security: None,
                    thread_safety: None,
                    ref_url: c.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Properties
    if allows_kind(RefEntityKind::Property) && enum_filter.is_none() {
        for p in &db.properties {
            if !req.include_removed && p.removed {
                continue;
            }
            if let Some(cf) = class_filter
                && !p.class_name.eq_ignore_ascii_case(cf)
            {
                continue;
            }
            if !matches_tags(&p.tags, &req_tags, &exclude_tags) {
                continue;
            }
            if !matches_security_pair(
                p.read_security.as_deref(),
                p.write_security.as_deref(),
                sec_filter,
            ) {
                continue;
            }
            if !matches_opt_filter(p.thread_safety.as_deref(), safe_filter) {
                continue;
            }
            if let Some(vt) = vtype_filter
                && !p.value_type.name.eq_ignore_ascii_case(vt)
            {
                continue;
            }
            let full_name = format!("{}.{}", p.class_name, p.name);
            let summary = match &p.default {
                Some(def) => format!("{} (default: {def})", p.value_type.name),
                None => p.value_type.name.clone(),
            };
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Property,
                &p.class_name,
                Some(&p.name),
                &full_name,
                Some(&summary),
                &p.tags,
                p.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Property,
                    primary: p.class_name.clone(),
                    secondary: Some(p.name.clone()),
                    full_name,
                    removed: p.removed,
                    tags: p.tags.clone(),
                    summary: Some(summary),
                    security: format_prop_security(
                        p.read_security.as_deref(),
                        p.write_security.as_deref(),
                    ),
                    thread_safety: p.thread_safety.clone(),
                    ref_url: p.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Functions
    if allows_kind(RefEntityKind::Function) && enum_filter.is_none() {
        for f in &db.functions {
            if !req.include_removed && f.removed {
                continue;
            }
            if let Some(cf) = class_filter
                && !f.class_name.eq_ignore_ascii_case(cf)
            {
                continue;
            }
            if !matches_tags(&f.tags, &req_tags, &exclude_tags) {
                continue;
            }
            if !matches_opt_filter(f.security.as_deref(), sec_filter) {
                continue;
            }
            if !matches_opt_filter(f.thread_safety.as_deref(), safe_filter) {
                continue;
            }
            if let Some(vt) = vtype_filter {
                let in_params = f
                    .parameters
                    .iter()
                    .any(|p| p.value_type.name.eq_ignore_ascii_case(vt));
                let in_rets = f.returns.iter().any(|r| r.name.eq_ignore_ascii_case(vt));
                if !(in_params || in_rets) {
                    continue;
                }
            }
            let full_name = format!("{}:{}", f.class_name, f.name);
            let summary = format!(
                "({}) -> {}",
                format_params(&f.parameters),
                format_returns(&f.returns)
            );
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Function,
                &f.class_name,
                Some(&f.name),
                &full_name,
                Some(&summary),
                &f.tags,
                f.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Function,
                    primary: f.class_name.clone(),
                    secondary: Some(f.name.clone()),
                    full_name,
                    removed: f.removed,
                    tags: f.tags.clone(),
                    summary: Some(summary),
                    security: f.security.clone(),
                    thread_safety: f.thread_safety.clone(),
                    ref_url: f.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Events
    if allows_kind(RefEntityKind::Event) && enum_filter.is_none() {
        for e in &db.events {
            if !req.include_removed && e.removed {
                continue;
            }
            if let Some(cf) = class_filter
                && !e.class_name.eq_ignore_ascii_case(cf)
            {
                continue;
            }
            if !matches_tags(&e.tags, &req_tags, &exclude_tags) {
                continue;
            }
            if !matches_opt_filter(e.security.as_deref(), sec_filter) {
                continue;
            }
            if !matches_opt_filter(e.thread_safety.as_deref(), safe_filter) {
                continue;
            }
            if let Some(vt) = vtype_filter
                && !e
                    .parameters
                    .iter()
                    .any(|p| p.value_type.name.eq_ignore_ascii_case(vt))
            {
                continue;
            }
            let full_name = format!("{}.{}", e.class_name, e.name);
            let summary = format!("({})", format_params(&e.parameters));
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Event,
                &e.class_name,
                Some(&e.name),
                &full_name,
                Some(&summary),
                &e.tags,
                e.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Event,
                    primary: e.class_name.clone(),
                    secondary: Some(e.name.clone()),
                    full_name,
                    removed: e.removed,
                    tags: e.tags.clone(),
                    summary: Some(summary),
                    security: e.security.clone(),
                    thread_safety: e.thread_safety.clone(),
                    ref_url: e.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Callbacks
    if allows_kind(RefEntityKind::Callback) && enum_filter.is_none() {
        for c in &db.callbacks {
            if !req.include_removed && c.removed {
                continue;
            }
            if let Some(cf) = class_filter
                && !c.class_name.eq_ignore_ascii_case(cf)
            {
                continue;
            }
            if !matches_tags(&c.tags, &req_tags, &exclude_tags) {
                continue;
            }
            if !matches_opt_filter(c.security.as_deref(), sec_filter) {
                continue;
            }
            if !matches_opt_filter(c.thread_safety.as_deref(), safe_filter) {
                continue;
            }
            if let Some(vt) = vtype_filter {
                let in_params = c
                    .parameters
                    .iter()
                    .any(|p| p.value_type.name.eq_ignore_ascii_case(vt));
                let in_rets = c.returns.iter().any(|r| r.name.eq_ignore_ascii_case(vt));
                if !(in_params || in_rets) {
                    continue;
                }
            }
            let full_name = format!("{}.{}", c.class_name, c.name);
            let summary = format!(
                "({}) -> {}",
                format_params(&c.parameters),
                format_returns(&c.returns)
            );
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Callback,
                &c.class_name,
                Some(&c.name),
                &full_name,
                Some(&summary),
                &c.tags,
                c.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Callback,
                    primary: c.class_name.clone(),
                    secondary: Some(c.name.clone()),
                    full_name,
                    removed: c.removed,
                    tags: c.tags.clone(),
                    summary: Some(summary),
                    security: c.security.clone(),
                    thread_safety: c.thread_safety.clone(),
                    ref_url: c.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Enums
    if allows_kind(RefEntityKind::Enum)
        && class_filter.is_none()
        && sec_filter.is_none()
        && safe_filter.is_none()
        && vtype_filter.is_none()
    {
        for e in &db.enums {
            if !req.include_removed && e.removed {
                continue;
            }
            if let Some(ef) = enum_filter
                && !e.name.eq_ignore_ascii_case(ef)
            {
                continue;
            }
            if !matches_tags(&e.tags, &req_tags, &exclude_tags) {
                continue;
            }
            let full_name = format!("Enum.{}", e.name);
            let summary = format!("{} items", e.item_count);
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Enum,
                &e.name,
                None,
                &full_name,
                Some(&summary),
                &e.tags,
                e.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Enum,
                    primary: e.name.clone(),
                    secondary: None,
                    full_name,
                    removed: e.removed,
                    tags: e.tags.clone(),
                    summary: Some(summary),
                    security: None,
                    thread_safety: None,
                    ref_url: e.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // EnumItems
    if allows_kind(RefEntityKind::EnumItem)
        && class_filter.is_none()
        && sec_filter.is_none()
        && safe_filter.is_none()
        && vtype_filter.is_none()
    {
        for item in &db.enum_items {
            if !req.include_removed && item.removed {
                continue;
            }
            if let Some(ef) = enum_filter
                && !item.enum_name.eq_ignore_ascii_case(ef)
            {
                continue;
            }
            if !matches_tags(&item.tags, &req_tags, &exclude_tags) {
                continue;
            }
            let full_name = format!("Enum.{}.{}", item.enum_name, item.name);
            let summary = if item.legacy_names.is_empty() {
                format!("Value = {}", item.value)
            } else {
                format!(
                    "Value = {} (legacy: {})",
                    item.value,
                    item.legacy_names.join(", ")
                )
            };
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::EnumItem,
                &item.enum_name,
                Some(&item.name),
                &full_name,
                Some(&summary),
                &item.tags,
                item.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::EnumItem,
                    primary: item.enum_name.clone(),
                    secondary: Some(item.name.clone()),
                    full_name,
                    removed: item.removed,
                    tags: item.tags.clone(),
                    summary: Some(summary),
                    security: None,
                    thread_safety: None,
                    ref_url: item.ref_url.clone(),
                    score,
                });
            }
        }
    }

    // Types
    if allows_kind(RefEntityKind::Type)
        && class_filter.is_none()
        && enum_filter.is_none()
        && sec_filter.is_none()
        && safe_filter.is_none()
    {
        for t in &db.types {
            if !req.include_removed && t.removed {
                continue;
            }
            if let Some(vt) = vtype_filter
                && !t.name.eq_ignore_ascii_case(vt)
            {
                continue;
            }
            if !matches_tags(&t.tags, &req_tags, &exclude_tags) {
                continue;
            }
            if let Some(score) = score_candidate(
                &pq,
                RefEntityKind::Type,
                &t.name,
                None,
                &t.name,
                t.category.as_deref(),
                &t.tags,
                t.removed,
            ) {
                hits.push(RefSearchHit {
                    kind: RefEntityKind::Type,
                    primary: t.name.clone(),
                    secondary: None,
                    full_name: t.name.clone(),
                    removed: t.removed,
                    tags: t.tags.clone(),
                    summary: t.category.clone(),
                    security: None,
                    thread_safety: None,
                    ref_url: t.ref_url.clone(),
                    score,
                });
            }
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.full_name.cmp(&b.full_name))
            .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
    });

    let total_matches = hits.len();
    let offset = req.offset.min(total_matches);
    let end = offset.saturating_add(eff_limit).min(total_matches);
    let has_more = end < total_matches;
    let page = hits.drain(offset..end).collect();

    RefSearchOutput {
        query: req.query,
        total_matches,
        offset,
        limit: eff_limit,
        has_more,
        hits: page,
    }
}

pub(crate) fn find_type_usage(
    db: &ParsedRefDb,
    type_name: &str,
    kinds: Option<Vec<RefEntityKind>>,
    include_removed: bool,
    offset: usize,
    limit: usize,
) -> RefTypeUsageOutput {
    let cleaned = strip_enum_prefix(type_name.trim());
    let target_lower = cleaned.to_ascii_lowercase();
    let eff_limit = if limit == 0 {
        DEFAULT_USAGE_LIMIT
    } else {
        limit.min(MAX_SEARCH_LIMIT)
    };

    let kind_filter: Option<HashSet<RefEntityKind>> = kinds
        .filter(|v| !v.is_empty())
        .map(|v| v.into_iter().collect());
    let allows_kind = |k: RefEntityKind| kind_filter.as_ref().is_none_or(|set| set.contains(&k));

    let type_info = db
        .type_index
        .get(&target_lower)
        .map(|&idx| db.types[idx].clone());

    let mut usages = Vec::new();

    if allows_kind(RefEntityKind::Property) {
        for p in &db.properties {
            if (!include_removed && p.removed) || !p.value_type.name.eq_ignore_ascii_case(cleaned) {
                continue;
            }
            usages.push(RefTypeUsageHit {
                kind: RefEntityKind::Property,
                class_name: p.class_name.clone(),
                member_name: p.name.clone(),
                role: "property_type".to_owned(),
                removed: p.removed,
                tags: p.tags.clone(),
                ref_url: p.ref_url.clone(),
            });
        }
    }

    if allows_kind(RefEntityKind::Function) {
        for f in &db.functions {
            if !include_removed && f.removed {
                continue;
            }
            for param in &f.parameters {
                if param.value_type.name.eq_ignore_ascii_case(cleaned) {
                    usages.push(RefTypeUsageHit {
                        kind: RefEntityKind::Function,
                        class_name: f.class_name.clone(),
                        member_name: f.name.clone(),
                        role: format!("parameter:{}", param.name),
                        removed: f.removed,
                        tags: f.tags.clone(),
                        ref_url: f.ref_url.clone(),
                    });
                }
            }
            for (idx, ret) in f.returns.iter().enumerate() {
                if ret.name.eq_ignore_ascii_case(cleaned) {
                    let role = if f.returns.len() == 1 {
                        "return".to_owned()
                    } else {
                        format!("return[{idx}]")
                    };
                    usages.push(RefTypeUsageHit {
                        kind: RefEntityKind::Function,
                        class_name: f.class_name.clone(),
                        member_name: f.name.clone(),
                        role,
                        removed: f.removed,
                        tags: f.tags.clone(),
                        ref_url: f.ref_url.clone(),
                    });
                }
            }
        }
    }

    if allows_kind(RefEntityKind::Event) {
        for e in &db.events {
            if !include_removed && e.removed {
                continue;
            }
            for param in &e.parameters {
                if param.value_type.name.eq_ignore_ascii_case(cleaned) {
                    usages.push(RefTypeUsageHit {
                        kind: RefEntityKind::Event,
                        class_name: e.class_name.clone(),
                        member_name: e.name.clone(),
                        role: format!("parameter:{}", param.name),
                        removed: e.removed,
                        tags: e.tags.clone(),
                        ref_url: e.ref_url.clone(),
                    });
                }
            }
        }
    }

    if allows_kind(RefEntityKind::Callback) {
        for c in &db.callbacks {
            if !include_removed && c.removed {
                continue;
            }
            for param in &c.parameters {
                if param.value_type.name.eq_ignore_ascii_case(cleaned) {
                    usages.push(RefTypeUsageHit {
                        kind: RefEntityKind::Callback,
                        class_name: c.class_name.clone(),
                        member_name: c.name.clone(),
                        role: format!("parameter:{}", param.name),
                        removed: c.removed,
                        tags: c.tags.clone(),
                        ref_url: c.ref_url.clone(),
                    });
                }
            }
            for (idx, ret) in c.returns.iter().enumerate() {
                if ret.name.eq_ignore_ascii_case(cleaned) {
                    let role = if c.returns.len() == 1 {
                        "return".to_owned()
                    } else {
                        format!("return[{idx}]")
                    };
                    usages.push(RefTypeUsageHit {
                        kind: RefEntityKind::Callback,
                        class_name: c.class_name.clone(),
                        member_name: c.name.clone(),
                        role,
                        removed: c.removed,
                        tags: c.tags.clone(),
                        ref_url: c.ref_url.clone(),
                    });
                }
            }
        }
    }

    usages.sort_by(|a, b| {
        a.class_name
            .cmp(&b.class_name)
            .then_with(|| a.member_name.cmp(&b.member_name))
            .then_with(|| a.role.cmp(&b.role))
    });

    let total_matches = usages.len();
    let offset = offset.min(total_matches);
    let end = offset.saturating_add(eff_limit).min(total_matches);
    let has_more = end < total_matches;

    RefTypeUsageOutput {
        type_name: cleaned.to_owned(),
        type_info,
        total_matches,
        offset,
        limit: eff_limit,
        has_more,
        usages: usages.drain(offset..end).collect(),
    }
}

fn build_hierarchy_node(
    db: &ParsedRefDb,
    class: &RefClassInfo,
    depth: usize,
    max_depth: usize,
    include_removed: bool,
    visited: &mut HashSet<String>,
) -> RefHierarchyNode {
    let key = class.name.to_ascii_lowercase();
    visited.insert(key.clone());

    let mut visible_children: Vec<&RefClassInfo> = class
        .subclasses
        .iter()
        .filter_map(|sub_name| {
            db.class_index
                .get(&sub_name.to_ascii_lowercase())
                .map(|&idx| &db.classes[idx])
        })
        .filter(|sub| include_removed || !sub.removed)
        .collect();
    visible_children.sort_by(|a, b| a.name.cmp(&b.name));

    let subclass_count = visible_children.len();
    let mut children = Vec::new();
    if depth < max_depth {
        for sub in visible_children {
            if !visited.contains(&sub.name.to_ascii_lowercase()) {
                children.push(build_hierarchy_node(
                    db,
                    sub,
                    depth + 1,
                    max_depth,
                    include_removed,
                    visited,
                ));
            }
        }
    }

    visited.remove(&key);

    RefHierarchyNode {
        name: class.name.clone(),
        removed: class.removed,
        tags: class.tags.clone(),
        member_count: class.member_count,
        subclass_count,
        ref_url: class.ref_url.clone(),
        children,
    }
}

pub(crate) fn build_hierarchy(
    db: &ParsedRefDb,
    class_name: Option<&str>,
    max_depth: usize,
    services_only: bool,
    include_removed: bool,
) -> AppResult<RefHierarchyOutput> {
    let clamped_depth = max_depth.clamp(1, 10);

    if services_only {
        let mut services: Vec<RefClassInfo> = db
            .classes
            .iter()
            .filter(|c| {
                (include_removed || !c.removed)
                    && c.tags.iter().any(|t| t.eq_ignore_ascii_case("Service"))
            })
            .cloned()
            .collect();
        services.sort_by(|a, b| a.name.cmp(&b.name));

        return Ok(RefHierarchyOutput {
            class_name: class_name.map(ToString::to_string),
            max_depth: clamped_depth,
            services_only: true,
            ancestors: Vec::new(),
            siblings: Vec::new(),
            services,
            tree: Vec::new(),
        });
    }

    if let Some(raw_name) = class_name.map(str::trim).filter(|s| !s.is_empty()) {
        let idx = resolve_class_index(db, raw_name)
            .ok_or_else(|| AppError::NotFound(format!("Roblox class '{raw_name}' not found")))?;
        let class = &db.classes[idx];

        let siblings = match class.superclasses.first() {
            Some(parent_name) => db
                .class_index
                .get(&parent_name.to_ascii_lowercase())
                .map(|&p_idx| {
                    let mut sibs: Vec<String> = db.classes[p_idx]
                        .subclasses
                        .iter()
                        .filter(|s| !s.eq_ignore_ascii_case(&class.name))
                        .filter(|s| {
                            db.class_index
                                .get(&s.to_ascii_lowercase())
                                .is_none_or(|&si| include_removed || !db.classes[si].removed)
                        })
                        .cloned()
                        .collect();
                    sibs.sort();
                    sibs
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };

        let mut visited = HashSet::new();
        let root_node =
            build_hierarchy_node(db, class, 0, clamped_depth, include_removed, &mut visited);

        return Ok(RefHierarchyOutput {
            class_name: Some(class.name.clone()),
            max_depth: clamped_depth,
            services_only: false,
            ancestors: class.superclasses.clone(),
            siblings,
            services: Vec::new(),
            tree: vec![root_node],
        });
    }

    let mut roots: Vec<&RefClassInfo> = db
        .classes
        .iter()
        .filter(|c| (include_removed || !c.removed) && c.superclasses.is_empty())
        .collect();
    roots.sort_by(|a, b| a.name.cmp(&b.name));

    let mut visited = HashSet::new();
    let tree = roots
        .into_iter()
        .map(|r| build_hierarchy_node(db, r, 0, clamped_depth, include_removed, &mut visited))
        .collect();

    Ok(RefHierarchyOutput {
        class_name: None,
        max_depth: clamped_depth,
        services_only: false,
        ancestors: Vec::new(),
        siblings: Vec::new(),
        services: Vec::new(),
        tree,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refdb::types::{
        class_ref_url, enum_item_ref_url, enum_ref_url, member_ref_url, type_ref_url,
    };

    fn fixture_db() -> ParsedRefDb {
        let mut class_index = HashMap::new();
        let classes = vec![
            RefClassInfo {
                name: "<<<ROOT>>>".into(),
                removed: false,
                tags: vec![],
                memory_category: None,
                superclasses: vec![],
                subclasses: vec!["Instance".into()],
                member_count: 0,
                ref_url: class_ref_url("<<<ROOT>>>"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/ROOT".into(),
            },
            RefClassInfo {
                name: "Instance".into(),
                removed: false,
                tags: vec!["NotCreatable".into()],
                memory_category: Some("Instances".into()),
                superclasses: vec!["<<<ROOT>>>".into()],
                subclasses: vec!["BasePart".into(), "Workspace".into()],
                member_count: 1,
                ref_url: class_ref_url("Instance"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/Instance".into(),
            },
            RefClassInfo {
                name: "BasePart".into(),
                removed: false,
                tags: vec!["NotCreatable".into()],
                memory_category: Some("BaseParts".into()),
                superclasses: vec!["Instance".into(), "<<<ROOT>>>".into()],
                subclasses: vec!["Part".into(), "MeshPart".into()],
                member_count: 1,
                ref_url: class_ref_url("BasePart"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/BasePart".into(),
            },
            RefClassInfo {
                name: "Part".into(),
                removed: false,
                tags: vec![],
                memory_category: Some("BaseParts".into()),
                superclasses: vec!["BasePart".into(), "Instance".into(), "<<<ROOT>>>".into()],
                subclasses: vec![],
                member_count: 1,
                ref_url: class_ref_url("Part"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/Part".into(),
            },
            RefClassInfo {
                name: "MeshPart".into(),
                removed: false,
                tags: vec![],
                memory_category: Some("BaseParts".into()),
                superclasses: vec!["BasePart".into(), "Instance".into(), "<<<ROOT>>>".into()],
                subclasses: vec![],
                member_count: 0,
                ref_url: class_ref_url("MeshPart"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/MeshPart".into(),
            },
            RefClassInfo {
                name: "Workspace".into(),
                removed: false,
                tags: vec!["Service".into(), "NotCreatable".into()],
                memory_category: Some("Instances".into()),
                superclasses: vec!["Instance".into(), "<<<ROOT>>>".into()],
                subclasses: vec![],
                member_count: 0,
                ref_url: class_ref_url("Workspace"),
                docs_url: "https://create.roblox.com/docs/reference/engine/classes/Workspace"
                    .into(),
            },
        ];
        for (i, c) in classes.iter().enumerate() {
            class_index.insert(c.name.to_ascii_lowercase(), i);
        }

        let properties = vec![
            RefPropertyInfo {
                class_name: "Part".into(),
                name: "Shape".into(),
                removed: false,
                tags: vec!["NotReplicated".into()],
                value_type: RefTypeRef {
                    name: "PartType".into(),
                    category: Some("Enum".into()),
                    optional: false,
                },
                category: Some("Part".into()),
                default: Some("Block".into()),
                can_save: false,
                can_load: true,
                read_security: None,
                write_security: None,
                thread_safety: Some("ReadSafe".into()),
                ref_url: member_ref_url("Part", "Shape"),
            },
            RefPropertyInfo {
                class_name: "BasePart".into(),
                name: "Position".into(),
                removed: false,
                tags: vec![],
                value_type: RefTypeRef {
                    name: "Vector3".into(),
                    category: Some("DataType".into()),
                    optional: false,
                },
                category: Some("Data".into()),
                default: None,
                can_save: true,
                can_load: true,
                read_security: None,
                write_security: None,
                thread_safety: Some("ReadSafe".into()),
                ref_url: member_ref_url("BasePart", "Position"),
            },
        ];
        let mut props_by_class = HashMap::new();
        props_by_class.insert("part".into(), vec![0]);
        props_by_class.insert("basepart".into(), vec![1]);

        let functions = vec![RefFunctionInfo {
            class_name: "Instance".into(),
            name: "FindFirstChild".into(),
            removed: false,
            tags: vec![],
            parameters: vec![RefParameter {
                name: "name".into(),
                value_type: RefTypeRef {
                    name: "string".into(),
                    category: Some("Primitive".into()),
                    optional: false,
                },
                default: None,
            }],
            returns: vec![RefTypeRef {
                name: "Instance".into(),
                category: Some("Class".into()),
                optional: true,
            }],
            security: None,
            thread_safety: Some("ReadSafe".into()),
            ref_url: member_ref_url("Instance", "FindFirstChild"),
        }];
        let mut funcs_by_class = HashMap::new();
        funcs_by_class.insert("instance".into(), vec![0]);

        let enums = vec![RefEnumInfo {
            name: "PartType".into(),
            removed: false,
            tags: vec![],
            item_count: 1,
            ref_url: enum_ref_url("PartType"),
            docs_url: "https://create.roblox.com/docs/reference/engine/enums/PartType".into(),
        }];
        let mut enum_index = HashMap::new();
        enum_index.insert("parttype".into(), 0);

        let enum_items = vec![RefEnumItemInfo {
            enum_name: "PartType".into(),
            name: "Block".into(),
            value: 1,
            removed: false,
            tags: vec![],
            legacy_names: vec![],
            ref_url: enum_item_ref_url("PartType", "Block"),
        }];
        let mut items_by_enum = HashMap::new();
        items_by_enum.insert("parttype".into(), vec![0]);

        let types = vec![RefTypeInfo {
            name: "Vector3".into(),
            category: Some("DataType".into()),
            removed: false,
            tags: vec![],
            ref_url: type_ref_url("Vector3"),
            docs_url: "https://create.roblox.com/docs/reference/engine/datatypes/Vector3".into(),
        }];
        let mut type_index = HashMap::new();
        type_index.insert("vector3".into(), 0);

        ParsedRefDb {
            classes,
            class_index,
            properties,
            props_by_class,
            functions,
            funcs_by_class,
            events: vec![],
            events_by_class: HashMap::new(),
            callbacks: vec![],
            callbacks_by_class: HashMap::new(),
            enums,
            enum_index,
            enum_items,
            items_by_enum,
            types,
            type_index,
            known_tags: vec![
                "Service".into(),
                "NotCreatable".into(),
                "NotReplicated".into(),
            ],
            known_secs: vec![],
            known_safes: vec!["ReadSafe".into()],
            known_cats: vec![
                "Class".into(),
                "DataType".into(),
                "Enum".into(),
                "Primitive".into(),
            ],
        }
    }

    #[test]
    fn search_supports_dot_and_colon_qualified_queries_and_filters() {
        let db = fixture_db();

        let res = search_db(
            &db,
            RefSearchQuery {
                query: Some("Part.Shape".into()),
                ..Default::default()
            },
        );
        assert_eq!(res.total_matches, 1);
        assert_eq!(res.hits[0].full_name, "Part.Shape");

        let res_fn = search_db(
            &db,
            RefSearchQuery {
                query: Some("Instance:FindFirstChild".into()),
                ..Default::default()
            },
        );
        assert_eq!(res_fn.total_matches, 1);
        assert_eq!(res_fn.hits[0].kind, RefEntityKind::Function);

        let res_enum = search_db(
            &db,
            RefSearchQuery {
                query: Some("Enum.PartType.Block".into()),
                ..Default::default()
            },
        );
        assert_eq!(res_enum.total_matches, 1);
        assert_eq!(res_enum.hits[0].kind, RefEntityKind::EnumItem);

        // Empty query with tag filter lists matching items
        let res_svc = search_db(
            &db,
            RefSearchQuery {
                query: None,
                tags: Some(vec!["Service".into()]),
                ..Default::default()
            },
        );
        assert_eq!(res_svc.total_matches, 1);
        assert_eq!(res_svc.hits[0].primary, "Workspace");
    }

    #[test]
    fn enum_namespace_disambiguates_enums_items_and_class_members() {
        let mut db = fixture_db();
        // The unqualified owner/member path can legitimately match both kinds.
        db.properties[0].class_name = "PartType".into();
        db.properties[0].name = "Block".into();
        let search = |query: &str, kinds: Option<Vec<RefEntityKind>>| {
            search_db(
                &db,
                RefSearchQuery {
                    query: Some(query.into()),
                    kinds,
                    ..Default::default()
                },
            )
        };

        let top_level = search(" eNuM.pArTtYpE ", None);
        assert_eq!(top_level.total_matches, 1);
        assert_eq!(top_level.hits[0].full_name, "Enum.PartType");
        let item = search("ENUM.PartType.Block", None);
        assert_eq!(item.total_matches, 1);
        assert_eq!(item.hits[0].full_name, "Enum.PartType.Block");
        assert_eq!(search("PartType.Block", None).total_matches, 2);
        assert_eq!(
            search("Enum.PartType.Block", Some(vec![RefEntityKind::Property])).total_matches,
            0
        );
    }

    #[test]
    fn enum_and_value_filters_accept_case_variants_and_unicode_names() {
        let db = fixture_db();
        for (filter, expected) in [(" eNuM.pArTtYpE ", 2), ("位置", 0)] {
            let output = search_db(
                &db,
                RefSearchQuery {
                    enum_name: Some(filter.into()),
                    ..Default::default()
                },
            );
            assert_eq!(output.total_matches, expected);
        }
        for (filter, expected) in [(" EnUm.pArTtYpE ", 1), ("位置", 0)] {
            let output = search_db(
                &db,
                RefSearchQuery {
                    value_type: Some(filter.into()),
                    ..Default::default()
                },
            );
            assert_eq!(output.total_matches, expected);
            assert_eq!(
                find_type_usage(&db, filter, None, false, 0, 10).total_matches,
                expected
            );
        }
    }

    #[test]
    fn search_pages_keep_total_order_and_clamp_offset() {
        let db = fixture_db();
        let page = |offset, limit| {
            search_db(
                &db,
                RefSearchQuery {
                    kinds: Some(vec![RefEntityKind::Property]),
                    offset,
                    limit,
                    ..Default::default()
                },
            )
        };
        let first = page(0, 1);
        assert_eq!(first.total_matches, 2);
        assert_eq!(first.hits[0].full_name, "BasePart.Position");
        assert!(first.has_more);

        let second = page(1, 1);
        assert_eq!(second.total_matches, 2);
        assert_eq!(second.hits[0].full_name, "Part.Shape");
        assert!(!second.has_more);

        let empty = page(usize::MAX, usize::MAX);
        assert!(empty.hits.is_empty());
        assert_eq!(empty.offset, 2);
        assert_eq!(empty.limit, MAX_SEARCH_LIMIT);
        assert!(!empty.has_more);
    }

    #[test]
    fn type_usage_finds_properties_and_returns() {
        let db = fixture_db();
        let res = find_type_usage(&db, "Vector3", None, false, 0, 50);
        assert_eq!(res.total_matches, 1);
        assert_eq!(res.usages[0].class_name, "BasePart");
        assert_eq!(res.usages[0].member_name, "Position");
        assert_eq!(res.usages[0].role, "property_type");
        assert!(res.type_info.is_some());

        let res_inst = find_type_usage(&db, "Instance", None, false, 0, 50);
        assert_eq!(res_inst.total_matches, 1);
        assert_eq!(res_inst.usages[0].member_name, "FindFirstChild");
        assert_eq!(res_inst.usages[0].role, "return");
    }

    #[test]
    fn hierarchy_computes_ancestors_siblings_services_and_root() {
        let db = fixture_db();

        let h_part = build_hierarchy(&db, Some("Part"), 2, false, false).unwrap();
        assert_eq!(h_part.ancestors, vec!["BasePart", "Instance", "<<<ROOT>>>"]);
        assert_eq!(h_part.siblings, vec!["MeshPart"]);
        assert_eq!(h_part.tree.len(), 1);
        assert_eq!(h_part.tree[0].name, "Part");

        let h_root = build_hierarchy(&db, Some("ROOT"), 2, false, false).unwrap();
        assert_eq!(h_root.class_name.as_deref(), Some("<<<ROOT>>>"));
        assert_eq!(h_root.tree[0].children[0].name, "Instance");

        let h_svcs = build_hierarchy(&db, None, 2, true, false).unwrap();
        assert_eq!(h_svcs.services.len(), 1);
        assert_eq!(h_svcs.services[0].name, "Workspace");
    }
}
