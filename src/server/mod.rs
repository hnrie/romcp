use std::sync::Arc;

use rmcp::{
    ErrorData as McpError, Json, RoleServer, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{
        Implementation, ListResourceTemplatesResult, ListResourcesResult, PaginatedRequestParams,
        ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
        ResourceContents, ResourceTemplate, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::docs::{
    CreatorDocsClient, CreatorSearchOutput, CreatorSearchParams, DocsIndexKind, DocsIndexOutput,
    DocsIndexParams, DocsNavigationOutput, DocsPageOutput, DocsPageParams,
    DocsStructuredPageOutput, LatestFeaturesOutput, LatestFeaturesParams,
};
use crate::error::{AppError, AppResult};
use crate::http::{AllowedSource, LiveHttpClient, validate_allowed_url};
use crate::refdb::binary::ParsedRefDb;
use crate::refdb::types::{
    RefCallbackInfo, RefDbStats, RefEntityKind, RefEventInfo, RefFunctionInfo, RefPropertyInfo,
};
use crate::refdb::{
    RefClassDetail, RefClient, RefEnumDetail, RefHierarchyOutput, RefSearchOutput, RefSearchQuery,
    RefTypeUsageOutput, RefUpdatesOutput,
};

const DEFAULT_LOOKUP_DOCS_CHARS: usize = 16_000;
const DEFAULT_FETCH_URL_CHARS: usize = 20_000;
const RESOURCE_DOCS_MAX_CHARS: usize = 200_000;

const SERVER_INSTRUCTIONS: &str = "\
Live MCP server for Roblox development combining two sources:
1. Official Roblox Creator Docs (https://create.roblox.com/docs) — guides, Luau tutorials, Open Cloud API docs, Engine API pages, best practices, and deprecation tables.
2. Community-maintained Roblox API Reference (https://robloxapi.github.io/ref) — complete structured Engine API database (/ref/search.db, 17,000+ classes, members, enums, types, security/thread-safety metadata, inheritance, and engine update changelogs).

Tool selection guide:
- Start with `roblox_lookup` for any symbol, class, member, enum, datatype, or Luau library (e.g. `Humanoid`, `BasePart.AssemblyLinearVelocity`, `TweenService:Create`, `Enum.Material`, `Vector3`, `task.spawn`). It queries both sources concurrently.
- Use `docs_*` tools (`docs_search`, `docs_get_page`, `docs_list_index`, `docs_latest_features`, `docs_get_navigation`, `docs_get_structured`) for tutorials, guides, Open Cloud docs, feature guidance, and official Markdown/Next.js reference pages.
- Use `ref_*` tools (`ref_search`, `ref_get_class`, `ref_get_enum`, `ref_get_type_usage`, `ref_get_hierarchy`, `ref_get_updates`, `ref_stats`) for exact API signatures, tags, security/thread-safety filters, inheritance trees, type cross-references, and API changelogs.
- Use `roblox_fetch_url` to fetch any specific URL on `create.roblox.com/docs` or `robloxapi.github.io/ref`.";

/// Live Roblox MCP server combining Creator Docs and Roblox API Reference.
#[derive(Clone)]
pub struct RomcpServer {
    docs: CreatorDocsClient,
    refdb: RefClient,
    tool_router: ToolRouter<Self>,
}

impl RomcpServer {
    pub fn new() -> AppResult<Self> {
        let http = LiveHttpClient::new()?;
        Ok(Self::with_http(http))
    }

    pub fn with_http(http: LiveHttpClient) -> Self {
        let docs = CreatorDocsClient::new(http.clone());
        let refdb = RefClient::new(http);
        Self {
            docs,
            refdb,
            tool_router: Self::tool_router(),
        }
    }

    pub fn docs(&self) -> &CreatorDocsClient {
        &self.docs
    }

    pub fn refdb(&self) -> &RefClient {
        &self.refdb
    }
}

// =============================================================================
// Tool Input & Output Types
// =============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RobloxLookupInput {
    /// Symbol, member, enum, datatype, Luau library, or topic to look up (e.g. `Humanoid`, `BasePart.AssemblyLinearVelocity`, `TweenService:Create`, `Enum.Material`, `Enum.Material.Plastic`, `Vector3`, `Vector3.new`, `task.spawn`, `RemoteEvent`).
    pub symbol: String,
    /// When resolving a class or class member, include inherited members from superclasses (default: false; automatically checked if a qualified `Class.Member` is not declared directly on the class).
    pub include_inherited: Option<bool>,
    /// Also fetch and parse live HTML docs and code samples from `robloxapi.github.io/ref` in addition to Creator Docs Markdown (default: false).
    pub include_ref_html_docs: Option<bool>,
    /// Maximum characters to return for the Creator Docs Markdown page (default: 16000).
    pub max_docs_chars: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RobloxLookupOutput {
    pub query: String,
    /// Most specific confirmed target, or `search` for fallback results. A class or enum
    /// result for a qualified query identifies the parent only; see `notes` for details.
    /// Class members and enum items require an exact reference metadata match.
    /// Datatype and library member results identify matching Creator Docs sections.
    pub resolved_as: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_class: Option<RefClassDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_enum: Option<RefEnumDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_type_usage: Option<RefTypeUsageOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_search: Option<RefSearchOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs_page: Option<DocsPageOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs_search: Option<CreatorSearchOutput>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RobloxFetchUrlInput {
    /// Full URL to fetch. Must be on `https://create.roblox.com/docs/...` or `https://robloxapi.github.io/ref/...`.
    pub url: String,
    /// If true, return raw HTML instead of converting HTML pages to clean Markdown (default: false).
    pub raw_html: Option<bool>,
    /// Character offset to start returning content from, for pagination (default: 0).
    pub offset: Option<usize>,
    /// Maximum number of characters to return (default: 20000).
    pub max_chars: Option<usize>,
    /// Bypass the local cache TTL and revalidate with the live server (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RobloxFetchUrlOutput {
    pub source: String,
    pub requested_url: String,
    pub fetched_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub source_format: String,
    pub content: String,
    pub offset: usize,
    pub total_chars: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsSearchInput {
    /// Search query string (e.g. `RemoteEvent`, `Open Cloud DataStores`, `character controller`).
    pub query: String,
    /// Optional content type filter: `LuaApi`, `Article`, `CloudApi`, `DevForum`, `Video`, or `CreatorHub`.
    pub content_type: Option<String>,
    /// Optional subtype filter (e.g. `Class`, `Enum`, `DataType`, `Library`).
    pub sub_type: Option<String>,
    /// Maximum number of search results to return (default: 10, max: 100).
    pub limit: Option<usize>,
    /// Enable fuzzy matching on the search API (default: false).
    pub is_fuzzy_match: Option<bool>,
    /// Include deprecated API results (default: true).
    pub include_deprecated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsGetPageInput {
    /// Relative Creator Docs path (e.g. `scripting/events/remote`, `reference/engine/classes/Part`) or full `https://create.roblox.com/docs/...` URL. May include a `#section` fragment.
    pub path_or_url: String,
    /// Optional heading or slug to extract a specific section from the page (e.g. `TakeDamage`, `Summary`). Overrides any URL `#fragment`.
    pub section: Option<String>,
    /// Character offset for paginating long pages (default: 0).
    pub offset: Option<usize>,
    /// Maximum characters to return (default: 24000).
    pub max_chars: Option<usize>,
    /// Bypass local cache TTL and revalidate live (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsListIndexInput {
    /// Which official Creator Docs index to list: `all` (`llms.txt`), `engine` (`reference/engine/llms.txt`), `cloud` (`cloud/llms.txt`), or `deprecated` (`reference/engine/deprecated.md`). Defaults to `all`.
    pub kind: Option<DocsIndexKind>,
    /// Optional case-insensitive substring filter on category heading.
    pub category: Option<String>,
    /// Optional whitespace-separated keyword filter matched against title, path, summary, and category.
    pub query: Option<String>,
    /// Entry offset for pagination (default: 0).
    pub offset: Option<usize>,
    /// Maximum entries to return (default: 50, max: 500).
    pub limit: Option<usize>,
    /// Bypass local cache TTL and revalidate live (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsLatestFeaturesInput {
    /// Optional exact case-insensitive status filter (e.g. `stable`, `beta`).
    pub status: Option<String>,
    /// Optional case-insensitive substring filter on feature area (e.g. `Physics`, `UI`, `Scripting`, `Audio`).
    pub area: Option<String>,
    /// Optional whitespace-separated keyword filter matched against name, summary, APIs, replacements, and guidance.
    pub query: Option<String>,
    /// Bypass local cache TTL and revalidate live (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsGetNavigationInput {
    /// Optional section path to inspect navigation for (e.g. `engine`, `cloud`, `scripting/events/remote`, `ui`). Defaults to `scripting/events/remote`.
    pub section_path: Option<String>,
    /// Bypass local cache TTL and revalidate live (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DocsGetStructuredInput {
    /// Relative Creator Docs path (e.g. `reference/engine/classes/Humanoid`) or full `https://create.roblox.com/docs/...` URL.
    pub path_or_url: String,
    /// Bypass local cache TTL and revalidate live (default: false).
    pub force_refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefSearchInput {
    /// Optional search query: supports plain terms (`Humanoid`), qualified class members (`BasePart.Position`, `TweenService:Create`), or enum items (`Enum.Material.Plastic`). Omit to filter purely by metadata.
    pub query: Option<String>,
    /// Optional list of entity kinds to include: `Class`, `Property`, `Function`, `Event`, `Callback`, `Enum`, `EnumItem`, `Type` (case-insensitive).
    pub kinds: Option<Vec<String>>,
    /// Optional exact class name filter (case-insensitive, e.g. `BasePart`).
    pub class_name: Option<String>,
    /// Optional exact enum name filter (case-insensitive, e.g. `Material` or `Enum.Material`).
    pub enum_name: Option<String>,
    /// Require all specified Roblox API tags (e.g. `["Service"]`, `["Deprecated"]`, `["Yields"]`, `["ReadOnly"]`).
    pub tags: Option<Vec<String>>,
    /// Exclude entities carrying any of these tags (e.g. `["Deprecated", "Hidden"]`).
    pub exclude_tags: Option<Vec<String>>,
    /// Filter by security level (e.g. `None`, `PluginSecurity`, `LocalUserSecurity`, `RobloxScriptSecurity`).
    pub security: Option<String>,
    /// Filter by thread safety level (e.g. `ReadSafe`, `Safe`, `Unsafe`, `LocalSafe`).
    pub thread_safety: Option<String>,
    /// Filter members/types by Roblox value type name (e.g. `Vector3`, `CFrame`, `Instance`, `Material`).
    pub value_type: Option<String>,
    /// Include removed/historical entities (default: false).
    pub include_removed: Option<bool>,
    /// Result offset for pagination (default: 0).
    pub offset: Option<usize>,
    /// Maximum hits to return (default: 30, max: 200).
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefGetClassInput {
    /// Roblox class name (case-insensitive, e.g. `Humanoid`, `BasePart`, `Workspace`, `Instance`).
    pub name: String,
    /// Include inherited members grouped by superclass (default: false).
    pub include_inherited: Option<bool>,
    /// Optional case-insensitive substring filter applied to member names.
    pub member_filter: Option<String>,
    /// Fetch live HTML documentation and code samples from `robloxapi.github.io/ref/class/{Name}.html` (default: false).
    pub include_docs: Option<bool>,
    /// Fetch live API change history from `robloxapi.github.io/ref/class/{Name}.html` (default: false).
    pub include_history: Option<bool>,
    /// Include removed/historical members (default: false).
    pub include_removed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefGetEnumInput {
    /// Roblox enum name (case-insensitive, with or without `Enum.` prefix, e.g. `Material` or `Enum.Material`).
    pub name: String,
    /// Fetch live HTML documentation and item descriptions from `robloxapi.github.io/ref/enum/{Name}.html` (default: false).
    pub include_docs: Option<bool>,
    /// Fetch live API change history from `robloxapi.github.io/ref/enum/{Name}.html` (default: false).
    pub include_history: Option<bool>,
    /// Include removed enum items (default: false).
    pub include_removed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefGetTypeUsageInput {
    /// Roblox type, class, or enum name to find usages of (e.g. `Vector3`, `CFrame`, `Content`, `Material`).
    pub type_name: String,
    /// Optional member kind filter: `Property`, `Function`, `Event`, `Callback` (case-insensitive).
    pub kinds: Option<Vec<String>>,
    /// Include removed members (default: false).
    pub include_removed: Option<bool>,
    /// Result offset for pagination (default: 0).
    pub offset: Option<usize>,
    /// Maximum usage hits to return (default: 50, max: 200).
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefGetHierarchyInput {
    /// Optional starting Roblox class name (e.g. `BasePart`, `GuiObject`, `Instance`). Omit to start from the root class(es).
    pub class_name: Option<String>,
    /// Maximum subclass tree depth to expand (default: 3, clamped to 1..=10).
    pub max_depth: Option<usize>,
    /// If true, return a flat sorted list of all Roblox Service classes instead of a tree (default: false).
    pub services_only: Option<bool>,
    /// Include removed classes (default: false).
    pub include_removed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefGetUpdatesInput {
    /// Optional calendar year archive to fetch (2011..=2026). Omit for recent updates.
    pub year: Option<u16>,
    /// Optional substring filter on engine version string (e.g. `0.650`).
    pub version: Option<String>,
    /// Optional case-insensitive substring filter matching changed entity names, text, or links (e.g. `BasePart`, `AudioEmitter`).
    pub entity: Option<String>,
    /// Optional action prefix filter (e.g. `Added`, `Removed`, `Changed`).
    pub action: Option<String>,
    /// When `year` is omitted, fetch full HTML diffs (`updates/index.html`) instead of the lighter RSS feed (`updates/index.xml`) (default: false).
    pub include_diffs: Option<bool>,
    /// Maximum number of update releases to return (default: 10, max: 200).
    pub limit: Option<usize>,
    /// Maximum number of individual API changes to include per update release (default: 50).
    pub max_changes_per_update: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefStatsInput {
    /// Bypass local cache TTL and revalidate `/ref/search.db` live (default: false).
    pub force_refresh: Option<bool>,
}

// =============================================================================
// Symbol Parsing & Helper Functions
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedSymbol<'a> {
    Enum {
        name: &'a str,
        item: Option<&'a str>,
    },
    Qualified {
        primary: &'a str,
        secondary: &'a str,
    },
    Single(&'a str),
    Topic(&'a str),
}

fn parse_lookup_symbol(raw: &str) -> ParsedSymbol<'_> {
    let trimmed = raw.trim();
    if trimmed.contains(char::is_whitespace) {
        return ParsedSymbol::Topic(trimmed);
    }

    if let Some((prefix, rest)) = trimmed.split_once('.')
        && prefix.eq_ignore_ascii_case("enum")
    {
        if let Some((enum_name, item_name)) = rest.split_once(['.', ':'])
            && !enum_name.is_empty()
            && !item_name.is_empty()
        {
            return ParsedSymbol::Enum {
                name: enum_name,
                item: Some(item_name),
            };
        }
        if !rest.is_empty() {
            return ParsedSymbol::Enum {
                name: rest,
                item: None,
            };
        }
    }

    if let Some((primary, secondary)) = trimmed.split_once(['.', ':'])
        && !primary.is_empty()
        && !secondary.is_empty()
    {
        return ParsedSymbol::Qualified { primary, secondary };
    }

    ParsedSymbol::Single(trimmed)
}

fn parse_entity_kinds(raw: Option<Vec<String>>) -> AppResult<Option<Vec<RefEntityKind>>> {
    let Some(items) = raw else {
        return Ok(None);
    };
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let kind = RefEntityKind::from_str_loose(trimmed).ok_or_else(|| {
            AppError::InvalidInput(format!(
                "unknown entity kind '{trimmed}'; expected one of: Class, Property, Function, Event, Callback, Enum, EnumItem, Type"
            ))
        })?;
        parsed.push(kind);
    }
    if parsed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parsed))
    }
}

fn canonical_class_name(db: Option<&Arc<ParsedRefDb>>, name: &str) -> Option<String> {
    let db = db?;
    let lower = name.to_ascii_lowercase();
    db.class_index
        .get(&lower)
        .map(|&idx| db.classes[idx].name.clone())
}

fn canonical_enum_name(db: Option<&Arc<ParsedRefDb>>, name: &str) -> Option<String> {
    let db = db?;
    let lower = name.to_ascii_lowercase();
    db.enum_index
        .get(&lower)
        .map(|&idx| db.enums[idx].name.clone())
}

fn canonical_type_name(db: Option<&Arc<ParsedRefDb>>, name: &str) -> Option<String> {
    let db = db?;
    let lower = name.to_ascii_lowercase();
    db.type_index
        .get(&lower)
        .map(|&idx| db.types[idx].name.clone())
}

// ref_get_class deliberately uses a substring filter. roblox_lookup names one
// member, so prune the returned candidates to exact names before resolving it.
fn retain_named_members(
    name: &str,
    properties: &mut Vec<RefPropertyInfo>,
    functions: &mut Vec<RefFunctionInfo>,
    events: &mut Vec<RefEventInfo>,
    callbacks: &mut Vec<RefCallbackInfo>,
) -> bool {
    properties.retain(|m| m.name.eq_ignore_ascii_case(name));
    functions.retain(|m| m.name.eq_ignore_ascii_case(name));
    events.retain(|m| m.name.eq_ignore_ascii_case(name));
    callbacks.retain(|m| m.name.eq_ignore_ascii_case(name));
    !(properties.is_empty() && functions.is_empty() && events.is_empty() && callbacks.is_empty())
}

fn select_class_member(
    detail: &mut RefClassDetail,
    name: &str,
    include_inherited: Option<bool>,
) -> bool {
    let direct = retain_named_members(
        name,
        &mut detail.properties,
        &mut detail.functions,
        &mut detail.events,
        &mut detail.callbacks,
    );
    if include_inherited == Some(false) || (direct && include_inherited.is_none()) {
        detail.inherited.clear();
    } else {
        detail.inherited.retain_mut(|group| {
            retain_named_members(
                name,
                &mut group.properties,
                &mut group.functions,
                &mut group.events,
                &mut group.callbacks,
            )
        });
    }
    if let Some(html) = &mut detail.html_docs {
        html.member_docs
            .retain(|m| m.member_name.eq_ignore_ascii_case(name));
    }
    direct || !detail.inherited.is_empty()
}

fn enum_resolution(
    detail: Option<&RefEnumDetail>,
    enum_name: &str,
    item: Option<&str>,
    notes: &mut Vec<String>,
) -> &'static str {
    let Some(wanted) = item else { return "enum" };
    if let Some(found) = detail.and_then(|detail| {
        detail
            .items
            .iter()
            .find(|it| it.item.name.eq_ignore_ascii_case(wanted))
    }) {
        notes.push(format!(
            "Matched Enum.{enum_name}.{} = {}",
            found.item.name, found.item.value
        ));
        "enum_item"
    } else {
        notes.push(format!(
            "Resolved enum '{enum_name}', but could not confirm item '{wanted}' in reference metadata."
        ));
        "enum"
    }
}

// get_page returns the full parent page when a section is absent. Content
// from that fallback is useful context, but is not evidence of a member.
fn matched_docs_section(page: &DocsPageOutput) -> bool {
    page.section_matched.is_some()
}

// =============================================================================
// MCP Tool Implementations
// =============================================================================

#[tool_router]
impl RomcpServer {
    #[tool(
        name = "roblox_lookup",
        description = "Unified cross-source lookup for any Roblox API symbol, class, member, enum, datatype, Luau library, or topic (e.g. `Humanoid`, `BasePart.AssemblyLinearVelocity`, `TweenService:Create`, `Enum.Material`, `Vector3`, `task.spawn`, `RemoteEvent`). Queries both robloxapi.github.io/ref and create.roblox.com/docs concurrently.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn roblox_lookup(
        &self,
        Parameters(input): Parameters<RobloxLookupInput>,
    ) -> Result<Json<RobloxLookupOutput>, McpError> {
        let symbol = input.symbol.trim();
        if symbol.is_empty() {
            return Err(AppError::InvalidInput("symbol must not be empty".to_string()).into());
        }

        let include_ref_html_docs = input.include_ref_html_docs.unwrap_or(false);
        let max_docs_chars = input.max_docs_chars.unwrap_or(DEFAULT_LOOKUP_DOCS_CHARS);
        let mut notes = Vec::new();

        let parsed = parse_lookup_symbol(symbol);
        debug!(%symbol, ?parsed, "roblox_lookup");
        // A topic goes straight to cross-source search. Don't wait for (and,
        // if it fails, retry) the same database before starting Creator Docs.
        let db = match parsed {
            ParsedSymbol::Topic(_) => None,
            _ => match self.refdb.get_db(false).await {
                Ok(db) => Some(db),
                Err(err) => {
                    notes.push(format!(
                        "Could not load /ref/search.db ({err}); continuing with Creator Docs."
                    ));
                    None
                }
            },
        };

        match parsed {
            ParsedSymbol::Enum { name, item } => {
                let output = self
                    .lookup_enum(
                        symbol,
                        name,
                        item,
                        db.as_ref(),
                        include_ref_html_docs,
                        max_docs_chars,
                        notes,
                    )
                    .await;
                Ok(Json(output))
            }
            ParsedSymbol::Qualified { primary, secondary } => {
                if let Some(class_name) = canonical_class_name(db.as_ref(), primary) {
                    // The default includes an ancestor only when no direct match exists.
                    let req_inherited = input.include_inherited.unwrap_or(true);
                    let docs_params = DocsPageParams {
                        path_or_url: format!("reference/engine/classes/{class_name}"),
                        section: Some(secondary.to_string()),
                        offset: Some(0),
                        max_chars: Some(max_docs_chars),
                        force_refresh: Some(false),
                    };

                    let (ref_res, docs_res) = tokio::join!(
                        self.refdb.get_class(
                            &class_name,
                            req_inherited,
                            Some(secondary),
                            include_ref_html_docs,
                            false,
                            false,
                        ),
                        self.docs.get_page(docs_params),
                    );

                    let mut ref_class = match ref_res {
                        Ok(detail) => Some(detail),
                        Err(err) => {
                            notes.push(format!("refdb class lookup failed: {err}"));
                            None
                        }
                    };

                    let ref_matched = ref_class.as_mut().is_some_and(|detail| {
                        select_class_member(detail, secondary, input.include_inherited)
                    });
                    if input.include_inherited.is_none()
                        && ref_class
                            .as_ref()
                            .is_some_and(|detail| !detail.inherited.is_empty())
                    {
                        notes.push(format!(
                            "Member '{secondary}' is inherited on '{class_name}'; included matching inherited members."
                        ));
                    }

                    let docs_page = match docs_res {
                        Ok(page) => Some(page),
                        Err(err) => {
                            notes.push(format!("Creator Docs class page lookup failed: {err}"));
                            None
                        }
                    };

                    // A generic docs heading such as "Summary" isn't an API member.
                    let resolved_as = if ref_matched {
                        "class_member"
                    } else {
                        notes.push(format!(
                            "Resolved class '{class_name}', but could not confirm member '{secondary}'."
                        ));
                        "class"
                    };
                    return Ok(Json(RobloxLookupOutput {
                        query: symbol.to_string(),
                        resolved_as: resolved_as.to_string(),
                        ref_class,
                        ref_enum: None,
                        ref_type_usage: None,
                        ref_search: None,
                        docs_page,
                        docs_search: None,
                        notes,
                    }));
                }

                if let Some(enum_name) = canonical_enum_name(db.as_ref(), primary) {
                    let output = self
                        .lookup_enum(
                            symbol,
                            &enum_name,
                            Some(secondary),
                            db.as_ref(),
                            include_ref_html_docs,
                            max_docs_chars,
                            notes,
                        )
                        .await;
                    return Ok(Json(output));
                }

                // Handle datatypes (e.g. `Vector3.new`, `CFrame.lookAt`) and Luau libraries (`task.spawn`, `math.clamp`).
                let type_canonical = canonical_type_name(db.as_ref(), primary);
                let dt_name = type_canonical.as_deref().unwrap_or(primary);
                let lib_name = primary.to_ascii_lowercase();

                let dt_params = DocsPageParams {
                    path_or_url: format!("reference/engine/datatypes/{dt_name}"),
                    section: Some(secondary.to_string()),
                    offset: Some(0),
                    max_chars: Some(max_docs_chars),
                    force_refresh: Some(false),
                };
                let lib_params = DocsPageParams {
                    path_or_url: format!("reference/engine/libraries/{lib_name}"),
                    section: Some(secondary.to_string()),
                    offset: Some(0),
                    max_chars: Some(max_docs_chars),
                    force_refresh: Some(false),
                };

                let (dt_res, lib_res, type_usage_res) = tokio::join!(
                    self.docs.get_page(dt_params),
                    self.docs.get_page(lib_params),
                    async {
                        if let Some(ref tname) = type_canonical {
                            Some(self.refdb.get_type_usage(tname, None, false, 0, 25).await)
                        } else {
                            None
                        }
                    }
                );

                let ref_type_usage = match type_usage_res {
                    Some(Ok(usage)) => Some(usage),
                    Some(Err(err)) => {
                        notes.push(format!("refdb type usage lookup failed: {err}"));
                        None
                    }
                    None => None,
                };

                if let Some(page) = dt_res.ok().filter(matched_docs_section) {
                    return Ok(Json(RobloxLookupOutput {
                        query: symbol.to_string(),
                        resolved_as: "datatype_member".to_string(),
                        ref_class: None,
                        ref_enum: None,
                        ref_type_usage,
                        ref_search: None,
                        docs_page: Some(page),
                        docs_search: None,
                        notes,
                    }));
                }

                if let Some(page) = lib_res.ok().filter(matched_docs_section) {
                    return Ok(Json(RobloxLookupOutput {
                        query: symbol.to_string(),
                        resolved_as: "library_member".to_string(),
                        ref_class: None,
                        ref_enum: None,
                        ref_type_usage,
                        ref_search: None,
                        docs_page: Some(page),
                        docs_search: None,
                        notes,
                    }));
                }

                // Fallback to concurrent search across both sources.
                notes.push(format!(
                    "Could not confirm a matching class member, enum item, datatype section, or library section for '{symbol}'; returning cross-source search results."
                ));
                let (ref_search, docs_search) = self.fallback_search(symbol, &mut notes).await;
                Ok(Json(RobloxLookupOutput {
                    query: symbol.to_string(),
                    resolved_as: "search".to_string(),
                    ref_class: None,
                    ref_enum: None,
                    ref_type_usage,
                    ref_search,
                    docs_page: None,
                    docs_search,
                    notes,
                }))
            }
            ParsedSymbol::Single(name) => {
                if let Some(class_name) = canonical_class_name(db.as_ref(), name) {
                    let docs_params = DocsPageParams {
                        path_or_url: format!("reference/engine/classes/{class_name}"),
                        section: None,
                        offset: Some(0),
                        max_chars: Some(max_docs_chars),
                        force_refresh: Some(false),
                    };
                    let (ref_res, docs_res) = tokio::join!(
                        self.refdb.get_class(
                            &class_name,
                            input.include_inherited.unwrap_or(false),
                            None,
                            include_ref_html_docs,
                            false,
                            false,
                        ),
                        self.docs.get_page(docs_params),
                    );

                    let ref_class = match ref_res {
                        Ok(c) => Some(c),
                        Err(err) => {
                            notes.push(format!("refdb class lookup failed: {err}"));
                            None
                        }
                    };
                    let docs_page = match docs_res {
                        Ok(p) => Some(p),
                        Err(err) => {
                            notes.push(format!("Creator Docs class page lookup failed: {err}"));
                            None
                        }
                    };

                    return Ok(Json(RobloxLookupOutput {
                        query: symbol.to_string(),
                        resolved_as: "class".to_string(),
                        ref_class,
                        ref_enum: None,
                        ref_type_usage: None,
                        ref_search: None,
                        docs_page,
                        docs_search: None,
                        notes,
                    }));
                }

                if let Some(enum_name) = canonical_enum_name(db.as_ref(), name) {
                    let output = self
                        .lookup_enum(
                            symbol,
                            &enum_name,
                            None,
                            db.as_ref(),
                            include_ref_html_docs,
                            max_docs_chars,
                            notes,
                        )
                        .await;
                    return Ok(Json(output));
                }

                if let Some(type_name) = canonical_type_name(db.as_ref(), name) {
                    let docs_params = DocsPageParams {
                        path_or_url: format!("reference/engine/datatypes/{type_name}"),
                        section: None,
                        offset: Some(0),
                        max_chars: Some(max_docs_chars),
                        force_refresh: Some(false),
                    };
                    let (usage_res, docs_res) = tokio::join!(
                        self.refdb.get_type_usage(&type_name, None, false, 0, 25),
                        self.docs.get_page(docs_params),
                    );

                    let ref_type_usage = match usage_res {
                        Ok(u) => Some(u),
                        Err(err) => {
                            notes.push(format!("refdb type usage lookup failed: {err}"));
                            None
                        }
                    };

                    let (docs_page, docs_search) = match docs_res {
                        Ok(page) => (Some(page), None),
                        Err(_) => {
                            notes.push(format!(
                                "No Creator Docs datatype page found for '{type_name}'; falling back to Creator Docs search."
                            ));
                            let search = self
                                .docs
                                .search(CreatorSearchParams {
                                    query: symbol.to_string(),
                                    limit: Some(5),
                                    ..Default::default()
                                })
                                .await
                                .ok();
                            (None, search)
                        }
                    };

                    return Ok(Json(RobloxLookupOutput {
                        query: symbol.to_string(),
                        resolved_as: "datatype".to_string(),
                        ref_class: None,
                        ref_enum: None,
                        ref_type_usage,
                        ref_search: None,
                        docs_page,
                        docs_search,
                        notes,
                    }));
                }

                // Unknown single symbol: try Luau library page + concurrent searches in both sources.
                let lib_params = DocsPageParams {
                    path_or_url: format!(
                        "reference/engine/libraries/{}",
                        name.to_ascii_lowercase()
                    ),
                    section: None,
                    offset: Some(0),
                    max_chars: Some(max_docs_chars),
                    force_refresh: Some(false),
                };
                let ref_req = RefSearchQuery {
                    query: Some(symbol.to_string()),
                    limit: 10,
                    ..Default::default()
                };
                let docs_req = CreatorSearchParams {
                    query: symbol.to_string(),
                    limit: Some(5),
                    ..Default::default()
                };

                let (lib_res, ref_search_res, docs_search_res) = tokio::join!(
                    self.docs.get_page(lib_params),
                    self.refdb.search(ref_req),
                    self.docs.search(docs_req),
                );

                let docs_page = lib_res.ok();
                let ref_search = match ref_search_res {
                    Ok(res) => Some(res),
                    Err(err) => {
                        notes.push(format!("refdb search failed: {err}"));
                        None
                    }
                };
                let docs_search = match docs_search_res {
                    Ok(res) => Some(res),
                    Err(err) => {
                        notes.push(format!("Creator Docs search failed: {err}"));
                        None
                    }
                };

                let resolved_as = if docs_page.is_some() {
                    "library"
                } else {
                    "search"
                };

                Ok(Json(RobloxLookupOutput {
                    query: symbol.to_string(),
                    resolved_as: resolved_as.to_string(),
                    ref_class: None,
                    ref_enum: None,
                    ref_type_usage: None,
                    ref_search,
                    docs_page,
                    docs_search,
                    notes,
                }))
            }
            ParsedSymbol::Topic(topic) => {
                let (ref_search, docs_search) = self.fallback_search(topic, &mut notes).await;
                Ok(Json(RobloxLookupOutput {
                    query: symbol.to_string(),
                    resolved_as: "search".to_string(),
                    ref_class: None,
                    ref_enum: None,
                    ref_type_usage: None,
                    ref_search,
                    docs_page: None,
                    docs_search,
                    notes,
                }))
            }
        }
    }

    #[tool(
        name = "roblox_fetch_url",
        description = "Fetch any live URL on `https://create.roblox.com/docs/...` or `https://robloxapi.github.io/ref/...` with clean Markdown conversion (or raw HTML/JSON/XML/text) and pagination.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn roblox_fetch_url(
        &self,
        Parameters(input): Parameters<RobloxFetchUrlInput>,
    ) -> Result<Json<RobloxFetchUrlOutput>, McpError> {
        let (url, source) = validate_allowed_url(&input.url)?;
        let raw_html = input.raw_html.unwrap_or(false);
        let offset = input.offset.unwrap_or(0);
        let max_chars = input.max_chars.unwrap_or(DEFAULT_FETCH_URL_CHARS);
        let force_refresh = input.force_refresh.unwrap_or(false);

        let output = match source {
            AllowedSource::CreatorDocs => {
                let res = self
                    .docs
                    .fetch_url(&url, raw_html, offset, max_chars, force_refresh)
                    .await?;
                RobloxFetchUrlOutput {
                    source: "creator_docs".to_string(),
                    requested_url: res.requested_url,
                    fetched_url: res.fetched_url,
                    content_type: res.content_type,
                    source_format: res.source_format,
                    content: res.content,
                    offset: res.offset,
                    total_chars: res.total_chars,
                    truncated: res.truncated,
                }
            }
            AllowedSource::RobloxApiRef => {
                let res = self
                    .refdb
                    .fetch_url_with_refresh(&url, raw_html, offset, max_chars, force_refresh)
                    .await?;
                RobloxFetchUrlOutput {
                    source: "roblox_api_ref".to_string(),
                    requested_url: url.to_string(),
                    fetched_url: res.url,
                    content_type: res.content_type,
                    source_format: res.format,
                    content: res.content,
                    offset: res.offset,
                    total_chars: res.total_chars,
                    truncated: res.truncated,
                }
            }
        };

        Ok(Json(output))
    }

    #[tool(
        name = "docs_search",
        description = "Search official Roblox Creator Docs (guides, Engine API, Open Cloud API, DevForum, videos) via Roblox's live search API with automatic fallback.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_search(
        &self,
        Parameters(input): Parameters<DocsSearchInput>,
    ) -> Result<Json<CreatorSearchOutput>, McpError> {
        let out = self
            .docs
            .search(CreatorSearchParams {
                query: input.query,
                content_type: input.content_type,
                sub_type: input.sub_type,
                limit: input.limit,
                is_fuzzy_match: input.is_fuzzy_match,
                include_deprecated: input.include_deprecated,
            })
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "docs_get_page",
        description = "Fetch any official Roblox Creator Docs page as clean Markdown (using direct `.md` endpoints with automatic HTML-to-Markdown fallback), including frontmatter, heading outline, optional section extraction, and pagination.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_get_page(
        &self,
        Parameters(input): Parameters<DocsGetPageInput>,
    ) -> Result<Json<DocsPageOutput>, McpError> {
        let out = self
            .docs
            .get_page(DocsPageParams {
                path_or_url: input.path_or_url,
                section: input.section,
                offset: input.offset,
                max_chars: input.max_chars,
                force_refresh: input.force_refresh,
            })
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "docs_list_index",
        description = "Browse, filter, and paginate official Roblox Creator Docs indexes: `all` (`llms.txt`), `engine` (`reference/engine/llms.txt`), `cloud` (`cloud/llms.txt`), or `deprecated` (`reference/engine/deprecated.md`).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_list_index(
        &self,
        Parameters(input): Parameters<DocsListIndexInput>,
    ) -> Result<Json<DocsIndexOutput>, McpError> {
        let out = self
            .docs
            .list_index(DocsIndexParams {
                kind: input.kind.unwrap_or(DocsIndexKind::All),
                category: input.category,
                query: input.query,
                offset: input.offset,
                limit: input.limit,
                force_refresh: input.force_refresh,
            })
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "docs_latest_features",
        description = "Fetch and filter the live Roblox Creator Docs `best-practices.json` feed for engine and platform features, modern APIs, and migration guidance.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_latest_features(
        &self,
        Parameters(input): Parameters<DocsLatestFeaturesInput>,
    ) -> Result<Json<LatestFeaturesOutput>, McpError> {
        let out = self
            .docs
            .latest_features(LatestFeaturesParams {
                status: input.status,
                area: input.area,
                query: input.query,
                force_refresh: input.force_refresh,
            })
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "docs_get_navigation",
        description = "Fetch the live Roblox Creator Docs navigation tree (`menuData`, `navigationContent`, and `breadcrumbs`) for a documentation section via Next.js `_next/data`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_get_navigation(
        &self,
        Parameters(input): Parameters<DocsGetNavigationInput>,
    ) -> Result<Json<DocsNavigationOutput>, McpError> {
        let out = self
            .docs
            .get_navigation(
                input.section_path.as_deref(),
                input.force_refresh.unwrap_or(false),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "docs_get_structured",
        description = "Fetch the raw structured Next.js `pageProps.data` JSON for any Roblox Creator Docs page (including full `apiReference` objects for Engine API classes, enums, and datatypes).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn docs_get_structured(
        &self,
        Parameters(input): Parameters<DocsGetStructuredInput>,
    ) -> Result<Json<DocsStructuredPageOutput>, McpError> {
        let out = self
            .docs
            .get_structured_page(&input.path_or_url, input.force_refresh.unwrap_or(false))
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_search",
        description = "Search and filter all 17,000+ live Roblox Engine API entities from `robloxapi.github.io/ref/search.db` by name, kind, class, enum, tags, security level, thread safety, or value type.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_search(
        &self,
        Parameters(input): Parameters<RefSearchInput>,
    ) -> Result<Json<RefSearchOutput>, McpError> {
        let kinds = parse_entity_kinds(input.kinds)?;
        let req = RefSearchQuery {
            query: input.query,
            kinds,
            class_name: input.class_name,
            enum_name: input.enum_name,
            tags: input.tags,
            exclude_tags: input.exclude_tags,
            security: input.security,
            thread_safety: input.thread_safety,
            value_type: input.value_type,
            include_removed: input.include_removed.unwrap_or(false),
            offset: input.offset.unwrap_or(0),
            limit: input.limit.unwrap_or(30),
        };
        let out = self.refdb.search(req).await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_get_class",
        description = "Get complete structured Roblox Class metadata and members (properties, functions, events, callbacks) from `/ref/search.db`, with optional inherited members, member name filtering, and live HTML docs/code samples/history.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_get_class(
        &self,
        Parameters(input): Parameters<RefGetClassInput>,
    ) -> Result<Json<RefClassDetail>, McpError> {
        let out = self
            .refdb
            .get_class(
                &input.name,
                input.include_inherited.unwrap_or(false),
                input.member_filter.as_deref(),
                input.include_docs.unwrap_or(false),
                input.include_history.unwrap_or(false),
                input.include_removed.unwrap_or(false),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_get_enum",
        description = "Get detailed Roblox Enum metadata and all EnumItems (with numeric values, tags, and legacy names) from `/ref/search.db`, with optional live HTML docs and change history.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_get_enum(
        &self,
        Parameters(input): Parameters<RefGetEnumInput>,
    ) -> Result<Json<RefEnumDetail>, McpError> {
        let out = self
            .refdb
            .get_enum(
                &input.name,
                input.include_docs.unwrap_or(false),
                input.include_history.unwrap_or(false),
                input.include_removed.unwrap_or(false),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_get_type_usage",
        description = "Find all Roblox class members (properties, function parameters/returns, events, callbacks) that reference a given Roblox Type, Class, or Enum.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_get_type_usage(
        &self,
        Parameters(input): Parameters<RefGetTypeUsageInput>,
    ) -> Result<Json<RefTypeUsageOutput>, McpError> {
        let kinds = parse_entity_kinds(input.kinds)?;
        let out = self
            .refdb
            .get_type_usage(
                &input.type_name,
                kinds,
                input.include_removed.unwrap_or(false),
                input.offset.unwrap_or(0),
                input.limit.unwrap_or(50),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_get_hierarchy",
        description = "Inspect the Roblox Class inheritance tree, ancestors, sibling classes, or list all Roblox Services from `/ref/search.db`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_get_hierarchy(
        &self,
        Parameters(input): Parameters<RefGetHierarchyInput>,
    ) -> Result<Json<RefHierarchyOutput>, McpError> {
        let out = self
            .refdb
            .get_hierarchy(
                input.class_name.as_deref(),
                input.max_depth.unwrap_or(3),
                input.services_only.unwrap_or(false),
                input.include_removed.unwrap_or(false),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_get_updates",
        description = "Fetch live Roblox Engine API update changelogs and diffs from `robloxapi.github.io/ref/updates` (recent RSS/HTML or historical 2011–2026 archives), filterable by version, entity, and action.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_get_updates(
        &self,
        Parameters(input): Parameters<RefGetUpdatesInput>,
    ) -> Result<Json<RefUpdatesOutput>, McpError> {
        let out = self
            .refdb
            .get_updates(
                input.year,
                input.version.as_deref(),
                input.entity.as_deref(),
                input.action.as_deref(),
                input.include_diffs.unwrap_or(false),
                input.limit.unwrap_or(10),
                input.max_changes_per_update.unwrap_or(50),
            )
            .await?;
        Ok(Json(out))
    }

    #[tool(
        name = "ref_stats",
        description = "Return live entity counts (classes, members, enums, enum items, types) and known vocabularies (tags, security levels, thread safety levels, value categories) from `/ref/search.db`.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn ref_stats(
        &self,
        Parameters(input): Parameters<RefStatsInput>,
    ) -> Result<Json<RefDbStats>, McpError> {
        let out = self
            .refdb
            .stats(input.force_refresh.unwrap_or(false))
            .await?;
        Ok(Json(out))
    }
}

impl RomcpServer {
    #[allow(clippy::too_many_arguments)]
    async fn lookup_enum(
        &self,
        original_query: &str,
        raw_enum_name: &str,
        item_name: Option<&str>,
        db: Option<&Arc<ParsedRefDb>>,
        include_ref_html_docs: bool,
        max_docs_chars: usize,
        mut notes: Vec<String>,
    ) -> RobloxLookupOutput {
        let enum_name =
            canonical_enum_name(db, raw_enum_name).unwrap_or_else(|| raw_enum_name.to_string());

        let docs_params = DocsPageParams {
            path_or_url: format!("reference/engine/enums/{enum_name}"),
            section: item_name.map(ToString::to_string),
            offset: Some(0),
            max_chars: Some(max_docs_chars),
            force_refresh: Some(false),
        };

        let (ref_res, docs_res) = tokio::join!(
            self.refdb
                .get_enum(&enum_name, include_ref_html_docs, false, false),
            self.docs.get_page(docs_params),
        );

        let ref_enum = match ref_res {
            Ok(detail) => Some(detail),
            Err(err) => {
                notes.push(format!("refdb enum lookup failed: {err}"));
                None
            }
        };

        let docs_page = match docs_res {
            Ok(page) => Some(page),
            Err(err) => {
                notes.push(format!("Creator Docs enum page lookup failed: {err}"));
                None
            }
        };

        if ref_enum.is_none() && docs_page.is_none() {
            let (ref_search, docs_search) = self.fallback_search(original_query, &mut notes).await;
            return RobloxLookupOutput {
                query: original_query.to_string(),
                resolved_as: "search".to_string(),
                ref_class: None,
                ref_enum: None,
                ref_type_usage: None,
                ref_search,
                docs_page: None,
                docs_search,
                notes,
            };
        }

        let resolved_as = enum_resolution(ref_enum.as_ref(), &enum_name, item_name, &mut notes);

        RobloxLookupOutput {
            query: original_query.to_string(),
            resolved_as: resolved_as.to_string(),
            ref_class: None,
            ref_enum,
            ref_type_usage: None,
            ref_search: None,
            docs_page,
            docs_search: None,
            notes,
        }
    }

    async fn fallback_search(
        &self,
        query: &str,
        notes: &mut Vec<String>,
    ) -> (Option<RefSearchOutput>, Option<CreatorSearchOutput>) {
        let ref_req = RefSearchQuery {
            query: Some(query.to_string()),
            limit: 10,
            ..Default::default()
        };
        let docs_req = CreatorSearchParams {
            query: query.to_string(),
            limit: Some(5),
            ..Default::default()
        };

        let (ref_res, docs_res) =
            tokio::join!(self.refdb.search(ref_req), self.docs.search(docs_req));

        let ref_search = match ref_res {
            Ok(res) => Some(res),
            Err(err) => {
                notes.push(format!("refdb search failed: {err}"));
                None
            }
        };
        let docs_search = match docs_res {
            Ok(res) => Some(res),
            Err(err) => {
                notes.push(format!("Creator Docs search failed: {err}"));
                None
            }
        };

        (ref_search, docs_search)
    }
}

// =============================================================================
// MCP Resources & ServerHandler Implementation
// =============================================================================

fn static_resources() -> Vec<Resource> {
    vec![
        Resource::new("roblox://docs/llms.txt", "Creator Docs Full Index (llms.txt)")
            .with_description(
                "Official Roblox Creator Docs master llms.txt index covering guides, reference, and cloud docs.",
            )
            .with_mime_type("text/markdown"),
        Resource::new(
            "roblox://docs/reference/engine/llms.txt",
            "Creator Docs Engine API Index",
        )
        .with_description(
            "Official Roblox Creator Docs llms.txt index of Engine API classes, enums, datatypes, and libraries.",
        )
        .with_mime_type("text/markdown"),
        Resource::new(
            "roblox://docs/cloud/llms.txt",
            "Creator Docs Open Cloud Index",
        )
        .with_description("Official Roblox Creator Docs llms.txt index of Open Cloud APIs and guides.")
        .with_mime_type("text/markdown"),
        Resource::new(
            "roblox://docs/reference/engine/deprecated.md",
            "Creator Docs Deprecated Engine APIs",
        )
        .with_description(
            "Official Roblox Creator Docs table of deprecated Engine APIs and recommended replacements.",
        )
        .with_mime_type("text/markdown"),
        Resource::new(
            "roblox://docs/latest-features.json",
            "Creator Docs Latest Features JSON",
        )
        .with_description(
            "Live Roblox Creator Docs best-practices JSON with feature guidance, served at this legacy resource URI.",
        )
        .with_mime_type("application/json"),
        Resource::new("roblox://ref/stats", "Roblox API Reference Statistics")
            .with_description(
                "Live counts and vocabularies (tags, security, thread safety, value categories) from robloxapi.github.io/ref/search.db.",
            )
            .with_mime_type("application/json"),
    ]
}

fn resource_templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new("roblox://docs/{path}", "Creator Docs Page (Markdown)")
            .with_description(
                "Any Roblox Creator Docs page as clean Markdown (e.g. `roblox://docs/scripting/events/remote` or `roblox://docs/reference/engine/classes/Part`).",
            )
            .with_mime_type("text/markdown"),
        ResourceTemplate::new("roblox://ref/class/{name}", "Roblox Class Reference (JSON)")
            .with_description(
                "Live structured Roblox Class metadata, members, docs, and history from robloxapi.github.io/ref (e.g. `roblox://ref/class/Humanoid`).",
            )
            .with_mime_type("application/json"),
        ResourceTemplate::new("roblox://ref/enum/{name}", "Roblox Enum Reference (JSON)")
            .with_description(
                "Live structured Roblox Enum metadata, items, docs, and history from robloxapi.github.io/ref (e.g. `roblox://ref/enum/Material`).",
            )
            .with_mime_type("application/json"),
        ResourceTemplate::new(
            "roblox://ref/updates/{year}",
            "Roblox Engine API Updates by Year (JSON)",
        )
        .with_description(
            "Live Roblox Engine API update changelogs and diffs for a calendar year 2011–2026 (e.g. `roblox://ref/updates/2026`).",
        )
        .with_mime_type("application/json"),
    ]
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for RomcpServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new("romcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(SERVER_INSTRUCTIONS)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        Ok(ListResourcesResult::with_all_items(static_resources()))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        Ok(ListResourceTemplatesResult::with_all_items(
            resource_templates(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri.trim();
        debug!(%uri, "read_resource");

        let contents = match uri {
            "roblox://docs/llms.txt" => {
                let text = self.docs.get_raw_index(DocsIndexKind::All, false).await?;
                ResourceContents::text(text, uri).with_mime_type("text/markdown")
            }
            "roblox://docs/reference/engine/llms.txt" => {
                let text = self
                    .docs
                    .get_raw_index(DocsIndexKind::Engine, false)
                    .await?;
                ResourceContents::text(text, uri).with_mime_type("text/markdown")
            }
            "roblox://docs/cloud/llms.txt" => {
                let text = self.docs.get_raw_index(DocsIndexKind::Cloud, false).await?;
                ResourceContents::text(text, uri).with_mime_type("text/markdown")
            }
            "roblox://docs/reference/engine/deprecated.md" => {
                let text = self
                    .docs
                    .get_raw_index(DocsIndexKind::Deprecated, false)
                    .await?;
                ResourceContents::text(text, uri).with_mime_type("text/markdown")
            }
            "roblox://docs/latest-features.json" => {
                let text = self.docs.get_raw_latest_features(false).await?;
                ResourceContents::text(text, uri).with_mime_type("application/json")
            }
            "roblox://ref/stats" => {
                let stats = self.refdb.stats(false).await?;
                let json = serde_json::to_string_pretty(&stats)
                    .map_err(|e| AppError::Internal(format!("failed to serialize stats: {e}")))?;
                ResourceContents::text(json, uri).with_mime_type("application/json")
            }
            _ => {
                if let Some(path) = uri.strip_prefix("roblox://docs/") {
                    if path.trim().is_empty() {
                        return Err(AppError::InvalidInput(
                            "docs resource path must not be empty".to_string(),
                        )
                        .into());
                    }
                    let page = self
                        .docs
                        .get_page(DocsPageParams {
                            path_or_url: path.to_string(),
                            section: None,
                            offset: Some(0),
                            max_chars: Some(RESOURCE_DOCS_MAX_CHARS),
                            force_refresh: Some(false),
                        })
                        .await?;
                    ResourceContents::text(page.content, uri).with_mime_type("text/markdown")
                } else if let Some(name) = uri.strip_prefix("roblox://ref/class/") {
                    let name = name.trim().trim_matches('/');
                    if name.is_empty() {
                        return Err(AppError::InvalidInput(
                            "class name must not be empty".to_string(),
                        )
                        .into());
                    }
                    let detail = self
                        .refdb
                        .get_class(name, false, None, true, true, false)
                        .await?;
                    let json = serde_json::to_string_pretty(&detail).map_err(|e| {
                        AppError::Internal(format!("failed to serialize class detail: {e}"))
                    })?;
                    ResourceContents::text(json, uri).with_mime_type("application/json")
                } else if let Some(name) = uri.strip_prefix("roblox://ref/enum/") {
                    let name = name.trim().trim_matches('/');
                    if name.is_empty() {
                        return Err(AppError::InvalidInput(
                            "enum name must not be empty".to_string(),
                        )
                        .into());
                    }
                    let detail = self.refdb.get_enum(name, true, true, false).await?;
                    let json = serde_json::to_string_pretty(&detail).map_err(|e| {
                        AppError::Internal(format!("failed to serialize enum detail: {e}"))
                    })?;
                    ResourceContents::text(json, uri).with_mime_type("application/json")
                } else if let Some(year_str) = uri.strip_prefix("roblox://ref/updates/") {
                    let year_str = year_str.trim().trim_matches('/');
                    let year: u16 = year_str.parse().map_err(|_| {
                        AppError::InvalidInput(format!(
                            "invalid update year '{year_str}'; expected a 4-digit year (2011..=2026)"
                        ))
                    })?;
                    let updates = self
                        .refdb
                        .get_updates(Some(year), None, None, None, true, 200, 100)
                        .await?;
                    let json = serde_json::to_string_pretty(&updates).map_err(|e| {
                        AppError::Internal(format!("failed to serialize updates: {e}"))
                    })?;
                    ResourceContents::text(json, uri).with_mime_type("application/json")
                } else {
                    return Err(McpError::resource_not_found(
                        format!("unknown Roblox resource URI: {uri}"),
                        None,
                    ));
                }
            }
        };

        Ok(ReadResourceResult::new(vec![contents]).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lookup_symbols_correctly() {
        assert_eq!(
            parse_lookup_symbol("Enum.Material"),
            ParsedSymbol::Enum {
                name: "Material",
                item: None
            }
        );
        assert_eq!(
            parse_lookup_symbol("enum.Material.Plastic"),
            ParsedSymbol::Enum {
                name: "Material",
                item: Some("Plastic")
            }
        );
        assert_eq!(
            parse_lookup_symbol("BasePart.AssemblyLinearVelocity"),
            ParsedSymbol::Qualified {
                primary: "BasePart",
                secondary: "AssemblyLinearVelocity"
            }
        );
        assert_eq!(
            parse_lookup_symbol("TweenService:Create"),
            ParsedSymbol::Qualified {
                primary: "TweenService",
                secondary: "Create"
            }
        );
        assert_eq!(
            parse_lookup_symbol("task.spawn"),
            ParsedSymbol::Qualified {
                primary: "task",
                secondary: "spawn"
            }
        );
        assert_eq!(
            parse_lookup_symbol("Humanoid"),
            ParsedSymbol::Single("Humanoid")
        );
        assert_eq!(
            parse_lookup_symbol("remote events"),
            ParsedSymbol::Topic("remote events")
        );
    }

    #[test]
    fn handles_non_ascii_symbols_and_mixed_case_enum_prefixes() {
        assert_eq!(parse_lookup_symbol("Đường"), ParsedSymbol::Single("Đường"));
        assert_eq!(
            parse_lookup_symbol("Đường.Đi"),
            ParsedSymbol::Qualified {
                primary: "Đường",
                secondary: "Đi"
            }
        );
        assert_eq!(
            parse_lookup_symbol(" vật liệu "),
            ParsedSymbol::Topic("vật liệu")
        );
        assert_eq!(
            parse_lookup_symbol(" eNuM.Material.Plastic "),
            ParsedSymbol::Enum {
                name: "Material",
                item: Some("Plastic")
            }
        );
    }

    fn event(name: &str) -> RefEventInfo {
        RefEventInfo {
            class_name: "Example".into(),
            name: name.into(),
            removed: false,
            tags: vec![],
            parameters: vec![],
            security: None,
            thread_safety: None,
            ref_url: String::new(),
        }
    }

    fn class_members(direct: &str, ancestor: &str) -> RefClassDetail {
        use crate::refdb::{InheritedMembersGroup, types::RefClassInfo};
        RefClassDetail {
            class: RefClassInfo {
                name: "Example".into(),
                removed: false,
                tags: vec![],
                memory_category: None,
                superclasses: vec!["Parent".into()],
                subclasses: vec![],
                member_count: 1,
                ref_url: String::new(),
                docs_url: String::new(),
            },
            properties: vec![],
            functions: vec![],
            events: vec![event(direct)],
            callbacks: vec![],
            inherited: vec![InheritedMembersGroup {
                class_name: "Parent".into(),
                properties: vec![],
                functions: vec![],
                events: vec![event(ancestor)],
                callbacks: vec![],
            }],
            html_docs: None,
        }
    }

    #[test]
    fn enum_lookup_only_confirms_items_from_metadata() {
        let detail: RefEnumDetail = serde_json::from_value(serde_json::json!({
            "enum": { "name": "Material", "removed": false, "tags": [],
                "item_count": 1, "ref_url": "", "docs_url": "" },
            "items": [{ "enum_name": "Material", "name": "Plastic", "value": 256,
                "removed": false, "tags": [], "legacy_names": [], "ref_url": "" }]
        }))
        .unwrap();
        let mut notes = Vec::new();
        assert_eq!(
            enum_resolution(Some(&detail), "Material", Some("plastic"), &mut notes),
            "enum_item"
        );
        assert!(notes[0].contains("Enum.Material.Plastic = 256"));
        for (metadata, item) in [
            (Some(&detail), Some("Summary")),
            (None, Some("Plastic")),
            (Some(&detail), Some("Plast")),
        ] {
            notes.clear();
            assert_eq!(
                enum_resolution(metadata, "Material", item, &mut notes),
                "enum"
            );
            assert!(notes[0].contains("could not confirm"));
        }
    }

    #[test]
    fn parent_docs_page_alone_is_not_a_member_match() {
        let mut page = DocsPageOutput {
            path: "reference/engine/libraries/task".into(),
            url: String::new(),
            md_url: String::new(),
            source_format: "markdown".into(),
            frontmatter: Default::default(),
            section_matched: None,
            headings: vec![],
            content: "Summary mentions spawn.".into(),
            offset: 0,
            total_chars: 23,
            truncated: false,
        };
        assert!(!matched_docs_section(&page));
        page.section_matched = Some("spawn".into());
        assert!(matched_docs_section(&page));
    }

    #[test]
    fn qualified_member_uses_exact_matches_before_applying_inheritance_policy() {
        let mut detail = class_members("TouchEnded", "Touch");
        assert!(select_class_member(&mut detail, "touch", None));
        assert!(detail.events.is_empty());
        assert_eq!(detail.inherited[0].events[0].name, "Touch");

        let mut detail = class_members("TouchEnded", "Touch");
        assert!(!select_class_member(&mut detail, "Touch", Some(false)));
        assert!(detail.inherited.is_empty());
        assert!(detail.events.is_empty());

        for (include_inherited, expected_groups) in [(None, 0), (Some(true), 1)] {
            let mut detail = class_members("Touch", "Touch");
            assert!(select_class_member(&mut detail, "Touch", include_inherited));
            assert_eq!(detail.events.len(), 1);
            assert_eq!(detail.inherited.len(), expected_groups);
        }

        let mut detail = class_members("TouchEnded", "Touched");
        assert!(!select_class_member(&mut detail, "Touch", None));
        assert!(detail.inherited.is_empty());
    }

    #[test]
    fn parses_entity_kinds_loosely_and_rejects_invalid() {
        let kinds = parse_entity_kinds(Some(vec![
            "class".into(),
            "methods".into(),
            "Event".into(),
            "enum_item".into(),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(
            kinds,
            vec![
                RefEntityKind::Class,
                RefEntityKind::Function,
                RefEntityKind::Event,
                RefEntityKind::EnumItem,
            ]
        );
        assert!(parse_entity_kinds(Some(vec!["invalid_kind".into()])).is_err());
        assert_eq!(parse_entity_kinds(Some(vec!["  ".into()])).unwrap(), None);
    }

    #[test]
    fn server_exposes_all_15_tools_and_resources() {
        let server = RomcpServer::new().expect("server creation should succeed");
        let info = server.get_info();
        assert_eq!(info.server_info.name, "romcp");
        assert!(info.capabilities.tools.is_some());
        assert!(info.capabilities.resources.is_some());
        assert!(info.instructions.is_some());

        let tools = server.tool_router.list_all();
        assert_eq!(tools.len(), 15);

        let expected = [
            "roblox_lookup",
            "roblox_fetch_url",
            "docs_search",
            "docs_get_page",
            "docs_list_index",
            "docs_latest_features",
            "docs_get_navigation",
            "docs_get_structured",
            "ref_search",
            "ref_get_class",
            "ref_get_enum",
            "ref_get_type_usage",
            "ref_get_hierarchy",
            "ref_get_updates",
            "ref_stats",
        ];

        for name in expected {
            let tool = tools
                .iter()
                .find(|t| t.name.as_ref() == name)
                .unwrap_or_else(|| panic!("missing expected tool: {name}"));
            let ann = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("missing annotations on tool: {name}"));
            assert_eq!(ann.read_only_hint, Some(true));
            assert_eq!(ann.destructive_hint, Some(false));
            assert_eq!(ann.idempotent_hint, Some(true));
            assert_eq!(ann.open_world_hint, Some(true));
            assert!(
                tool.output_schema.is_some(),
                "tool {name} must expose an outputSchema"
            );
        }

        assert_eq!(static_resources().len(), 6);
        assert_eq!(resource_templates().len(), 4);
    }
}
