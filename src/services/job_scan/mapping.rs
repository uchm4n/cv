use std::collections::BTreeMap;
use std::ops::Range;

use ego_tree::NodeRef;
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use scraper::{Html, Node, Selector};
use serde_json::Value;
use url::Url;

use crate::models::{FieldMapping, MappingField, MetadataDisplay, SourceKind, SourceMapping};
use crate::services::job_scan::ai::ExtractedJob;
use crate::services::job_scan::fetch::SKIPPED;
use crate::support::rich_text::sanitize_description_html;

const VOID_ELEMENTS: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr",
];

pub fn detect_kind(content_type: &str, body: &str) -> SourceKind {
    let content_type = content_type.to_ascii_lowercase();
    if content_type.contains("json") {
        return SourceKind::Json;
    }
    if content_type.contains("xml") {
        return SourceKind::Xml;
    }

    let trimmed = body.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return SourceKind::Json;
    }

    let bytes = trimmed.as_bytes();
    let starts_xml_decl = bytes.get(..5).is_some_and(|head| head.eq_ignore_ascii_case(b"<?xml"));
    if starts_xml_decl || contains_ci(bytes, b"<rss") || contains_ci(bytes, b"<feed") {
        return SourceKind::Xml;
    }

    SourceKind::Html
}

fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

pub type MappedJob = ExtractedJob<Vec<String>>;

pub fn replay(mapping: &SourceMapping, raw: &str, base_url: &Url) -> Vec<MappedJob> {
    let mut jobs = match mapping.kind {
        SourceKind::Json => replay_json(mapping, raw),
        SourceKind::Html => replay_html(mapping, raw),
        SourceKind::Xml => replay_xml(mapping, raw),
    };

    for job in &mut jobs {
        resolve_url(job, base_url);
    }

    jobs
}

/// Promote `description`/`salary` accidentally placed in `metadata` into the
/// standard fields, where consumers (cards, guardrail checks) look for them.
pub fn normalize_mapping(mapping: &mut SourceMapping) {
    for (field, key) in [
        (MappingField::Description, "description"),
        (MappingField::Salary, "salary"),
    ] {
        if !mapping.fields.contains_key(&field)
            && let Some(field_mapping) = mapping.metadata.remove(key)
        {
            mapping.fields.insert(field, field_mapping);
        }
    }
}

/// Names of internal payload fields that a custom key would collide with.
const RESERVED_METADATA_KEYS: [&str; 3] = ["page_type", "raw_text", "description_html"];

/// Custom metadata keys that collide with internal payload fields or standard
/// mapping fields. Legacy stored mappings were never validated, so replay,
/// insert, refresh and evaluation must filter them too.
pub fn is_reserved_metadata_key(key: &str) -> bool {
    RESERVED_METADATA_KEYS.contains(&key) || serde_json::from_value::<MappingField>(serde_json::json!(key)).is_ok()
}

/// Check a mapping posted from the field picker before it is previewed or
/// saved. Legacy `description`/`salary` custom keys are promoted first, so
/// they are judged as the standard fields they become.
pub fn validate_picked_mapping(mapping: &mut SourceMapping) -> Result<(), String> {
    normalize_mapping(mapping);

    for field in mapping.fields.values() {
        if field.children || field.display != MetadataDisplay::Comma {
            return Err("Child elements and display options apply to custom keys only, not to standard fields.".into());
        }
    }

    for (key, field) in &mapping.metadata {
        if !is_valid_metadata_key(key) {
            return Err(format!(
                "Invalid custom key \"{key}\": use lowercase letters, digits and underscores, starting with a letter."
            ));
        }
        if is_reserved_metadata_key(key) {
            return Err(format!(
                "\"{key}\" is already used by a standard or internal field. Choose another key."
            ));
        }
        if field.children && mapping.kind != SourceKind::Html {
            return Err("Child elements can be picked on HTML pages only.".into());
        }
        if field.children && (field.many || field.attr.is_some()) {
            return Err("Child elements cannot be combined with all matches or an attribute.".into());
        }
    }

    Ok(())
}

fn is_valid_metadata_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

const DESCRIPTION_MIN_CHARS: usize = 120;
const DESCRIPTION_HINTS: [&str; 5] = ["clamp", "desc", "snippet", "body", "detail"];

