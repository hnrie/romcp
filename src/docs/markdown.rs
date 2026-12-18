use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use htmd::HtmlToMarkdown;
use regex::Regex;
use schemars::JsonSchema;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A heading extracted from a Markdown document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MarkdownHeading {
    pub level: u8,
    pub title: String,
    pub anchor: String,
}

/// Parses simple YAML frontmatter delimited by `---` lines at the start of a Markdown document.
///
/// Supports `key: value` scalar pairs (strings, booleans, numbers, null), inline arrays
/// (`[a, b]`), and indented block list items (`- item`). Returns the parsed metadata map and
/// the remaining Markdown body slice.
pub fn parse_frontmatter(md: &str) -> (BTreeMap<String, Value>, &str) {
    let trimmed_bom = md.strip_prefix('\u{feff}').unwrap_or(md);
    let Some(after_open) = strip_frontmatter_opening(trimmed_bom) else {
        return (BTreeMap::new(), md);
    };

    let mut offset = 0usize;
    let mut closing_range: Option<(usize, usize)> = None;
    for line in after_open.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']).trim();
        if stripped == "---" || stripped == "..." {
            closing_range = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }

    let Some((yaml_end, body_start)) = closing_range else {
        // Check if the final line without trailing newline is a closing delimiter.
        let last_line = after_open[offset..].trim();
        if last_line == "---" || last_line == "..." {
            let map = parse_simple_yaml(&after_open[..offset]);
            return (map, "");
        }
        return (BTreeMap::new(), md);
    };

    let yaml_block = &after_open[..yaml_end];
    let body = after_open[body_start..].trim_start_matches(['\r', '\n']);
    let map = parse_simple_yaml(yaml_block);
    (map, body)
}

fn strip_frontmatter_opening(input: &str) -> Option<&str> {
    let line_end = input.find('\n')?;
    let first_line = input[..line_end].trim_end_matches('\r').trim();
    if first_line == "---" {
        Some(&input[line_end + 1..])
    } else {
        None
    }
}

fn parse_simple_yaml(yaml: &str) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    let mut current_list_key: Option<String> = None;
    let mut current_list: Vec<Value> = Vec::new();

    for raw_line in yaml.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        // Check for block sequence item (`- item` or `  - item`)
        if let Some(rest) = trimmed.strip_prefix("- ") {
            if current_list_key.is_some() {
                current_list.push(parse_yaml_scalar(rest.trim()));
                continue;
            }
        } else if trimmed == "-" && current_list_key.is_some() {
            current_list.push(Value::Null);
            continue;
        }

        // Flush any open block list when encountering a new top-level key
        if !line.starts_with(' ')
            && !line.starts_with('\t')
            && let Some(key) = current_list_key.take()
        {
            map.insert(key, Value::Array(std::mem::take(&mut current_list)));
        }

        // Parse top-level `key: value`
        if !line.starts_with(' ')
            && !line.starts_with('\t')
            && let Some((raw_key, raw_val)) = line.split_once(':')
        {
            let key = raw_key.trim().trim_matches(['"', '\'']).to_string();
            if key.is_empty() {
                continue;
            }
            let val_trimmed = raw_val.trim();
            if val_trimmed.is_empty() {
                current_list_key = Some(key);
                current_list.clear();
            } else if val_trimmed.starts_with('[') && val_trimmed.ends_with(']') {
                map.insert(key, parse_yaml_inline_array(val_trimmed));
            } else {
                map.insert(key, parse_yaml_scalar(val_trimmed));
            }
        }
    }

    if let Some(key) = current_list_key.take() {
        if current_list.is_empty() {
            map.insert(key, Value::Null);
        } else {
            map.insert(key, Value::Array(current_list));
        }
    }

    map
}

