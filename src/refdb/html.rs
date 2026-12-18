use std::collections::BTreeMap;
use std::sync::OnceLock;

use scraper::{ElementRef, Html, Node, Selector};

use crate::error::{AppError, AppResult};
use crate::refdb::types::{
    RefClassHtmlDocs, RefEnumHtmlDocs, RefHistoryEntry, RefMemberDocs, RefUpdateChange,
    RefUpdateEntry,
};

const REF_ORIGIN: &str = "https://robloxapi.github.io";

fn sel(css: &'static str, slot: &'static OnceLock<Selector>) -> &'static Selector {
    slot.get_or_init(|| Selector::parse(css).expect("static CSS selector must be valid"))
}

fn absolutize_ref_url(href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else if trimmed.starts_with('/') {
        format!("{REF_ORIGIN}{trimmed}")
    } else {
        format!("{REF_ORIGIN}/ref/{trimmed}")
    }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collapse_blank_lines(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut blank_run = 0usize;
    for line in md.lines() {
        let trimmed_end = line.trim_end();
        if trimmed_end.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(trimmed_end);
            blank_run = 0;
        }
    }
    out.trim().to_owned()
}

fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn has_class(el: &scraper::node::Element, class_name: &str) -> bool {
    el.classes().any(|c| c == class_name)
}

fn has_chroma_ancestor(el: ElementRef<'_>) -> bool {
    el.ancestors().skip(1).any(|anc| {
        anc.value()
            .as_element()
            .is_some_and(|e| has_class(e, "_chroma"))
    })
}