/// Deterministically ground the `description` field in the actual DOM: find
/// the element carrying each item's descriptive text (longest block, hints
/// like `clamp`/`desc` class names preferred), derive a stable selector from
/// it (data-test attribute, else tag + classes), and verify the selector
/// extracts substantial text from most items. Replaces a missing or
/// non-matching description selector. HTML mappings only.
pub fn ground_description(mapping: &mut SourceMapping, raw: &str) -> Option<String> {
    if mapping.kind != SourceKind::Html {
        return None;
    }

    let list_selector = Selector::parse(&mapping.list).ok()?;
    let document = Html::parse_document(raw);
    let items: Vec<_> = document.select(&list_selector).take(10).collect();
    if items.is_empty() {
        return None;
    }

    let title_selector = mapping
        .fields
        .get(&MappingField::Title)
        .and_then(|fm| Selector::parse(&fm.select).ok());

    let mut selectors: Vec<String> = Vec::new();
    for item in &items {
        // Exclude the title element, its subtree, and its ancestors (layout
        // wrappers that merely contain the title) from candidacy.
        let mut excluded: std::collections::HashSet<ego_tree::NodeId> = std::collections::HashSet::new();
        if let Some(selector) = &title_selector {
            let titles: Vec<_> = if selector.matches(item) {
                vec![*item]
            } else {
                item.select(selector).collect()
            };
            for title in titles {
                for node in title.descendants() {
                    excluded.insert(node.id());
                }
                for ancestor in title.ancestors() {
                    excluded.insert(ancestor.id());
                    if ancestor.id() == item.id() {
                        break;
                    }
                }
            }
        }

        let mut best: Option<(bool, usize, NodeRef<'_, Node>)> = None;
        let mut stack: Vec<NodeRef<'_, Node>> = item.children().rev().collect();
        while let Some(node) = stack.pop() {
            stack.extend(node.children().rev());
            let Node::Element(element) = node.value() else {
                continue;
            };
            if excluded.contains(&node.id()) {
                continue;
            }

            let text: String = node
                .descendants()
                .filter_map(|child| match child.value() {
                    Node::Text(text) => Some(text.as_ref()),
                    _ => None,
                })
                .collect::<Vec<&str>>()
                .join(" ");
            let len = text.split_whitespace().count();
            let collapsed_len = text.split_whitespace().map(str::len).sum::<usize>() + len.saturating_sub(1);
            if collapsed_len < DESCRIPTION_MIN_CHARS {
                continue;
            }

            let hint = DESCRIPTION_HINTS.iter().any(|hint| {
                element
                    .attr("class")
                    .is_some_and(|class| class.to_ascii_lowercase().contains(hint))
                    || element
                        .attr("data-test")
                        .is_some_and(|test| test.to_ascii_lowercase().contains(hint))
            });

            if best.is_none_or(|(best_hint, best_len, _)| (hint, collapsed_len) > (best_hint, best_len)) {
                best = Some((hint, collapsed_len, node));
            }
        }

        if let Some((_, _, element)) = best
            && let Some(selector) = selector_for_element(element)
        {
            selectors.push(selector);
        }
    }

    if selectors.len() * 2 < items.len() {
        return None;
    }

    let mut counts: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for selector in &selectors {
        *counts.entry(selector.as_str()).or_default() += 1;
    }
    let (selector, _) = counts.into_iter().max_by_key(|(_, count)| *count)?;
    let selector = selector.to_string();

    mapping.fields.insert(
        MappingField::Description,
        FieldMapping {
            select: selector.clone(),
            attr: None,
            many: false,
            index: 0,
            children: false,
            display: MetadataDisplay::Comma,
        },
    );

    Some(selector)
}

fn selector_for_element(element: NodeRef<'_, Node>) -> Option<String> {
    let Node::Element(element) = element.value() else {
        return None;
    };

    if let Some(test) = element.attr("data-test") {
        let safe: String = test
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !safe.is_empty() {
            return Some(format!("[data-test=\"{safe}\"]"));
        }
    }

    let classes: Vec<&str> = element
        .attr("class")
        .map(|class| class.split_whitespace().collect())
        .unwrap_or_default();
    if classes.is_empty() {
        return None;
    }

    Some(format!("{}.{}", element.name(), classes.join(".")))
}

// Change detection only, not security.
pub fn body_hash(body: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in body.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }

    format!("{hash:016x}")
}