fn parse_yaml_inline_array(raw: &str) -> Value {
    let inner = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("")
        .trim();
    if inner.is_empty() {
        return Value::Array(Vec::new());
    }

    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => {
                current.push(ch);
                escaped = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                current.push(ch);
            }
            '\'' if !in_double => {
                in_single = !in_single;
                current.push(ch);
            }
            ',' if !in_single && !in_double => {
                let item = current.trim();
                if !item.is_empty() {
                    items.push(parse_yaml_scalar(item));
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    let tail = current.trim();
    if !tail.is_empty() {
        items.push(parse_yaml_scalar(tail));
    }

    Value::Array(items)
}

fn parse_yaml_scalar(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Value::String(String::new());
    }

    if let Some(inner) = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        && trimmed.len() >= 2
    {
        return Value::String(unescape_double_quoted(inner));
    }

    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        && trimmed.len() >= 2
    {
        return Value::String(inner.replace("''", "'"));
    }

    match trimmed {
        "true" | "True" | "TRUE" => Value::Bool(true),
        "false" | "False" | "FALSE" => Value::Bool(false),
        "null" | "Null" | "NULL" | "~" => Value::Null,
        _ => {
            if let Ok(i) = trimmed.parse::<i64>() {
                Value::Number(i.into())
            } else if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && trimmed.contains('.')
                && let Some(num) = serde_json::Number::from_f64(f)
            {
                Value::Number(num)
            } else {
                Value::String(trimmed.to_string())
            }
        }
    }
}

fn unescape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct FenceState {
    ch: char,
    len: usize,
}

fn update_fence_state(fence: &mut Option<FenceState>, line: &str) -> bool {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let leading_spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return fence.is_some();
    }
    let rest = &trimmed[leading_spaces..];

    if let Some(active) = *fence {
        let count = rest.chars().take_while(|&c| c == active.ch).count();
        if count >= active.len && rest[count..].trim().is_empty() {
            *fence = None;
        }
        return true;
    }

    let first = rest.chars().next();
    if let Some(ch @ ('`' | '~')) = first {
        let count = rest.chars().take_while(|&c| c == ch).count();
        if count >= 3 {
            let info = &rest[count..];
            if ch == '~' || !info.contains('`') {
                *fence = Some(FenceState { ch, len: count });
                return true;
            }
        }
    }

    false
}

fn parse_atx_heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let leading_spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &trimmed[leading_spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let after_hashes = &rest[hashes..];
    if !after_hashes.is_empty() && !after_hashes.starts_with([' ', '\t']) {
        return None;
    }

    let mut title = after_hashes.trim();
    // Strip optional closing ATX hashes (`## Title ##`)
    let without_trailing_hashes = title.trim_end_matches('#');
    if without_trailing_hashes.len() < title.len()
        && (without_trailing_hashes.is_empty()
            || without_trailing_hashes.ends_with([' ', '\t']))
    {
        title = without_trailing_hashes.trim();
    }

    if title.is_empty() {
        return None;
    }

    Some((hashes as u8, title.to_string()))
}

fn markdown_link_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[([^\]]+)\]\([^)]+\)").expect("valid link regex"))
}

/// Removes inline Markdown link syntax and formatting characters from a heading title.
pub fn strip_heading_formatting(title: &str) -> String {
    let without_links = markdown_link_regex().replace_all(title, "$1");
    without_links
        .replace('`', "")
        .trim()
        .to_string()
}

/// Converts a Markdown heading title into a URL-friendly slug anchor.
pub fn slugify_heading(title: &str) -> String {
    let plain = strip_heading_formatting(title);
    let mut slug = String::with_capacity(plain.len());
    let mut last_was_dash = false;

    for ch in plain.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                slug.push(lower);
            }
            last_was_dash = false;
        } else if !last_was_dash && !slug.is_empty() {
            slug.push('-');
            last_was_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }

    slug
}

/// A page outline and its byte offsets, built in one fence-aware scan. Section slices
/// borrow from the original text so pagination need not clone an entire page.
pub(super) struct MarkdownOutline<'a> {
    body: &'a str,
    headings: Vec<MarkdownHeading>,
    starts: Vec<usize>,
}

