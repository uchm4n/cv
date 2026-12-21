use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::models::{JobPayload, KnowledgeTopic, KnowledgeTopicAlias, TopicStatus};

use super::{Catalog, key};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    Description,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mention {
    pub topic_id: i64,
    pub field: Field,
    pub span: Range<usize>,
    pub version: Option<String>,
    pub heading: Option<Range<usize>>,
    pub clause: Range<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct Candidate {
    tokens: Vec<String>,
    spelling: String,
    topic_id: i64,
    versionable: bool,
    case_sensitive: bool,
}

pub(super) type Index = HashMap<String, Vec<Candidate>>;

fn normalize_spelling(text: &str) -> String {
    text.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn build_index(aliases: &[KnowledgeTopicAlias], topics: &HashMap<i64, KnowledgeTopic>) -> Index {
    let mut index: Index = HashMap::new();
    for alias in aliases {
        let Some(topic) = topics.get(&alias.topic_id) else {
            continue;
        };
        if topic.status == TopicStatus::Dismissed || topic.archived_at.is_some() {
            continue;
        }
        let tokens: Vec<String> = alias.key.split_whitespace().map(str::to_string).collect();
        let Some(first) = tokens.first() else {
            continue;
        };
        index.entry(first.clone()).or_default().push(Candidate {
            tokens,
            spelling: normalize_spelling(&alias.spelling),
            topic_id: alias.topic_id,
            versionable: topic.recognize_versions,
            case_sensitive: topic.case_sensitive,
        });
    }
    for candidates in index.values_mut() {
        candidates.sort_by(|a, b| {
            let a_len: usize = a.tokens.iter().map(String::len).sum();
            let b_len: usize = b.tokens.iter().map(String::len).sum();
            b.tokens.len().cmp(&a.tokens.len()).then_with(|| b_len.cmp(&a_len))
        });
    }
    index
}

#[derive(Debug)]
struct Token {
    start: usize,
    end: usize,
    key: String,
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || is_combining_mark(ch)
}

fn is_separator(ch: char) -> bool {
    matches!(ch, '/' | '+' | '#')
}

/// Whether a configured spelling can ever be produced by the tokenizer.
pub(crate) fn tokenizable_spelling(spelling: &str) -> bool {
    let normalized = key(spelling);
    let mut tokens = 0;
    for token in normalized.split_whitespace() {
        tokens += 1;
        let chars: Vec<char> = token.chars().collect();
        let Some(&first) = chars.first() else {
            return false;
        };
        let next_is_word = chars.get(1).is_some_and(|ch| is_word(*ch));
        if !is_word(first) && !(first == '.' && next_is_word) {
            return false;
        }
        for (index, ch) in chars.iter().enumerate().skip(1) {
            let next_is_word = chars.get(index + 1).is_some_and(|ch| is_word(*ch));
            let continues = is_word(*ch) || matches!(*ch, '+' | '#') || (matches!(*ch, '.' | '/') && next_is_word);
            if !continues {
                return false;
            }
        }
    }
    tokens > 0
}

fn tokenize(text: &str, index: &Index) -> Vec<Token> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let (start, ch) = chars[at];
        let next_is_word = chars.get(at + 1).is_some_and(|(_, next)| is_word(*next));
        if !is_word(ch) && !(ch == '.' && next_is_word) {
            at += 1;
            continue;
        }
        at += 1;
        while at < chars.len() {
            let current = chars[at].1;
            let continues = is_word(current)
                || current == '+'
                || current == '#'
                || ((current == '.' || current == '/') && chars.get(at + 1).is_some_and(|(_, next)| is_word(*next)));
            if !continues {
                break;
            }
            at += 1;
        }
        let end = chars.get(at).map_or(text.len(), |(offset, _)| *offset);
        push_segments(text, start, end, index, &mut tokens);
    }
    tokens
}

fn is_known_key(key: &str, index: &Index) -> bool {
    if index.contains_key(key) {
        return true;
    }
    split_version_suffix(key).is_some_and(|(base, _)| {
        index
            .get(base)
            .is_some_and(|candidates| candidates.iter().any(|candidate| candidate.tokens.len() == 1))
    })
}