fn clean(value: Option<String>) -> Option<String> {
    let value = value?.trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn empty_job() -> MappedJob {
    MappedJob {
        url: None,
        title: None,
        company: None,
        location: None,
        description: None,
        employment_type: None,
        salary: None,
        posted_at: None,
        apply_url: None,
        metadata: BTreeMap::new(),
        description_html: None,
    }
}

fn assign_metadata(job: &mut MappedJob, key: &str, values: Vec<String>) {
    if is_reserved_metadata_key(key) {
        return;
    }
    let values: Vec<_> = values
        .into_iter()
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| !value.is_empty())
        .collect();
    if !values.is_empty() {
        job.metadata.insert(key.to_string(), values);
    }
}

fn assign(job: &mut MappedJob, field: MappingField, value: Option<String>) {
    let value = clean(value);
    match field {
        MappingField::Title => job.title = value,
        MappingField::Url => job.url = value,
        MappingField::Company => job.company = value,
        MappingField::Location => job.location = value,
        MappingField::Description => job.description = value,
        MappingField::EmploymentType => job.employment_type = value,
        MappingField::Salary => job.salary = value,
        MappingField::PostedAt => job.posted_at = value,
        MappingField::ApplyUrl => job.apply_url = value,
    }
}

fn resolve_url(job: &mut MappedJob, base_url: &Url) {
    resolve_against(&mut job.url, base_url);
    resolve_against(&mut job.apply_url, base_url);
}

fn resolve_against(value: &mut Option<String>, base_url: &Url) {
    if let Some(url) = value.clone()
        && let Ok(resolved) = base_url.join(&url)
    {
        *value = Some(resolved.to_string());
    }
}

// --- JSON ---

fn pointer_get<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer.is_empty() {
        return Some(root);
    }
    if !pointer.starts_with('/') {
        return None;
    }

    let mut current = root;
    for segment in pointer.split('/').skip(1) {
        let key = segment.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(object) => object.get(&key)?,
            Value::Array(array) => array.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }

    Some(current)
}

fn json_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn json_values(item: &Value, field: &FieldMapping) -> Vec<String> {
    match pointer_get(item, &field.select) {
        Some(Value::Array(items)) if field.many => items.iter().filter_map(json_string).collect(),
        other => other.and_then(json_string).into_iter().collect(),
    }
}

fn replay_json(mapping: &SourceMapping, raw: &str) -> Vec<MappedJob> {
    let Ok(root) = serde_json::from_str::<Value>(raw) else {
        return vec![];
    };
    let Some(Value::Array(items)) = pointer_get(&root, &mapping.list) else {
        return vec![];
    };

    items
        .iter()
        .map(|item| {
            let mut job = empty_job();
            for (field, field_mapping) in &mapping.fields {
                assign(&mut job, *field, Some(json_values(item, field_mapping).join(", ")));
            }
            for (key, field_mapping) in &mapping.metadata {
                assign_metadata(&mut job, key, json_values(item, field_mapping));
            }

            job
        })
        .collect()
}

// --- HTML ---

fn replay_html(mapping: &SourceMapping, raw: &str) -> Vec<MappedJob> {
    let Ok(list_selector) = Selector::parse(&mapping.list) else {
        return vec![];
    };
    let document = Html::parse_document(raw);

    document
        .select(&list_selector)
        .map(|item| {
            let mut job = empty_job();
            for (field, field_mapping) in &mapping.fields {
                let values = html_values(item, *field, field_mapping);
                assign(&mut job, *field, Some(values.join(", ")));
                if *field == MappingField::Description && field_mapping.attr.is_none() {
                    job.description_html = html_field_markup(item, field_mapping);
                }
            }
            for (key, field_mapping) in &mapping.metadata {
                assign_metadata(&mut job, key, html_values(item, MappingField::Title, field_mapping));
            }

            job
        })
        .collect()
}

const BLOCK_TAGS: [&str; 16] = [
    "p",
    "div",
    "li",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "ul",
    "ol",
    "blockquote",
    "pre",
    "header",
];