impl<'a> MarkdownOutline<'a> {
    pub(super) fn parse(body: &'a str) -> Self {
        let mut headings = Vec::new();
        let mut starts = Vec::new();
        let mut anchors = HashMap::new();
        let mut fence = None;
        let mut offset = 0;
        for line in body.split_inclusive('\n') {
            if !update_fence_state(&mut fence, line)
                && let Some((level, title)) = parse_atx_heading(line)
            {
                let anchor = unique_anchor(slugify_heading(&title), &mut anchors);
                headings.push(MarkdownHeading {
                    level,
                    title,
                    anchor,
                });
                starts.push(offset);
            }
            offset += line.len();
        }
        Self {
            body,
            headings,
            starts,
        }
    }

    pub(super) fn into_headings(self) -> Vec<MarkdownHeading> {
        self.headings
    }

    pub(super) fn section(&self, target: &str, is_fragment: bool) -> Option<&'a str> {
        let target = target.trim();
        let prefer_anchor = is_fragment || target.starts_with('#');
        let target = target.trim_start_matches('#').trim();
        if target.is_empty() {
            return None;
        }

        let target_slug = slugify_heading(target);
        let target_sym = target.trim_end_matches("()");
        let target_suffix = symbol_suffix(target_sym);
        let mut best = None;
        for (idx, heading) in self.headings.iter().enumerate() {
            let plain = strip_heading_formatting(&heading.title);
            let rank = if prefer_anchor && heading.anchor == target {
                0
            } else if heading.title == target || plain == target {
                1
            } else if heading.title.eq_ignore_ascii_case(target)
                || plain.eq_ignore_ascii_case(target)
            {
                2
            } else if !target_slug.is_empty() && heading.anchor == target_slug {
                3
            } else if plain.split_once(": ").is_some_and(|(_, member)| {
                member
                    .trim()
                    .trim_end_matches("()")
                    .eq_ignore_ascii_case(target_sym)
            }) {
                4
            } else if matches_symbol_suffix(&plain, target_sym, target_suffix) {
                5
            } else {
                continue;
            };
            if best.is_none_or(|(best_rank, _)| rank < best_rank) {
                best = Some((rank, idx));
                if rank == 0 || (rank == 1 && !prefer_anchor) {
                    break;
                }
            }
        }

        let (_, idx) = best?;
        let level = self.headings[idx].level;
        let end = self.headings[idx + 1..]
            .iter()
            .zip(&self.starts[idx + 1..])
            .find(|(h, _)| h.level <= level)
            .map_or(self.body.len(), |(_, &pos)| pos);
        Some(self.body[self.starts[idx]..end].trim_end())
    }
}

// The counter is the next suffix to try. Remember generated names as well, since a
// literal "Usage-1" heading can otherwise collide with the second "Usage" heading.
fn unique_anchor(mut base: String, used: &mut HashMap<String, usize>) -> String {
    if base.is_empty() {
        base.push_str("section");
    }
    let Some(mut n) = used.get(&base).copied() else {
        used.insert(base.clone(), 1);
        return base;
    };
    loop {
        let candidate = format!("{base}-{n}");
        n += 1;
        if let std::collections::hash_map::Entry::Vacant(entry) = used.entry(candidate.clone()) {
            entry.insert(1);
            used.insert(base, n);
            return candidate;
        }
    }
}

/// Extracts ATX headings outside code fences, with unique anchors in document order.
pub fn extract_headings(md: &str) -> Vec<MarkdownHeading> {
    MarkdownOutline::parse(md).into_headings()
}

/// Extracts a heading and its subsections, up to the next heading of equal or higher
/// level. Accepts titles, outline anchors, and Roblox symbol names. An explicit
/// `#anchor` selects that outline entry even if another heading has the same title.
pub fn extract_section(md: &str, target: &str) -> Option<String> {
    MarkdownOutline::parse(md)
        .section(target, false)
        .map(str::to_owned)
}