fn push_segments(text: &str, start: usize, end: usize, index: &Index, tokens: &mut Vec<Token>) {
    let mut at = start;
    while at < end {
        let ch = text[at..end].chars().next().expect("non-empty token");
        let next_is_word = text[at + ch.len_utf8()..end].chars().next().is_some_and(is_word);
        if !is_word(ch) && !(ch == '.' && next_is_word) {
            at += ch.len_utf8();
            continue;
        }
        let mut known_end = None;
        for (offset, current) in text[at..end].char_indices() {
            let stop = at + offset + current.len_utf8();
            let boundary = stop == end || text[stop..end].chars().next().is_some_and(is_separator);
            if boundary && is_known_key(&key(&text[at..stop]), index) {
                known_end = Some(stop);
            }
        }
        if let Some(stop) = known_end {
            tokens.push(Token {
                start: at,
                end: stop,
                key: key(&text[at..stop]),
            });
            at = stop;
            continue;
        }
        let stop = text[at..end]
            .char_indices()
            .find(|(offset, current)| *offset > 0 && is_separator(*current))
            .map_or(end, |(offset, _)| at + offset);
        tokens.push(Token {
            start: at,
            end: stop,
            key: key(&text[at..stop]),
        });
        at = stop;
    }
}

fn horizontal_gap(text: &str, left_end: usize, right_start: usize) -> bool {
    text[left_end..right_start]
        .chars()
        .all(|ch| ch.is_whitespace() && ch != '\n' && ch != '\r')
}

fn is_version(text: &str) -> bool {
    !text.is_empty()
        && text
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn split_version_suffix(key: &str) -> Option<(&str, &str)> {
    let bytes = key.as_bytes();
    let mut start = bytes.len();
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    if start == bytes.len() {
        return None;
    }
    let suffix = &key[start..];
    let base = &key[..start];
    (start > 0 && is_version(suffix)).then_some((base, suffix))
}

fn case_matches(candidate: &Candidate, surface: &str) -> bool {
    !candidate.case_sensitive || normalize_spelling(surface) == candidate.spelling
}

fn candidate_at<'a>(
    index: &'a Index,
    tokens: &[Token],
    text: &str,
    start: usize,
    first_key: &str,
) -> Option<(&'a Candidate, usize)> {
    let candidates = index.get(first_key)?;
    for candidate in candidates {
        let Some(last) = start.checked_add(candidate.tokens.len() - 1) else {
            continue;
        };
        if last >= tokens.len() {
            continue;
        }
        let complete = (1..candidate.tokens.len()).all(|offset| {
            let previous = &tokens[start + offset - 1];
            let current = &tokens[start + offset];
            current.key == candidate.tokens[offset] && horizontal_gap(text, previous.end, current.start)
        });
        if complete && case_matches(candidate, &text[tokens[start].start..tokens[last].end]) {
            return Some((candidate, last));
        }
    }
    None
}

fn attached_candidate<'a>(
    index: &'a Index,
    text: &str,
    token: &Token,
    base: &str,
    suffix: &str,
) -> Option<&'a Candidate> {
    let end = token.end.checked_sub(suffix.len())?;
    let surface = text.get(token.start..end)?;
    index
        .get(base)?
        .iter()
        .find(|candidate| candidate.versionable && candidate.tokens.len() == 1 && case_matches(candidate, surface))
}

fn clauses(text: &str, field: Field) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if field == Field::Title {
        if let Some(range) = trimmed_range(text, 0, text.len()) {
            ranges.push(range);
        }
        return ranges;
    }
    let mut start = 0;
    for (offset, ch) in text.char_indices() {
        if matches!(ch, '\n' | '\r' | '•' | ';') {
            if let Some(range) = trimmed_range(text, start, offset) {
                ranges.push(range);
            }
            start = offset + ch.len_utf8();
        }
    }
    if let Some(range) = trimmed_range(text, start, text.len()) {
        ranges.push(range);
    }
    ranges
}

fn trimmed_range(text: &str, start: usize, end: usize) -> Option<Range<usize>> {
    let slice = text.get(start..end)?;
    let first = slice.char_indices().find(|(_, ch)| !ch.is_whitespace())?.0;
    let last = slice
        .char_indices()
        .rev()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(offset, ch)| offset + ch.len_utf8())?;
    Some(start + first..start + last)
}