pub(super) enum TextMode {
    Replay,
    Structured,
}

/// Block boundaries become line breaks, list items get bullets. Replay
/// retains its historical spacing between individual text nodes.
pub(super) fn formatted_text_of(element: scraper::ElementRef<'_>, mode: TextMode) -> String {
    enum Work<'a> {
        Node(NodeRef<'a, Node>),
        Break(&'a str),
    }

    let skipped: &[&str] = match mode {
        TextMode::Replay => &["script", "style", "noscript", "template", "svg"],
        TextMode::Structured => &SKIPPED,
    };
    let structured = matches!(mode, TextMode::Structured);
    let mut pending_bullet = false;
    let mut pre_depth = 0;
    let mut out = String::new();
    let mut pre_ranges: Vec<Range<usize>> = Vec::new();
    let mut stack = vec![Work::Node(*element)];
    while let Some(work) = stack.pop() {
        match work {
            Work::Break(name) => {
                if name == "li" {
                    pending_bullet = false;
                } else if name == "pre" {
                    pre_depth -= 1;
                }
                out.push('\n');
            }
            Work::Node(node) => match node.value() {
                Node::Text(text) if structured => {
                    if pending_bullet && !text.trim().is_empty() {
                        out.push_str("• ");
                        pending_bullet = false;
                    }
                    if pre_depth > 0 {
                        let start = out.len();
                        out.push_str(text);
                        pre_ranges.push(start..out.len());
                    } else {
                        out.extend(text.chars().map(|ch| if ch == '\n' { ' ' } else { ch }));
                    }
                }
                Node::Text(text) => {
                    out.push_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
                    out.push(' ');
                }
                Node::Element(el) => {
                    let name = el.name();
                    if skipped.contains(&name) {
                        continue;
                    }
                    if name == "br" {
                        out.push('\n');
                    } else {
                        let block = BLOCK_TAGS.contains(&name) || (structured && matches!(name, "main" | "td" | "th"));
                        if block {
                            out.push('\n');
                            stack.push(Work::Break(name));
                        }
                        if name == "pre" {
                            pre_depth += 1;
                        } else if name == "li" && structured {
                            pending_bullet = true;
                        } else if name == "li" {
                            out.push_str("\n• ");
                        }
                        stack.extend(node.children().rev().map(Work::Node));
                    }
                }
                _ => stack.extend(node.children().rev().map(Work::Node)),
            },
        }
    }

    match mode {
        TextMode::Replay => out
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        TextMode::Structured => structured_lines(&out, &pre_ranges).join("\n"),
    }
}

fn structured_lines(out: &str, pre_ranges: &[Range<usize>]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, ch) in out.char_indices() {
        if ch == '\n' {
            push_structured_line(&mut lines, &out[start..index], start, pre_ranges);
            start = index + 1;
        }
    }
    push_structured_line(&mut lines, &out[start..], start, pre_ranges);
    lines
}

fn push_structured_line(lines: &mut Vec<String>, raw: &str, offset: usize, pre_ranges: &[Range<usize>]) {
    let has_pre = pre_ranges
        .iter()
        .any(|range| range.start < offset + raw.len() && range.end > offset);
    if !has_pre {
        let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if !line.is_empty() {
            lines.push(line);
        }
        return;
    }

    let mut line = String::new();
    let mut pending_space = false;
    for (index, ch) in raw.char_indices() {
        let absolute = offset + index;
        let preformatted = pre_ranges.iter().any(|range| range.contains(&absolute));
        if preformatted {
            if pending_space && !line.is_empty() {
                line.push(' ');
            }
            pending_space = false;
            line.push(ch);
        } else if ch.is_whitespace() {
            if !line.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                line.push(' ');
                pending_space = false;
            }
            line.push(ch);
        }
    }
    if !line.trim().is_empty() {
        lines.push(line);
    }
}