fn symbol_suffix(s: &str) -> &str {
    s.rsplit(['.', ':'])
        .next()
        .unwrap_or(s)
        .trim()
        .trim_end_matches("()")
}

fn matches_symbol_suffix(heading_plain: &str, target_sym: &str, target_suffix: &str) -> bool {
    let trimmed = heading_plain.trim().trim_end_matches("()");

    // Match the trailing member name after `.` or `:`
    if trimmed.contains(['.', ':']) {
        let heading_suffix = symbol_suffix(trimmed);
        if !heading_suffix.is_empty()
            && (heading_suffix.eq_ignore_ascii_case(target_sym)
                || heading_suffix.eq_ignore_ascii_case(target_suffix))
        {
            return true;
        }
    }

    // Match simple heading like `### Create` against `TweenService:Create`
    target_sym.contains(['.', ':'])
        && !target_suffix.is_empty()
        && trimmed.eq_ignore_ascii_case(target_suffix)
}

/// Extracts the primary content (`<main>` or `<article>` if present) from HTML, strips
/// non-content elements (`<script>`, `<style>`, `<nav>`, `<header>`, `<footer>`), and
/// converts the HTML into clean Markdown.
pub fn html_to_clean_markdown(html: &str) -> String {
    let document = Html::parse_document(html);

    let fragment = select_first_html(&document, "main")
        .or_else(|| select_first_html(&document, "article"))
        .or_else(|| select_first_html(&document, "body"))
        .unwrap_or_else(|| html.to_string());

    let converter = HtmlToMarkdown::builder()
        .skip_tags(vec![
            "script", "style", "nav", "header", "footer", "noscript",
        ])
        .build();

    let converted = converter.convert(&fragment).unwrap_or(fragment);
    collapse_excess_blank_lines(&converted)
}

fn select_first_html(document: &Html, selector_str: &str) -> Option<String> {
    let selector = Selector::parse(selector_str).ok()?;
    document
        .select(&selector)
        .next()
        .map(|el| el.html())
        .filter(|h| !h.trim().is_empty())
}

