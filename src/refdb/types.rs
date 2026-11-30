use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Entity kind in robloxapi.github.io/ref/search.db.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum RefEntityKind {
    Class,
    Property,
    Function,
    Event,
    Callback,
    Enum,
    EnumItem,
    Type,
}

impl RefEntityKind {
    pub fn from_str_loose(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "class" | "classes" => Some(Self::Class),
            "property" | "properties" => Some(Self::Property),
            "function" | "functions" | "method" | "methods" => Some(Self::Function),
            "event" | "events" => Some(Self::Event),
            "callback" | "callbacks" => Some(Self::Callback),
            "enum" | "enums" => Some(Self::Enum),
            "enumitem" | "enum_item" | "enumitems" => Some(Self::EnumItem),
            "type" | "types" | "datatype" | "datatypes" => Some(Self::Type),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Class => "Class",
            Self::Property => "Property",
            Self::Function => "Function",
            Self::Event => "Event",
            Self::Callback => "Callback",
            Self::Enum => "Enum",
            Self::EnumItem => "EnumItem",
            Self::Type => "Type",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefTypeRef {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefParameter {
    pub name: String,
    pub value_type: RefTypeRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefClassInfo {
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_category: Option<String>,
    /// Ordered from direct parent up to root (e.g. BasePart -> PVInstance -> Instance -> Object -> <<<ROOT>>>).
    pub superclasses: Vec<String>,
    /// Direct child subclasses.
    pub subclasses: Vec<String>,
    pub member_count: u16,
    pub ref_url: String,
    pub docs_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefPropertyInfo {
    pub class_name: String,
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub value_type: RefTypeRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub can_save: bool,
    pub can_load: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_safety: Option<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefFunctionInfo {
    pub class_name: String,
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub parameters: Vec<RefParameter>,
    pub returns: Vec<RefTypeRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_safety: Option<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEventInfo {
    pub class_name: String,
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub parameters: Vec<RefParameter>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_safety: Option<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefCallbackInfo {
    pub class_name: String,
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub parameters: Vec<RefParameter>,
    pub returns: Vec<RefTypeRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_safety: Option<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEnumInfo {
    pub name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    pub item_count: u16,
    pub ref_url: String,
    pub docs_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEnumItemInfo {
    pub enum_name: String,
    pub name: String,
    pub value: u32,
    pub removed: bool,
    pub tags: Vec<String>,
    pub legacy_names: Vec<String>,
    pub ref_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefTypeInfo {
    pub name: String,
    pub category: Option<String>,
    pub removed: bool,
    pub tags: Vec<String>,
    pub ref_url: String,
    pub docs_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefSearchHit {
    pub kind: RefEntityKind,
    pub primary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
    pub full_name: String,
    pub removed: bool,
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_safety: Option<String>,
    pub ref_url: String,
    pub score: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefDbStats {
    pub classes_present: usize,
    pub classes_removed: usize,
    pub properties: usize,
    pub functions: usize,
    pub events: usize,
    pub callbacks: usize,
    pub enums_present: usize,
    pub enums_removed: usize,
    pub enum_items: usize,
    pub types: usize,
    pub known_tags: Vec<String>,
    pub known_security_levels: Vec<String>,
    pub known_thread_safety_levels: Vec<String>,
    pub known_value_categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefHistoryEntry {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefMemberDocs {
    pub member_name: String,
    pub docs_markdown: String,
    pub code_samples: Vec<String>,
    pub history: Vec<RefHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefClassHtmlDocs {
    pub summary_markdown: String,
    pub description_markdown: String,
    pub history: Vec<RefHistoryEntry>,
    pub member_docs: Vec<RefMemberDocs>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefEnumHtmlDocs {
    pub summary_markdown: String,
    pub description_markdown: String,
    pub history: Vec<RefHistoryEntry>,
    pub item_descriptions: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefUpdateChange {
    pub action: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RefUpdateEntry {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub permalink: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<String>,
    pub total_changes: usize,
    pub changes: Vec<RefUpdateChange>,
}

pub fn sanitize_ref_entity_name(name: &str) -> String {
    name.replace(['<', '>'], "")
}

pub fn class_ref_url(name: &str) -> String {
    format!(
        "https://robloxapi.github.io/ref/class/{}.html",
        sanitize_ref_entity_name(name)
    )
}

pub fn member_ref_url(class_name: &str, member_name: &str) -> String {
    format!(
        "https://robloxapi.github.io/ref/class/{}.html#member-{}",
        sanitize_ref_entity_name(class_name),
        sanitize_ref_entity_name(member_name)
    )
}

pub fn enum_ref_url(name: &str) -> String {
    format!(
        "https://robloxapi.github.io/ref/enum/{}.html",
        sanitize_ref_entity_name(name)
    )
}

pub fn enum_item_ref_url(enum_name: &str, item_name: &str) -> String {
    format!(
        "https://robloxapi.github.io/ref/enum/{}.html#member-{}",
        sanitize_ref_entity_name(enum_name),
        sanitize_ref_entity_name(item_name)
    )
}

pub fn type_ref_url(name: &str) -> String {
    format!(
        "https://robloxapi.github.io/ref/type/{}.html",
        sanitize_ref_entity_name(name)
    )
}