fn html_element_value(
    element: scraper::ElementRef<'_>,
    field: MappingField,
    field_mapping: &FieldMapping,
) -> Option<String> {
    if let Some(attr) = &field_mapping.attr {
        element.attr(attr.strip_prefix('@').unwrap_or(attr)).map(str::to_string)
    } else if field == MappingField::Description {
        Some(formatted_text_of(element, TextMode::Replay))
    } else {
        let text: String = element.text().collect();
        Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// Inner HTML of the element a field resolves to (index-aware), for capturing
/// the description's own markup alongside its text.
fn html_field_markup<'a>(item: scraper::ElementRef<'a>, field_mapping: &FieldMapping) -> Option<String> {
    let selector = Selector::parse(&field_mapping.select).ok()?;
    let element: scraper::ElementRef<'a> = if selector.matches(&item) {
        item
    } else {
        item.select(&selector).nth(field_mapping.index)?
    };

    let html = sanitize_description_html(&element.inner_html());
    (!html.trim().is_empty()).then_some(html)
}

fn html_values(item: scraper::ElementRef<'_>, field: MappingField, field_mapping: &FieldMapping) -> Vec<String> {
    let Ok(selector) = Selector::parse(&field_mapping.select) else {
        return vec![];
    };
    let elements = if selector.matches(&item) {
        vec![item]
    } else {
        item.select(&selector).collect()
    };
    if field_mapping.many {
        return elements
            .into_iter()
            .filter_map(|element| clean(html_element_value(element, field, field_mapping)))
            .collect();
    }
    let Some(&element) = elements.get(field_mapping.index) else {
        return vec![];
    };
    if field_mapping.children {
        return element.child_elements().map(child_text).collect();
    }
    html_element_value(element, field, field_mapping).into_iter().collect()
}

fn child_text(element: scraper::ElementRef<'_>) -> String {
    let mut text = String::new();
    let mut stack = vec![*element];
    while let Some(node) = stack.pop() {
        match node.value() {
            Node::Text(value) => text.push_str(value),
            Node::Element(el) if matches!(el.name(), "script" | "style" | "template" | "noscript") => continue,
            _ => stack.extend(node.children().rev()),
        }
    }
    text
}

// --- XML ---

fn path_segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| segment.rsplit(':').next().unwrap_or(segment).to_string())
        .collect()
}

fn attr_name(attr: &str) -> &str {
    attr.strip_prefix('@').unwrap_or(attr)
}

fn attr_value<'a>(event: &quick_xml::events::BytesStart<'a>, name: &str) -> Option<String> {
    event.attributes().flatten().find_map(|attr| {
        (attr.key.local_name().into_inner() == name).then(|| {
            attr.normalized_value(XmlVersion::Implicit1_0)
                .map(|value| value.into_owned())
                .unwrap_or_else(|_| attr.value.into_owned())
        })
    })
}