fn collapse_excess_blank_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut consecutive_newlines = 0usize;

    for ch in input.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            consecutive_newlines += 1;
            if consecutive_newlines <= 2 {
                out.push('\n');
            }
        } else {
            consecutive_newlines = 0;
            out.push(ch);
        }
    }

    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_yaml_frontmatter_with_lists_and_scalars() {
        let md = "\
---
name: TweenService
last_updated: 2026-11-24T23:57:26Z
inherits:
  - Instance
  - Object
tags: [NotCreatable, Service]
deprecated: false
count: 42
summary: \"Used to create \\\"Tweens\\\"\"
---

# Class: TweenService

Hello world.
";
        let (fm, body) = parse_frontmatter(md);
        assert_eq!(fm.get("name"), Some(&json!("TweenService")));
        assert_eq!(
            fm.get("last_updated"),
            Some(&json!("2026-11-24T23:57:26Z"))
        );
        assert_eq!(fm.get("inherits"), Some(&json!(["Instance", "Object"])));
        assert_eq!(fm.get("tags"), Some(&json!(["NotCreatable", "Service"])));
        assert_eq!(fm.get("deprecated"), Some(&json!(false)));
        assert_eq!(fm.get("count"), Some(&json!(42)));
        assert_eq!(fm.get("summary"), Some(&json!("Used to create \"Tweens\"")));
        assert!(body.starts_with("# Class: TweenService"));
    }

    #[test]
    fn returns_empty_map_when_no_frontmatter() {
        let md = "# Title\n\nBody text\n";
        let (fm, body) = parse_frontmatter(md);
        assert!(fm.is_empty());
        assert_eq!(body, md);
    }

    #[test]
    fn extracts_headings_skipping_fenced_code_blocks() {
        let md = "\
# Main Title

```lua
# Not a heading inside backticks
## Also ignored
```

## Real Section

~~~markdown
### Ignored inside tildes
~~~

### Method: TweenService:Create
### Client\u{00a0}→ server
";
        let headings = extract_headings(md);
        assert_eq!(headings.len(), 4);
        assert_eq!(headings[0].level, 1);
        assert_eq!(headings[0].title, "Main Title");
        assert_eq!(headings[0].anchor, "main-title");
        assert_eq!(headings[1].level, 2);
        assert_eq!(headings[1].title, "Real Section");
        assert_eq!(headings[2].level, 3);
        assert_eq!(headings[2].title, "Method: TweenService:Create");
        assert_eq!(headings[3].anchor, "client-server");
    }

    #[test]
    fn extracts_sections_by_title_anchor_and_symbol_suffix() {
        let md = "\
# Class: TweenService

Intro.

## Methods

### Method: TweenService:Create

Creates a tween.

```lua
## fake heading inside code
local t = TweenService:Create(part, info, goal)
```

#### Parameters

- instance

### Method: TweenService:GetValue

Calculates alpha.

## Inherited Members

Inherited stuff.
";
        let by_suffix = extract_section(md, "Create").unwrap();
        assert!(by_suffix.starts_with("### Method: TweenService:Create"));
        assert!(by_suffix.contains("#### Parameters"));
        assert!(by_suffix.contains("## fake heading inside code"));
        assert!(!by_suffix.contains("TweenService:GetValue"));

        let by_qualified = extract_section(md, "TweenService:GetValue").unwrap();
        assert!(by_qualified.starts_with("### Method: TweenService:GetValue"));
        assert!(!by_qualified.contains("## Inherited Members"));

        let by_anchor = extract_section(md, "#inherited-members").unwrap();
        assert!(by_anchor.starts_with("## Inherited Members"));
        assert!(by_anchor.contains("Inherited stuff."));

        assert!(extract_section(md, "DoesNotExist").is_none());
    }

    #[test]
    fn resolves_every_outline_anchor_including_collisions() {
        let md = "## Usage\nFirst.\n## Usage\nSecond.\n## usage-1\nThird.\n## Usage\nFourth.";
        let headings = extract_headings(md);
        let anchors: Vec<_> = headings.iter().map(|h| h.anchor.as_str()).collect();
        assert_eq!(anchors, ["usage", "usage-1", "usage-1-1", "usage-2"]);
        for (heading, text) in headings
            .iter()
            .zip(["First.", "Second.", "Third.", "Fourth."])
        {
            assert!(
                extract_section(md, &format!("#{}", heading.anchor))
                    .is_some_and(|section| section.ends_with(text))
            );
        }
    }

    #[test]
    fn qualified_member_precedes_an_unrelated_suffix() {
        let md = "### Method: Foo:Create\nFoo.\n### Method: Bar:Create\nBar.";
        assert!(
            extract_section(md, "Bar:Create()")
                .unwrap()
                .ends_with("Bar.")
        );
        assert!(extract_section(md, "Create").unwrap().ends_with("Foo."));
    }

    #[test]
    fn converts_html_to_clean_markdown_extracting_main() {
        let html = "\
<html>
  <head><style>.x { color: red; }</style></head>
  <body>
    <header><nav><a href=\"/\">Top Nav</a></nav></header>
    <main>
      <nav>Sidebar Nav</nav>
      <h1>Remote Events</h1>
      <p>Communicate across client and server.</p>
      <script>console.log('ignored');</script>
      <footer>Page Footer</footer>
    </main>
    <footer>Site Footer</footer>
  </body>
</html>
";
        let md = html_to_clean_markdown(html);
        assert!(md.contains("Remote Events"));
        assert!(md.contains("Communicate across client and server."));
        assert!(!md.contains("Top Nav"));
        assert!(!md.contains("Sidebar Nav"));
        assert!(!md.contains("console.log"));
        assert!(!md.contains("Site Footer"));
        assert!(!md.contains("Page Footer"));
        assert!(!md.contains("color: red"));
    }
}