/// Extracts clean source code from a Hugo/Chroma `<div class="_chroma ...">` block,
/// taking text from the 2nd `<td class="_lntd">` cell to strip line numbers.
pub fn extract_chroma_code(chroma_div: ElementRef<'_>) -> Option<String> {
    static LNTD_SEL: OnceLock<Selector> = OnceLock::new();
    static CODE_SEL: OnceLock<Selector> = OnceLock::new();
    static PRE_SEL: OnceLock<Selector> = OnceLock::new();

    let cells: Vec<ElementRef<'_>> = chroma_div.select(sel("td._lntd", &LNTD_SEL)).collect();

    let code_container = if cells.len() >= 2 {
        cells[1]
    } else if cells.len() == 1 {
        cells[0]
    } else {
        chroma_div
    };

    let target = code_container
        .select(sel("code", &CODE_SEL))
        .next()
        .or_else(|| code_container.select(sel("pre", &PRE_SEL)).next())
        .unwrap_or(code_container);

    let raw: String = target.text().collect();
    let cleaned = raw
        .replace("\r\n", "\n")
        .trim_matches(|c| c == '\n' || c == '\r')
        .to_owned();

    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Extracts all clean code samples from `div._chroma` blocks and standalone `<pre><code>` blocks.
pub fn extract_code_samples(root: ElementRef<'_>) -> Vec<String> {
    static SAMPLES_SEL: OnceLock<Selector> = OnceLock::new();

    let mut samples = Vec::new();
    for el in root.select(sel("div._chroma, pre > code", &SAMPLES_SEL)) {
        if has_class(el.value(), "_chroma") {
            if let Some(code) = extract_chroma_code(el) {
                samples.push(code);
            }
        } else if !has_chroma_ancestor(el) {
            let raw: String = el.text().collect();
            let cleaned = raw
                .replace("\r\n", "\n")
                .trim_matches(|c| c == '\n' || c == '\r')
                .to_owned();
            if !cleaned.trim().is_empty() {
                samples.push(cleaned);
            }
        }
    }
    samples
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Serializes a DOM subtree back to clean HTML with:
/// - Chroma line-number tables replaced by clean `<pre><code class="language-luau">...</code></pre>`
/// - `<script>`, `<style>`, `<noscript>`, and decorative `<span class="picture">` stripped
/// - Root-relative `/ref/...` links absolutized to `https://robloxapi.github.io/ref/...`
fn serialize_clean_element(el: ElementRef<'_>, out: &mut String, include_self: bool) {
    let elem = el.value();
    let tag = elem.name();

    if matches!(tag, "script" | "style" | "noscript") {
        return;
    }

    if tag == "div" && has_class(elem, "_chroma") {
        if let Some(code) = extract_chroma_code(el) {
            out.push_str("<pre><code class=\"language-luau\">");
            out.push_str(&escape_html_text(&code));
            out.push_str("</code></pre>");
        }
        return;
    }

    if tag == "span" && has_class(elem, "picture") {
        return;
    }

    if include_self {
        out.push('<');
        out.push_str(tag);
        for (name, val) in elem.attrs() {
            if name == "style" || name.starts_with("data-") {
                continue;
            }
            let final_val = if (tag == "a" && name == "href") || (tag == "img" && name == "src") {
                if val.starts_with('/') {
                    absolutize_ref_url(val)
                } else {
                    val.to_owned()
                }
            } else {
                val.to_owned()
            };
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            out.push_str(&escape_html_attr(&final_val));
            out.push('"');
        }
        out.push('>');

        if is_void_tag(tag) {
            return;
        }
    }

    for child in el.children() {
        match child.value() {
            Node::Text(text) => {
                out.push_str(&escape_html_text(text));
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    serialize_clean_element(child_el, out, true);
                }
            }
            _ => {}
        }
    }

    if include_self {
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    }
}

fn element_to_clean_markdown(el: ElementRef<'_>) -> String {
    let mut clean_html = String::new();
    serialize_clean_element(el, &mut clean_html, false);
    let md = htmd::convert(&clean_html).unwrap_or_else(|_| el.text().collect());
    collapse_blank_lines(&md)
}

fn extract_diff_value(row_el: ElementRef<'_>) -> Option<String> {
    static COL_VALUE_SEL: OnceLock<Selector> = OnceLock::new();
    static API_NONE_SEL: OnceLock<Selector> = OnceLock::new();

    let val_el = row_el
        .select(sel("span.col-value", &COL_VALUE_SEL))
        .next()?;
    let text = normalize_ws(&val_el.text().collect::<String>());
    if !text.is_empty() {
        Some(text)
    } else if val_el
        .select(sel("span.api-none", &API_NONE_SEL))
        .next()
        .is_some()
    {
        Some("(none)".to_owned())
    } else {
        None
    }
}

fn extract_own_diff_values(li: ElementRef<'_>) -> (Option<String>, Option<String>) {
    static ROW_FROM_SEL: OnceLock<Selector> = OnceLock::new();
    static ROW_TO_SEL: OnceLock<Selector> = OnceLock::new();

    for child in li.children() {
        if let Some(child_el) = ElementRef::wrap(child)
            && has_class(child_el.value(), "diff-values")
        {
            let from = child_el
                .select(sel("span.row-from", &ROW_FROM_SEL))
                .next()
                .and_then(extract_diff_value);
            let to = child_el
                .select(sel("span.row-to", &ROW_TO_SEL))
                .next()
                .and_then(extract_diff_value);
            return (from, to);
        }
    }
    (None, None)
}

fn collect_li_own_text(el: ElementRef<'_>, out: &mut String) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(elem) => {
                if elem.name() == "ul"
                    || has_class(elem, "diff-values")
                    || has_class(elem, "picture")
                {
                    continue;
                }
                if let Some(child_el) = ElementRef::wrap(child) {
                    collect_li_own_text(child_el, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_own_entity_link(li: ElementRef<'_>) -> Option<String> {
    for child in li.children() {
        if let Some(child_el) = ElementRef::wrap(child) {
            let elem = child_el.value();
            if elem.name() == "a"
                && has_class(elem, "entity-link")
                && let Some(href) = elem.attr("href")
            {
                return Some(absolutize_ref_url(href));
            }
        }
    }
    None
}

fn extract_own_history_tag_href(li: ElementRef<'_>) -> Option<String> {
    for child in li.children() {
        if let Some(child_el) = ElementRef::wrap(child) {
            let elem = child_el.value();
            if elem.name() == "a"
                && has_class(elem, "history-tag")
                && let Some(href) = elem.attr("href")
            {
                return Some(absolutize_ref_url(href));
            }
        }
    }
    None
}

fn parse_history_li(li: ElementRef<'_>) -> RefHistoryEntry {
    let elem = li.value();
    let entity = elem.attr("data-entity").map(ToString::to_string);
    let field = elem.attr("data-field").map(ToString::to_string);
    let update_url = extract_own_history_tag_href(li);
    let (from, to) = extract_own_diff_values(li);

    let mut raw_text = String::new();
    collect_li_own_text(li, &mut raw_text);
    let text = normalize_ws(&raw_text);

    RefHistoryEntry {
        text,
        entity,
        field,
        from,
        to,
        update_url,
    }
}

/// Parses a class HTML page from `https://robloxapi.github.io/ref/class/{Class}.html`.
pub fn parse_class_html(
    html: &str,
    member_filter: Option<&str>,
    include_docs: bool,
    include_history: bool,
) -> RefClassHtmlDocs {
    static SUMMARY_DOCS_SEL: OnceLock<Selector> = OnceLock::new();
    static DESC_DOCS_SEL: OnceLock<Selector> = OnceLock::new();
    static HISTORY_LI_SEL: OnceLock<Selector> = OnceLock::new();
    static MEMBER_SECTION_SEL: OnceLock<Selector> = OnceLock::new();
    static DIV_DOCS_SEL: OnceLock<Selector> = OnceLock::new();
    static MEMBER_HISTORY_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(html);

    let summary_markdown = if include_docs {
        doc.select(sel("#summary > div.docs", &SUMMARY_DOCS_SEL))
            .next()
            .map(element_to_clean_markdown)
            .unwrap_or_default()
    } else {
        String::new()
    };

    let description_markdown = if include_docs {
        doc.select(sel("#description > div.docs", &DESC_DOCS_SEL))
            .next()
            .map(element_to_clean_markdown)
            .unwrap_or_default()
    } else {
        String::new()
    };

    let history = if include_history {
        doc.select(sel("#history > ul > li", &HISTORY_LI_SEL))
            .map(parse_history_li)
            .collect()
    } else {
        Vec::new()
    };

    let filter_lower = member_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let mut member_docs = Vec::new();
    if include_docs || include_history {
        for section in doc.select(sel(
            "#members section.set[id^=\"member-\"], #removed-members section.set[id^=\"member-\"]",
            &MEMBER_SECTION_SEL,
        )) {
            let Some(id_attr) = section.value().attr("id") else {
                continue;
            };
            let Some(member_name) = id_attr.strip_prefix("member-") else {
                continue;
            };

            if let Some(ref flt) = filter_lower
                && !member_name.to_ascii_lowercase().contains(flt.as_str())
            {
                continue;
            }

            let (docs_markdown, code_samples) = if include_docs {
                if let Some(docs_el) = section.select(sel("div.docs", &DIV_DOCS_SEL)).next() {
                    (
                        element_to_clean_markdown(docs_el),
                        extract_code_samples(docs_el),
                    )
                } else {
                    (String::new(), Vec::new())
                }
            } else {
                (String::new(), Vec::new())
            };

            let member_history = if include_history {
                section
                    .select(sel("details > ul.change-list > li", &MEMBER_HISTORY_SEL))
                    .map(parse_history_li)
                    .collect()
            } else {
                Vec::new()
            };

            if !docs_markdown.is_empty()
                || !code_samples.is_empty()
                || !member_history.is_empty()
                || filter_lower.is_some()
            {
                member_docs.push(RefMemberDocs {
                    member_name: member_name.to_owned(),
                    docs_markdown,
                    code_samples,
                    history: member_history,
                });
            }
        }
    }

    RefClassHtmlDocs {
        summary_markdown,
        description_markdown,
        history,
        member_docs,
    }
}

/// Parses an enum HTML page from `https://robloxapi.github.io/ref/enum/{Enum}.html`.
pub fn parse_enum_html(html: &str, include_docs: bool, include_history: bool) -> RefEnumHtmlDocs {
    static SUMMARY_DOCS_SEL: OnceLock<Selector> = OnceLock::new();
    static DESC_DOCS_SEL: OnceLock<Selector> = OnceLock::new();
    static HISTORY_LI_SEL: OnceLock<Selector> = OnceLock::new();
    static ROW_SEL: OnceLock<Selector> = OnceLock::new();
    static NAME_SEL: OnceLock<Selector> = OnceLock::new();
    static DESC_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(html);

    let summary_markdown = if include_docs {
        doc.select(sel("#summary > div.docs", &SUMMARY_DOCS_SEL))
            .next()
            .map(element_to_clean_markdown)
            .unwrap_or_default()
    } else {
        String::new()
    };

    let description_markdown = if include_docs {
        doc.select(sel("#description > div.docs", &DESC_DOCS_SEL))
            .next()
            .map(element_to_clean_markdown)
            .unwrap_or_default()
    } else {
        String::new()
    };

    let history = if include_history {
        doc.select(sel("#history > ul > li", &HISTORY_LI_SEL))
            .map(parse_history_li)
            .collect()
    } else {
        Vec::new()
    };

    let mut item_descriptions = BTreeMap::new();
    if include_docs {
        for row in doc.select(sel("#members-index tbody tr.set", &ROW_SEL)) {
            let name = row
                .select(sel("td.col-name", &NAME_SEL))
                .next()
                .map(|el| normalize_ws(&el.text().collect::<String>()))
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            if let Some(desc_el) = row.select(sel("td.col-desc", &DESC_SEL)).next() {
                let desc_md = element_to_clean_markdown(desc_el);
                if !desc_md.is_empty() {
                    item_descriptions.insert(name, desc_md);
                }
            }
        }
    }

    RefEnumHtmlDocs {
        summary_markdown,
        description_markdown,
        history,
        item_descriptions,
    }
}

fn is_known_entity_word(word: &str) -> bool {
    matches!(
        word,
        "Class" | "Property" | "Function" | "Event" | "Callback" | "Enum" | "EnumItem" | "Type"
    )
}

/// Parses `/ref/updates/index.xml` RSS feed into structured `RefUpdateEntry` items.
pub fn parse_updates_rss(xml: &str) -> AppResult<Vec<RefUpdateEntry>> {
    static LI_SEL: OnceLock<Selector> = OnceLock::new();
    static A_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| AppError::parse("updates/index.xml", e.to_string()))?;

    let mut entries = Vec::new();
    for item in doc.descendants().filter(|n| n.has_tag_name("item")) {
        let mut version = String::new();
        let mut permalink = String::new();
        let mut published_at = None;
        let mut summary = None;
        let mut encoded_html = None;

        for child in item.children().filter(|n| n.is_element()) {
            let text = child.text().map(str::trim).unwrap_or_default();
            match child.tag_name().name() {
                "title" => version = text.to_owned(),
                "link" => permalink = absolutize_ref_url(text),
                "pubDate" if !text.is_empty() => published_at = Some(text.to_owned()),
                "description" if !text.is_empty() => summary = Some(text.to_owned()),
                "encoded" if !text.is_empty() => encoded_html = Some(text.to_owned()),
                _ => {}
            }
        }

        let mut changes = Vec::new();
        if let Some(html_body) = encoded_html {
            let fragment = Html::parse_fragment(&html_body);
            for li in fragment.select(sel("li", &LI_SEL)) {
                let a_el = li.select(sel("a", &A_SEL)).next();
                let link = a_el
                    .and_then(|a| a.value().attr("href"))
                    .map(absolutize_ref_url);
                let text = normalize_ws(
                    &a_el
                        .map(|a| a.text().collect::<String>())
                        .unwrap_or_else(|| li.text().collect::<String>()),
                );
                if text.is_empty() {
                    continue;
                }
                let mut words = text.split_whitespace();
                let action = words.next().unwrap_or_default().to_owned();
                let entity = words
                    .next()
                    .filter(|w| is_known_entity_word(w))
                    .map(ToString::to_string);

                changes.push(RefUpdateChange {
                    action,
                    text,
                    entity,
                    field: None,
                    from: None,
                    to: None,
                    link,
                });
            }
        }

        let total_changes = changes.len();
        entries.push(RefUpdateEntry {
            version,
            published_at,
            summary,
            permalink,
            release_notes_url: None,
            total_changes,
            changes,
        });
    }

    Ok(entries)
}

fn collect_update_changes_from_ul(ul: ElementRef<'_>, out: &mut Vec<RefUpdateChange>) {
    for child in ul.children() {
        let Some(li) = ElementRef::wrap(child) else {
            continue;
        };
        if li.value().name() != "li" {
            continue;
        }

        let elem = li.value();
        let entity = elem.attr("data-entity").map(ToString::to_string);
        let field = elem.attr("data-field").map(ToString::to_string);
        let (from, to) = extract_own_diff_values(li);
        let link = extract_own_entity_link(li);

        let mut raw_text = String::new();
        collect_li_own_text(li, &mut raw_text);
        let text = normalize_ws(&raw_text);

        if !text.is_empty() {
            let action = text
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            out.push(RefUpdateChange {
                action,
                text,
                entity,
                field,
                from,
                to,
                link,
            });
        }

        for nested in li.children() {
            if let Some(nested_el) = ElementRef::wrap(nested)
                && nested_el.value().name() == "ul"
            {
                collect_update_changes_from_ul(nested_el, out);
            }
        }
    }
}

/// Parses `/ref/updates/index.html` or `/ref/updates/<YYYY>.html` into `Vec<RefUpdateEntry>`
/// including structured `from`/`to` diffs.
pub fn parse_updates_html(html: &str) -> Vec<RefUpdateEntry> {
    static UPDATE_SEL: OnceLock<Selector> = OnceLock::new();
    static FALLBACK_UPDATE_SEL: OnceLock<Selector> = OnceLock::new();
    static TIME_SEL: OnceLock<Selector> = OnceLock::new();
    static VERSION_SEL: OnceLock<Selector> = OnceLock::new();
    static PERMALINK_SEL: OnceLock<Selector> = OnceLock::new();
    static HUB_LINK_SEL: OnceLock<Selector> = OnceLock::new();
    static CHANGE_LIST_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(html);

    let mut sections: Vec<ElementRef<'_>> = doc
        .select(sel("ul#update-list > li > section.update", &UPDATE_SEL))
        .collect();
    if sections.is_empty() {
        sections = doc
            .select(sel("section.update", &FALLBACK_UPDATE_SEL))
            .collect();
    }

    let mut entries = Vec::with_capacity(sections.len());
    for sec in sections {
        let published_at = sec
            .select(sel("time[datetime]", &TIME_SEL))
            .next()
            .map(|t| {
                t.value()
                    .attr("datetime")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| normalize_ws(&t.text().collect::<String>()))
            });

        let version = sec
            .select(sel("span.version", &VERSION_SEL))
            .next()
            .map(|v| {
                v.text()
                    .collect::<String>()
                    .split_whitespace()
                    .collect::<String>()
            })
            .unwrap_or_default();

        let permalink = sec
            .select(sel("a.permalink", &PERMALINK_SEL))
            .next()
            .and_then(|a| a.value().attr("href"))
            .map(absolutize_ref_url)
            .unwrap_or_default();

        let release_notes_url = sec
            .select(sel("a.hub-link", &HUB_LINK_SEL))
            .next()
            .and_then(|a| a.value().attr("href"))
            .map(absolutize_ref_url);

        let mut changes = Vec::new();
        if let Some(ul) = sec.select(sel("ul.change-list", &CHANGE_LIST_SEL)).next() {
            collect_update_changes_from_ul(ul, &mut changes);
        }

        let total_changes = changes.len();
        entries.push(RefUpdateEntry {
            version,
            published_at,
            summary: None,
            permalink,
            release_notes_url,
            total_changes,
            changes,
        });
    }

    entries
}

/// Converts any arbitrary `https://robloxapi.github.io/ref/...` HTML page to clean Markdown
/// with Chroma line-number tables stripped.
pub fn convert_ref_html_to_markdown(html: &str) -> String {
    static CONTENT_SEL: OnceLock<Selector> = OnceLock::new();
    static MAIN_SEL: OnceLock<Selector> = OnceLock::new();
    static BODY_SEL: OnceLock<Selector> = OnceLock::new();

    let doc = Html::parse_document(html);
    let target = doc
        .select(sel("article#content", &CONTENT_SEL))
        .next()
        .or_else(|| doc.select(sel("main#root-main", &MAIN_SEL)).next())
        .or_else(|| doc.select(sel("body", &BODY_SEL)).next())
        .unwrap_or_else(|| doc.root_element());

    element_to_clean_markdown(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_chroma_code_blocks_without_line_numbers() {
        let html = r#"
        <article id=content>
          <section id=summary><div class=docs><p>Summary text.</p></div></section>
          <section id=members>
            <section id=member-AttributeChanged class=set>
              <div class=docs>
                <p>Fires when an attribute changes.</p>
                <div class="_chroma _light"><table class=_lntable><tbody><tr>
                  <td class=_lntd><pre class="_chroma _light"><span class=_lnt>1
</span><span class=_lnt>2
</span><span class=_lnt>3
</span></pre></td>
                  <td class=_lntd><pre class="_chroma _light"><code><span class=_line><span class=_cl><span class=_kd>local</span> <span class=_n>part</span> <span class=_o>=</span> <span class=_n>workspace.Part</span>
</span></span><span class=_line><span class=_cl><span class=_n>part.AttributeChanged</span><span class=_p>:</span><span class=_n>Connect</span><span class=_p>(</span><span class=_n>print</span><span class=_p>)</span>
</span></span></code></pre></td>
                </tr></tbody></table></div>
                <pre><code>print("plain sample")</code></pre>
              </div>
              <details>
                <summary><h4>History</h4></summary>
                <ul class="change-list">
                  <li data-entity=Event data-field=ThreadSafety>
                    <a class="history-tag changed" href=/ref/updates/2021.html#v1>462</a>
                    Change ThreadSafety of <a class="entity-link" href=/ref/class/Instance.html#member-AttributeChanged>AttributeChanged</a>
                    <span class=diff-values>
                      <span class=row-from><span class=col-label>from</span><span class=col-value><span class=api-none></span></span></span>
                      <span class=row-to><span class=col-label>to</span><span class=col-value>Unsafe</span></span>
                    </span>
                  </li>
                </ul>
              </details>
            </section>
          </section>
        </article>
        "#;

        let parsed = parse_class_html(html, Some("attributechanged"), true, true);
        assert_eq!(parsed.summary_markdown, "Summary text.");
        assert_eq!(parsed.member_docs.len(), 1);

        let m = &parsed.member_docs[0];
        assert_eq!(m.member_name, "AttributeChanged");
        assert_eq!(m.code_samples.len(), 2);
        assert_eq!(
            m.code_samples[0],
            "local part = workspace.Part\npart.AttributeChanged:Connect(print)"
        );
        assert_eq!(m.code_samples[1], "print(\"plain sample\")");

        // Markdown must include clean code and NOT a line-number table (`| 1`)
        assert!(m.docs_markdown.contains("local part = workspace.Part"));
        assert!(!m.docs_markdown.contains("| 1"));
        assert!(!m.docs_markdown.contains("_lntd"));

        // History diff
        assert_eq!(m.history.len(), 1);
        assert_eq!(m.history[0].entity.as_deref(), Some("Event"));
        assert_eq!(m.history[0].field.as_deref(), Some("ThreadSafety"));
        assert_eq!(m.history[0].from.as_deref(), Some("(none)"));
        assert_eq!(m.history[0].to.as_deref(), Some("Unsafe"));
        assert_eq!(
            m.history[0].update_url.as_deref(),
            Some("https://robloxapi.github.io/ref/updates/2021.html#v1")
        );

        let full_md = convert_ref_html_to_markdown(html);
        assert!(full_md.contains("local part = workspace.Part"));
        assert!(!full_md.contains("| 1"));
    }

    #[test]
    fn parses_updates_rss_feed() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
          <channel>
            <title>Roblox API Reference</title>
            <item>
              <title>v0.747.0.7471481</title>
              <link>https://robloxapi.github.io/ref/updates/2026.html#version-abc</link>
              <description>2 revisions to the API.</description>
              <pubDate>Mon, 09 Nov 2026 15:24:11 -0800</pubDate>
              <content:encoded><![CDATA[
                <ul>
                  <li><a href="/ref/updates/2026.html#version-abc-0">Change Class AnimatedImageService</a></li>
                  <li><a href="/ref/updates/2026.html#version-abc-1">Add Property Part.EnableFoo</a></li>
                </ul>
              ]]></content:encoded>
            </item>
          </channel>
        </rss>"#;

        let updates = parse_updates_rss(xml).expect("RSS should parse");
        assert_eq!(updates.len(), 1);
        let u = &updates[0];
        assert_eq!(u.version, "v0.747.0.7471481");
        assert_eq!(
            u.published_at.as_deref(),
            Some("Mon, 09 Nov 2026 15:24:11 -0800")
        );
        assert_eq!(u.summary.as_deref(), Some("2 revisions to the API."));
        assert_eq!(u.total_changes, 2);
        assert_eq!(u.changes[0].action, "Change");
        assert_eq!(u.changes[0].entity.as_deref(), Some("Class"));
        assert_eq!(
            u.changes[0].link.as_deref(),
            Some("https://robloxapi.github.io/ref/updates/2026.html#version-abc-0")
        );
        assert_eq!(u.changes[1].action, "Add");
        assert_eq!(u.changes[1].entity.as_deref(), Some("Property"));
    }

    #[test]
    fn parses_updates_html_with_diffs_and_nested_items() {
        let html = r#"
        <ul id=update-list>
          <li>
            <section id=version-123 class=update>
              <span class=change-list-toggle>
                <time datetime="2026-11-09 15:24:11-0800">2026-11-09 15:24</time>
                (<span class=version><span class=prefix>v</span><span class=gen>0</span><span class=sep>.</span><span class=ver>747</span></span>)
              </span>
              <a class=permalink href=/ref/updates/2026.html#version-123><span class=guid>version-123</span></a>
              <a class="entity-link hub-link" href=https://create.roblox.com/docs/release-notes/release-notes-747>Release notes</a>
              <ul class=change-list>
                <li data-entity=Class data-field=Tags>Change Tags of <a class="entity-link deco" href=/ref/class/Part.html>Part</a>
                  <span class=diff-values>
                    <span class=row-from><span class=col-label>from</span><span class=col-value>[NotCreatable]</span></span>
                    <span class=row-to><span class=col-label>to</span><span class=col-value>[NotCreatable, Service]</span></span>
                  </span>
                </li>
                <li data-entity=Class>Add <a class="entity-link deco" href=/ref/class/AudioStreamReader.html>AudioStreamReader</a>
                  <ul>
                    <li data-entity=Property>Add <a class="entity-link deco" href=/ref/class/AudioStreamReader.html#member-Layout>Layout</a></li>
                  </ul>
                </li>
              </ul>
            </section>
          </li>
        </ul>
        "#;

        let updates = parse_updates_html(html);
        assert_eq!(updates.len(), 1);
        let u = &updates[0];
        assert_eq!(u.version, "v0.747");
        assert_eq!(u.published_at.as_deref(), Some("2026-11-09 15:24:11-0800"));
        assert_eq!(
            u.permalink,
            "https://robloxapi.github.io/ref/updates/2026.html#version-123"
        );
        assert_eq!(
            u.release_notes_url.as_deref(),
            Some("https://create.roblox.com/docs/release-notes/release-notes-747")
        );
        assert_eq!(u.total_changes, 3);

        assert_eq!(u.changes[0].action, "Change");
        assert_eq!(u.changes[0].entity.as_deref(), Some("Class"));
        assert_eq!(u.changes[0].field.as_deref(), Some("Tags"));
        assert_eq!(u.changes[0].from.as_deref(), Some("[NotCreatable]"));
        assert_eq!(u.changes[0].to.as_deref(), Some("[NotCreatable, Service]"));
        assert_eq!(
            u.changes[0].link.as_deref(),
            Some("https://robloxapi.github.io/ref/class/Part.html")
        );

        // Parent class add does NOT swallow nested child text
        assert_eq!(u.changes[1].text, "Add AudioStreamReader");
        assert_eq!(u.changes[2].text, "Add Layout");
        assert_eq!(
            u.changes[2].link.as_deref(),
            Some("https://robloxapi.github.io/ref/class/AudioStreamReader.html#member-Layout")
        );
    }
}