fn entity_text(reference: &str) -> Option<String> {
    match reference {
        "amp" => Some("&".into()),
        "lt" => Some("<".into()),
        "gt" => Some(">".into()),
        "quot" => Some("\"".into()),
        "apos" => Some("'".into()),
        _ => {
            let code = reference
                .strip_prefix("#x")
                .and_then(|hex| u32::from_str_radix(hex, 16).ok());
            let code = code.or_else(|| reference.strip_prefix('#').and_then(|dec| dec.parse().ok()));
            code.and_then(char::from_u32).map(|c| c.to_string())
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum XmlKey {
    Field(MappingField),
    Meta(String),
}

fn xml_commit(item: &mut BTreeMap<XmlKey, Vec<String>>, key: XmlKey, value: String) {
    item.entry(key).or_default().push(value);
}

fn replay_xml(mapping: &SourceMapping, raw: &str) -> Vec<MappedJob> {
    let list_path = path_segments(&mapping.list);
    if list_path.is_empty() {
        return vec![];
    }
    let mut specs: Vec<(XmlKey, Vec<String>, Option<String>)> = mapping
        .fields
        .iter()
        .map(|(field, fm)| {
            (
                XmlKey::Field(*field),
                path_segments(&fm.select),
                fm.attr.as_deref().map(|attr| attr_name(attr).to_string()),
            )
        })
        .collect();
    specs.extend(mapping.metadata.iter().map(|(key, fm)| {
        (
            XmlKey::Meta(key.clone()),
            path_segments(&fm.select),
            fm.attr.as_deref().map(|attr| attr_name(attr).to_string()),
        )
    }));

    let mut reader = Reader::from_str(raw);
    let mut stack: Vec<String> = Vec::new();
    let mut current: Option<BTreeMap<XmlKey, Vec<String>>> = None;
    // Text buffers for open field elements: (key, element path, text so far).
    let mut buffers: Vec<(XmlKey, Vec<String>, String)> = Vec::new();
    let mut jobs: Vec<MappedJob> = Vec::new();

    loop {
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(_) => return vec![],
        };

        match event {
            Event::Start(e) => {
                stack.push(e.name().local_name().into_inner().to_string());
                if current.is_none() && stack == list_path {
                    current = Some(BTreeMap::new());
                } else if current.is_some() {
                    // Buffer text of matching field elements; flush on their End.
                    let mut new_buffers = Vec::new();
                    for (key, segments, attr) in &specs {
                        if stack.len() < list_path.len() || stack[list_path.len()..] != segments[..] {
                            continue;
                        }
                        match attr {
                            Some(attr) => {
                                if let Some(value) = attr_value(&e, attr) {
                                    let item = current.as_mut().expect("checked above");
                                    xml_commit(item, key.clone(), value);
                                }
                            }
                            None => new_buffers.push((key.clone(), stack.clone(), String::new())),
                        }
                    }
                    buffers.extend(new_buffers);
                }
            }
            Event::Empty(e) => {
                let mut path = stack.clone();
                path.push(e.name().local_name().into_inner().to_string());
                if current.is_none() && path == list_path {
                    jobs.push(empty_job());
                } else if let Some(item) = &mut current {
                    for (key, segments, attr) in &specs {
                        if path.get(list_path.len()..) != Some(segments.as_slice()) {
                            continue;
                        }
                        let value = match attr {
                            Some(attr) => attr_value(&e, attr),
                            None if matches!(key, XmlKey::Meta(_)) => Some(String::new()),
                            None => None,
                        };
                        if let Some(value) = value {
                            xml_commit(item, key.clone(), value);
                        }
                    }
                }
            }
            Event::Text(e) => {
                if current.is_some() {
                    let text = e.xml_content(XmlVersion::Implicit1_0).into_owned();
                    for (_, path, buffer) in &mut buffers {
                        if *path == stack {
                            buffer.push_str(&text);
                        }
                    }
                }
            }
            Event::CData(e) => {
                if current.is_some() {
                    let text = e.xml_content(XmlVersion::Implicit1_0).into_owned();
                    for (_, path, buffer) in &mut buffers {
                        if *path == stack {
                            buffer.push_str(&text);
                        }
                    }
                }
            }
            Event::GeneralRef(e) => {
                if current.is_some()
                    && let Some(text) = entity_text(e.as_ref())
                {
                    for (_, path, buffer) in &mut buffers {
                        if *path == stack {
                            buffer.push_str(&text);
                        }
                    }
                }
            }
            Event::End(_) => {
                // Flush buffers of the element being closed (innermost first).
                while let Some((_key, path, _)) = buffers.last() {
                    if *path != stack {
                        break;
                    }
                    let (key, _, text) = buffers.pop().expect("last checked");
                    if let Some(item) = &mut current {
                        xml_commit(item, key, text);
                    }
                }

                if stack == list_path
                    && let Some(item) = current.take()
                {
                    let mut job = empty_job();
                    for (key, mut values) in item {
                        match key {
                            XmlKey::Field(field) => {
                                let spec = &mapping.fields[&field];
                                let value = if spec.many {
                                    Some(values.join(", "))
                                } else if spec.attr.is_some() {
                                    values.pop()
                                } else {
                                    Some(values.concat())
                                };
                                assign(&mut job, field, value);
                            }
                            XmlKey::Meta(name) => {
                                if !mapping.metadata[&name].many {
                                    values.truncate(1);
                                }
                                assign_metadata(&mut job, &name, values);
                            }
                        }
                    }
                    jobs.push(job);
                }
                stack.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }

    jobs
}

// --- HTML sample serialization ---

fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_attr(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            _ => out.push(ch),
        }
    }
}

const PICKER_SCRIPT: &str = include_str!("picker.js");

const SNAPSHOT_SKIP: [&str; 4] = ["script", "iframe", "object", "embed"];
const REWRITE_ATTRS: [&str; 6] = ["href", "src", "action", "poster", "cite", "data-src"];

/// Render a fetched page as a static snapshot for the visual field picker:
/// page scripts and handler attributes stripped, relative URLs absolutized
/// against the final URL, and the picker script injected before `</body>`.
/// The caller serves this inside a sandboxed iframe.
pub fn picker_html_snapshot(raw: &str, final_url: &Url) -> String {
    let document = Html::parse_document(raw);
    let mut out = String::from("<!DOCTYPE html>\n");
    serialize_snapshot_node(*document.root_element(), final_url, &mut out);

    let script = format!("<script>{PICKER_SCRIPT}</script>");
    match out.rfind("</body>") {
        Some(pos) => out.insert_str(pos, &script),
        None => out.push_str(&script),
    }

    out
}

fn rewrite_snapshot_url(value: &str, base: &Url) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return value.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    const KEEP: [&str; 9] = [
        "http://",
        "https://",
        "//",
        "mailto:",
        "tel:",
        "data:",
        "javascript:",
        "about:",
        "blob:",
    ];
    if KEEP.iter().any(|prefix| lower.starts_with(prefix)) {
        return value.to_string();
    }

    base.join(trimmed)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| value.to_string())
}