struct Line {
    range: Range<usize>,
    is_bullet: bool,
    heading: Option<Range<usize>>,
}

struct Context {
    clauses: Vec<Range<usize>>,
    lines: Vec<Line>,
}

fn context(text: &str, field: Field) -> Context {
    let clauses = clauses(text, field);
    if field == Field::Title {
        return Context {
            clauses,
            lines: Vec::new(),
        };
    }

    let mut raw_lines = Vec::new();
    let mut start = 0;
    for (offset, ch) in text.char_indices() {
        if matches!(ch, '\n' | '\r') {
            raw_lines.push((start, offset));
            start = offset + ch.len_utf8();
        }
    }
    raw_lines.push((start, text.len()));

    let mut lines: Vec<Line> = raw_lines
        .into_iter()
        .filter_map(|(start, end)| {
            let range = trimmed_range(text, start, end)?;
            let is_bullet = text[range.clone()].starts_with('•');
            Some(Line {
                range,
                is_bullet,
                heading: None,
            })
        })
        .collect();

    let mut current_heading = None;
    for position in 0..lines.len() {
        let ends_with_colon = text[lines[position].range.clone()].ends_with(':');
        let followed_by_bullet = lines.get(position + 1).is_some_and(|next| next.is_bullet);
        if !lines[position].is_bullet && (ends_with_colon || followed_by_bullet) {
            current_heading = Some(lines[position].range.clone());
        } else {
            lines[position].heading = current_heading.clone();
        }
    }

    Context { clauses, lines }
}

impl Context {
    fn clause(&self, token: &Token) -> Range<usize> {
        self.clauses
            .iter()
            .find(|range| range.start <= token.start && token.end <= range.end)
            .cloned()
            .unwrap_or(token.start..token.end)
    }

    fn heading(&self, token: &Token) -> Option<Range<usize>> {
        self.lines
            .iter()
            .find(|line| line.range.start <= token.start && token.start < line.range.end)
            .and_then(|line| line.heading.clone())
    }
}

fn scan(catalog: &Catalog, field: Field, text: &str, mentions: &mut Vec<Mention>) {
    let tokens = tokenize(text, &catalog.index);
    if tokens.is_empty() {
        return;
    }
    let context = context(text, field);
    let mut at = 0;
    while at < tokens.len() {
        let token = &tokens[at];
        let mut found = candidate_at(&catalog.index, &tokens, text, at, &token.key)
            .map(|(candidate, last)| (candidate, last, None));

        if found.is_none()
            && let Some((base, suffix)) = split_version_suffix(&token.key)
            && let Some(candidate) = attached_candidate(&catalog.index, text, token, base, suffix)
        {
            let raw_suffix = &text[token.end - suffix.len()..token.end];
            found = Some((candidate, at, Some(raw_suffix.to_string())));
        }

        let Some((candidate, last, attached_version)) = found else {
            at += 1;
            continue;
        };

        let end = attached_version
            .as_ref()
            .map_or(tokens[last].end, |version| tokens[last].end - version.len());
        let span = token.start..end;
        let mut version = attached_version;
        let mut consumed = last;
        if version.is_none()
            && candidate.versionable
            && let Some(next) = tokens.get(last + 1)
            && horizontal_gap(text, tokens[last].end, next.start)
            && is_version(&next.key)
        {
            version = Some(text[next.start..next.end].to_string());
            consumed = last + 1;
        }

        mentions.push(Mention {
            topic_id: candidate.topic_id,
            field,
            span,
            version,
            heading: context.heading(token),
            clause: context.clause(token),
        });
        at = consumed + 1;
    }
}

pub(super) fn mentions(catalog: &Catalog, job: &JobPayload) -> Vec<Mention> {
    let mut mentions = Vec::new();
    if let Some(title) = job.title.as_deref() {
        scan(catalog, Field::Title, title, &mut mentions);
    }
    if let Some(description) = job.description.as_deref() {
        scan(catalog, Field::Description, description, &mut mentions);
    }
    mentions
}