fn serialize_snapshot_node(root: NodeRef<'_, Node>, base: &Url, out: &mut String) {
    enum Work<'a> {
        Node(NodeRef<'a, Node>),
        Close(&'a str),
    }

    let mut stack = vec![Work::Node(root)];
    while let Some(work) = stack.pop() {
        match work {
            Work::Close(name) => {
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
            Work::Node(node) => match node.value() {
                Node::Text(text) => escape_text(text, out),
                Node::Element(element) => {
                    if SNAPSHOT_SKIP.contains(&element.name()) {
                        continue;
                    }

                    out.push('<');
                    out.push_str(element.name());
                    for (name, value) in element.attrs() {
                        let attr_name: &str = name;
                        if attr_name.starts_with("on") || attr_name == "srcdoc" {
                            continue;
                        }
                        let value = if REWRITE_ATTRS.contains(&attr_name) {
                            rewrite_snapshot_url(value, base)
                        } else {
                            value.to_string()
                        };
                        out.push(' ');
                        out.push_str(attr_name);
                        out.push_str("=\"");
                        escape_attr(&value, out);
                        out.push('"');
                    }
                    out.push('>');

                    if !VOID_ELEMENTS.contains(&element.name()) {
                        stack.push(Work::Close(element.name()));
                        let children: Vec<_> = node.children().collect();
                        for child in children.into_iter().rev() {
                            stack.push(Work::Node(child));
                        }
                    }
                }
                _ => {
                    let children: Vec<_> = node.children().collect();
                    for child in children.into_iter().rev() {
                        stack.push(Work::Node(child));
                    }
                }
            },
        }
    }
}

/// Split a captured description into (plain formatted text, sanitized HTML).
/// HTML-replay captures carry `description_html` already sanitized; JSON/XML
/// descriptions that embed markup get sanitized and text-extracted here.
pub fn split_description_html(
    description: Option<String>,
    description_html: Option<String>,
) -> (Option<String>, Option<String>) {
    if let Some(html) = description_html.filter(|html| !html.trim().is_empty()) {
        return (description, Some(html));
    }

    let Some(text) = description else {
        return (None, None);
    };

    if looks_like_html(&text) {
        let html = sanitize_description_html(&text);
        let formatted = html_to_formatted_text(&text);

        return (
            (!formatted.trim().is_empty()).then_some(formatted),
            (!html.trim().is_empty()).then_some(html),
        );
    }

    (Some(text), None)
}

fn looks_like_html(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes
        .windows(2)
        .any(|pair| pair[0] == b'<' && (pair[1].is_ascii_alphabetic() || pair[1] == b'/'))
}

fn html_to_formatted_text(html: &str) -> String {
    let document = Html::parse_document(&format!("<html><body>{html}</body></html>"));
    let Some(body) = Selector::parse("body")
        .ok()
        .and_then(|selector| document.select(&selector).next())
    else {
        return String::new();
    };

    formatted_text_of(body, TextMode::Replay)
}
