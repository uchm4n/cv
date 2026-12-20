use std::ops::Range;

use serde_json::Value;
use unicode_normalization::char::is_combining_mark;

use crate::models::{Intent, JobPayload, Observation};

use super::{Field, key};

const MAX_OBSERVATIONS: usize = 32;
const MAX_TERM_CHARS: usize = 96;
const MAX_CATEGORY_CHARS: usize = 64;
const MAX_EVIDENCE_CHARS: usize = 320;

const CATEGORIES: &[&str] = &[
    "Languages",
    "Frameworks and runtimes",
    "Databases",
    "Infrastructure",
    "Engineering practices",
    "Professional skills",
    "Other",
];

const BOUNDARY_WORDS: &[&str] = &["and", "but", "while", "whereas", "however", "although", "though"];

const PREFERRED_PHRASES: &[&[&str]] = &[
    &["preferred"],
    &["prefer"],
    &["preferably"],
    &["plus"],
    &["a", "plus"],
    &["nice", "to", "have"],
    &["good", "to", "have"],
    &["great", "to", "have"],
    &["bonus"],
    &["bonuses"],
    &["desirable"],
    &["desired"],
    &["ideally"],
    &["advantage"],
    &["advantageous"],
    &["optional"],
    &["helpful"],
    &["extra", "credit"],
    &["would", "be", "great"],
];

const REQUIRED_PHRASES: &[&[&str]] = &[
    &["must"],
    &["required"],
    &["require"],
    &["requires"],
    &["requiring"],
    &["requirement"],
    &["requirements"],
    &["mandatory"],
    &["essential"],
    &["need"],
    &["needs"],
    &["needed"],
    &["proficient"],
    &["proficiency"],
    &["expertise"],
    &["skilled"],
    &["knowledge", "of"],
    &["experience", "with"],
    &["experience", "in"],
    &["familiarity", "with"],
    &["working", "knowledge"],
    &["hands", "on"],
];

const ACTION_VERBS: &[&str] = &[
    "mentor",
    "mentors",
    "mentoring",
    "mentored",
    "coach",
    "coaches",
    "coaching",
    "lead",
    "leads",
    "leading",
    "manage",
    "manages",
    "managing",
    "collaborate",
    "collaborates",
    "collaborating",
    "communicate",
    "communicates",
    "communicating",
    "present",
    "presents",
    "presenting",
    "own",
    "owns",
    "owning",
    "build",
    "builds",
    "building",
    "design",
    "designs",
    "designing",
    "develop",
    "develops",
    "developing",
    "maintain",
    "maintains",
    "maintaining",
    "implement",
    "implements",
    "implementing",
    "deploy",
    "deploys",
    "deploying",
    "operate",
    "operates",
    "operating",
    "partner",
    "partners",
    "partnering",
    "guide",
    "guides",
    "guiding",
    "support",
    "supports",
    "supporting",
    "architect",
    "architects",
    "architecting",
    "deliver",
    "delivers",
    "delivering",
    "create",
    "creates",
    "creating",
    "write",
    "writes",
    "writing",
    "test",
    "tests",
    "testing",
    "document",
    "documents",
    "documenting",
    "review",
    "reviews",
    "reviewing",
    "work",
    "works",
    "working",
];

pub fn ground(job: &JobPayload, value: Option<&Value>) -> (Option<Vec<Observation>>, bool) {
    let Some(Value::Array(items)) = value else {
        return (None, false);
    };
    if items.len() > MAX_OBSERVATIONS {
        return (None, false);
    }

    let mut complete = true;
    let mut observations = Vec::new();
    for item in items {
        match ground_item(job, item) {
            Some(observation) => observations.push(observation),
            None => complete = false,
        }
    }

    (Some(observations), complete)
}

fn ground_item(job: &JobPayload, value: &Value) -> Option<Observation> {
    let object = value.as_object()?;
    let term = object.get("term")?.as_str()?.trim();
    let category = object.get("category")?.as_str()?.trim();
    let intent = parse_intent(object.get("intent")?.as_str()?)?;
    let evidence = object.get("evidence")?.as_str()?.trim();

    if term.is_empty() || evidence.is_empty() {
        return None;
    }
    if term.chars().count() > MAX_TERM_CHARS
        || category.chars().count() > MAX_CATEGORY_CHARS
        || evidence.chars().count() > MAX_EVIDENCE_CHARS
    {
        return None;
    }

    let term_atoms = atoms(term);
    let evidence_atoms = atoms(evidence);
    if term_atoms.is_empty() || evidence_atoms.is_empty() {
        return None;
    }

    let title = job.title.as_deref().map(|text| FieldLayout::new(text, Field::Title));
    let description = job
        .description
        .as_deref()
        .map(|text| FieldLayout::new(text, Field::Description));
    let layouts = [title.as_ref(), description.as_ref()];

    let mut occurrences = Vec::new();
    for layout in layouts.into_iter().flatten() {
        let field_atoms = atoms(layout.text);
        let evidence_starts = find_atoms(&field_atoms, &evidence_atoms);
        for evidence_start in evidence_starts {
            let evidence_end = evidence_start + evidence_atoms.len();
            let evidence_span = field_atoms[evidence_start].start..field_atoms[evidence_end - 1].end;
            let term_positions = find_atoms(&field_atoms[evidence_start..evidence_end], &term_atoms);
            for offset in term_positions {
                let term_start = evidence_start + offset;
                let term_end = term_start + term_atoms.len();
                let term_span = field_atoms[term_start].start..field_atoms[term_end - 1].end;
                occurrences.push(Occurrence {
                    field: layout.field,
                    evidence_span: evidence_span.clone(),
                    term_span,
                });
            }
        }
    }

    if occurrences.is_empty() {
        return None;
    }

    for occurrence in &occurrences {
        let layout = layout_for(layouts, occurrence.field)?;
        let cues = exclusion_cues(layout, &occurrence.term_span);
        if cues
            .iter()
            .any(|cue| occurrence.evidence_span.start > cue.start || cue.end > occurrence.evidence_span.end)
        {
            return None;
        }
    }

    let contexts: Vec<Intent> = occurrences
        .iter()
        .filter(|occurrence| occurrence.field == Field::Description)
        .filter_map(|occurrence| {
            layout_for(layouts, occurrence.field).map(|layout| context_intent(layout, &occurrence.term_span))
        })
        .collect();
    let conflict = contexts
        .iter()
        .enumerate()
        .any(|(index, left)| contexts[index + 1..].iter().any(|right| conflicts(*left, *right)));

    let first = &occurrences[0];
    let layout = layout_for(layouts, first.field)?;
    let source_evidence = layout.text.get(first.evidence_span.clone())?.to_string();

    Some(Observation {
        term: term.to_string(),
        category: canonical_category(category),
        intent: if conflict { Intent::Review } else { intent },
        evidence: source_evidence,
    })
}

struct Occurrence {
    field: Field,
    evidence_span: Range<usize>,
    term_span: Range<usize>,
}

fn layout_for<'a>(layouts: [Option<&'a FieldLayout<'a>>; 2], field: Field) -> Option<&'a FieldLayout<'a>> {
    layouts.into_iter().flatten().find(|layout| layout.field == field)
}

fn parse_intent(value: &str) -> Option<Intent> {
    match value {
        "required" => Some(Intent::Required),
        "alternative" => Some(Intent::Alternative),
        "preferred" => Some(Intent::Preferred),
        "responsibility" => Some(Intent::Responsibility),
        "review" => Some(Intent::Review),
        "mention" => Some(Intent::Mention),
        "excluded" => Some(Intent::Excluded),
        _ => None,
    }
}

fn conflicts(left: Intent, right: Intent) -> bool {
    left != right && left != Intent::Mention && right != Intent::Mention
}

fn canonical_category(category: &str) -> String {
    let normalized = key(category);
    if normalized.is_empty() {
        return "Other".to_string();
    }
    CATEGORIES
        .iter()
        .find(|candidate| key(candidate) == normalized)
        .map_or_else(|| "Other".to_string(), |candidate| (*candidate).to_string())
}

struct Atom {
    key: String,
    start: usize,
    end: usize,
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || is_combining_mark(ch)
}

fn atoms(text: &str) -> Vec<Atom> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut result = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let (start, ch) = chars[at];
        if ch.is_whitespace() {
            at += 1;
            continue;
        }
        if is_word(ch) || (ch == '.' && chars.get(at + 1).is_some_and(|(_, next)| is_word(*next))) {
            let starts_with_digit = ch.is_ascii_digit();
            at += 1;
            while at < chars.len() {
                let current = chars[at].1;
                if !starts_with_digit && current.is_ascii_digit() {
                    break;
                }
                let continues = is_word(current)
                    || current == '+'
                    || current == '#'
                    || (current == '.' && chars.get(at + 1).is_some_and(|(_, next)| is_word(*next)));
                if !continues {
                    break;
                }
                at += 1;
            }
            let end = chars.get(at).map_or(text.len(), |(offset, _)| *offset);
            result.push(Atom {
                key: key(&text[start..end]),
                start,
                end,
            });
        } else {
            let end = start + ch.len_utf8();
            result.push(Atom {
                key: ch.to_string(),
                start,
                end,
            });
            at += 1;
        }
    }
    result
}

fn find_atoms(haystack: &[Atom], needle: &[Atom]) -> Vec<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    (0..=haystack.len() - needle.len())
        .filter(|&start| {
            haystack[start..start + needle.len()]
                .iter()
                .zip(needle)
                .all(|(left, right)| left.key == right.key)
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SectionKind {
    Required,
    Preferred,
    Responsibility,
    Mention,
    Excluded,
}

struct LineInfo {
    range: Range<usize>,
    section: Option<SectionKind>,
    is_heading_line: bool,
}

struct FieldLayout<'a> {
    text: &'a str,
    field: Field,
    clauses: Vec<Range<usize>>,
    lines: Vec<LineInfo>,
}

impl<'a> FieldLayout<'a> {
    fn new(text: &'a str, field: Field) -> Self {
        let clauses = clause_ranges(text, field);
        if field == Field::Title {
            return Self {
                text,
                field,
                clauses,
                lines: Vec::new(),
            };
        }

        let mut raw_lines = Vec::new();
        let mut start = 0;
        for (offset, ch) in text.char_indices() {
            if matches!(ch, '\n' | '\r') {
                if let Some(range) = trimmed_range(text, start, offset) {
                    raw_lines.push((range.clone(), is_bullet_line(&text[range])));
                }
                start = offset + ch.len_utf8();
            }
        }
        if let Some(range) = trimmed_range(text, start, text.len()) {
            raw_lines.push((range.clone(), is_bullet_line(&text[range])));
        }

        let mut lines = Vec::with_capacity(raw_lines.len());
        let mut current_section: Option<SectionKind> = None;
        for (index, (range, is_bullet)) in raw_lines.iter().enumerate() {
            let line_text = &text[range.clone()];
            let semantic = (!*is_bullet).then(|| semantic_section(line_text)).flatten();
            let trailing_colon = !*is_bullet && line_text.ends_with(':');
            let followed_by_bullet = raw_lines.get(index + 1).is_some_and(|(_, bullet)| *bullet);
            let heading_like = !*is_bullet && looks_like_heading_label(line_text);
            let inline = if !*is_bullet && !trailing_colon {
                inline_heading(text, range)
            } else {
                None
            };

            if let Some((_prefix, kind)) = inline {
                current_section = Some(kind);
                lines.push(LineInfo {
                    range: range.clone(),
                    section: Some(kind),
                    is_heading_line: false,
                });
            } else if !*is_bullet && (semantic.is_some() || ((trailing_colon || followed_by_bullet) && heading_like)) {
                current_section = semantic;
                lines.push(LineInfo {
                    range: range.clone(),
                    section: semantic,
                    is_heading_line: true,
                });
            } else {
                lines.push(LineInfo {
                    range: range.clone(),
                    section: current_section,
                    is_heading_line: false,
                });
            }
        }

        Self {
            text,
            field,
            clauses,
            lines,
        }
    }

    fn line_at(&self, offset: usize) -> Option<&LineInfo> {
        self.lines
            .iter()
            .find(|line| line.range.start <= offset && offset < line.range.end)
    }

    fn clause_at(&self, span: &Range<usize>) -> Range<usize> {
        self.clauses
            .iter()
            .find(|range| range.start <= span.start && span.end <= range.end)
            .cloned()
            .unwrap_or_else(|| span.clone())
    }

    fn sentence_at(&self, span: &Range<usize>) -> Range<usize> {
        let clause = self.clause_at(span);
        let mut start = clause.start;
        let mut sentences = Vec::new();
        let slice = &self.text[clause.clone()];
        let mut iter = slice.char_indices().peekable();
        while let Some((offset, ch)) = iter.next() {
            if matches!(ch, '.' | '!' | '?') {
                let next = iter.peek().map(|(_, next)| *next);
                let boundary = next.is_none() || next.is_some_and(char::is_whitespace);
                if boundary {
                    let end = clause.start + offset + ch.len_utf8();
                    if let Some(range) = trimmed_range(self.text, start, end) {
                        sentences.push(range);
                    }
                    start = end;
                }
            }
        }
        if let Some(range) = trimmed_range(self.text, start, clause.end) {
            sentences.push(range);
        }
        sentences
            .into_iter()
            .find(|range| range.start <= span.start && span.end <= range.end)
            .unwrap_or(clause)
    }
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

fn is_bullet_line(line: &str) -> bool {
    line.starts_with('•') || line.starts_with("- ") || line.starts_with("* ") || line == "-" || line == "*"
}

fn clause_ranges(text: &str, field: Field) -> Vec<Range<usize>> {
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

fn inline_heading(text: &str, line: &Range<usize>) -> Option<(Range<usize>, SectionKind)> {
    let line_text = &text[line.clone()];
    let colon = line_text.find(':')?;
    if colon + 1 >= line_text.trim_end().len() {
        return None;
    }
    let prefix = &line_text[..colon];
    let kind = semantic_section(prefix)?;
    let end = line.start + colon + 1;
    Some((line.start..end, kind))
}

fn looks_like_heading_label(label: &str) -> bool {
    let trimmed = label.trim();
    let base = trimmed.trim_end_matches(':').trim();
    if base.is_empty() || base.contains(':') {
        return false;
    }
    if base.chars().any(|ch| matches!(ch, '.' | '!' | '?')) {
        return false;
    }
    let count = plain_words(base).split_whitespace().count();
    (1..=5).contains(&count)
}

fn semantic_section(label: &str) -> Option<SectionKind> {
    let words = plain_words(label);
    if words.is_empty() {
        return None;
    }
    let heading_like = looks_like_heading_label(label) || label.trim().ends_with(':');
    let bare = label.trim().trim_end_matches(':').trim();
    let sentence_punctuation = bare.chars().any(|ch| matches!(ch, '.' | '!' | '?'));
    let padded = format!(" {words} ");
    let has = |phrases: &[&str]| {
        phrases.iter().any(|phrase| {
            words.as_str() == *phrase
                || ((heading_like || (!sentence_punctuation && words.starts_with(&format!("{phrase} "))))
                    && padded.contains(&format!(" {phrase} ")))
        })
    };

    const PREFERRED: &[&str] = &[
        "preferred",
        "preferred qualifications",
        "preferred skills",
        "nice to have",
        "nice to haves",
        "bonus",
        "bonus points",
        "bonus skills",
        "plus",
        "pluses",
        "a plus",
        "good to have",
        "great to have",
        "desirable",
        "desired",
        "desired skills",
        "advantageous",
        "extra credit",
        "optional",
        "would be a plus",
        "nice if you have",
        "if you have",
    ];
    const REQUIRED: &[&str] = &[
        "requirements",
        "requirement",
        "required",
        "required skills",
        "required qualifications",
        "minimum requirements",
        "minimum qualifications",
        "basic qualifications",
        "qualifications",
        "must have",
        "must haves",
        "what you need",
        "what you ll need",
        "what we re looking for",
        "what we are looking for",
        "what we need",
        "what you bring",
        "key skills",
        "your skills",
        "skills",
        "technical skills",
        "core skills",
        "you have",
        "you should have",
        "essential",
        "essential skills",
        "experience required",
        "tech requirements",
    ];
    const RESPONSIBILITY: &[&str] = &[
        "responsibilities",
        "responsibility",
        "your responsibilities",
        "key responsibilities",
        "role responsibilities",
        "duties",
        "what you ll do",
        "what you will do",
        "what you do",
        "what you ll be doing",
        "what you will be doing",
        "the role",
        "about the role",
        "day to day",
        "you will",
        "your impact",
        "how you ll make an impact",
        "the job",
    ];
    const MENTION: &[&str] = &[
        "benefits",
        "benefits perks",
        "perks",
        "what we offer",
        "we offer",
        "why join us",
        "why you ll love it",
        "about us",
        "who we are",
        "compensation",
        "equal opportunity",
        "our stack",
        "tech stack",
        "our tech stack",
        "technologies we use",
        "tools we use",
    ];
    const EXCLUDED: &[&str] = &[
        "legacy",
        "legacy stack",
        "old stack",
        "deprecated",
        "obsolete",
        "phased out",
        "what we re moving away from",
        "not required",
        "not used",
        "no longer used",
        "no longer using",
        "no longer required",
        "no longer",
    ];

    if has(EXCLUDED) {
        Some(SectionKind::Excluded)
    } else if has(PREFERRED) {
        Some(SectionKind::Preferred)
    } else if has(REQUIRED) {
        Some(SectionKind::Required)
    } else if has(RESPONSIBILITY) {
        Some(SectionKind::Responsibility)
    } else if has(MENTION) {
        Some(SectionKind::Mention)
    } else {
        None
    }
}

fn plain_words(text: &str) -> String {
    let normalized = key(text);
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in normalized.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words.join(" ")
}

struct Word {
    start: usize,
    end: usize,
    text: String,
}

fn words(text: &str) -> Vec<Word> {
    let mut result = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut at = 0;
    while at < chars.len() {
        let (start, ch) = chars[at];
        if !ch.is_alphanumeric() {
            at += 1;
            continue;
        }
        at += 1;
        let mut end = start + ch.len_utf8();
        while at < chars.len() {
            let (offset, current) = chars[at];
            if current.is_alphanumeric() {
                end = offset + current.len_utf8();
                at += 1;
            } else {
                break;
            }
        }
        result.push(Word {
            start,
            end,
            text: text[start..end].to_ascii_lowercase(),
        });
    }
    result
}

fn segment_bounds(sentence: &str, unit: &Range<usize>, words: &[Word]) -> (usize, usize) {
    let mut start = 0;
    let mut end = sentence.len();
    for (offset, ch) in sentence.char_indices() {
        if ch == ',' {
            if offset < unit.start {
                start = start.max(offset + 1);
            } else if offset >= unit.end {
                end = end.min(offset);
            }
        }
    }
    for word in words {
        if BOUNDARY_WORDS.contains(&word.text.as_str()) {
            if word.end <= unit.start {
                start = start.max(word.end);
            }
            if word.start >= unit.end {
                end = end.min(word.start);
            }
        }
    }
    (start, end.min(sentence.len()))
}

fn segment_for(layout: &FieldLayout<'_>, term_span: &Range<usize>) -> Range<usize> {
    let sentence = layout.sentence_at(term_span);
    let sentence_text = &layout.text[sentence.clone()];
    let term_rel = term_span.start - sentence.start..term_span.end - sentence.start;
    let sentence_words = words(sentence_text);
    let (start, end) = segment_bounds(sentence_text, &term_rel, &sentence_words);
    sentence.start + start..sentence.start + end
}

fn sequence_range(words: &[&Word], phrase: &[&str]) -> Option<Range<usize>> {
    if phrase.is_empty() || words.len() < phrase.len() {
        return None;
    }
    (0..=words.len() - phrase.len()).find_map(|start| {
        phrase
            .iter()
            .enumerate()
            .all(|(offset, part)| words[start + offset].text == *part)
            .then(|| words[start].start..words[start + phrase.len() - 1].end)
    })
}

fn prefix_range(words: &[&Word], phrase: &[&str]) -> Option<Range<usize>> {
    if words.len() < phrase.len() {
        return None;
    }
    words
        .iter()
        .zip(phrase)
        .all(|(word, part)| word.text == *part)
        .then(|| words[0].start..words[phrase.len() - 1].end)
}

fn suffix_range(words: &[&Word], phrase: &[&str]) -> Option<Range<usize>> {
    if words.len() < phrase.len() {
        return None;
    }
    let start = words.len() - phrase.len();
    words[start..]
        .iter()
        .zip(phrase)
        .all(|(word, part)| word.text == *part)
        .then(|| words[start].start..words.last().expect("non-empty phrase").end)
}

fn historical_cue(words: &[&Word], unit: &Range<usize>) -> Option<Range<usize>> {
    let before: Vec<&Word> = words.iter().copied().filter(|word| word.end <= unit.start).collect();
    let after: Vec<&Word> = words.iter().copied().filter(|word| word.start >= unit.end).collect();

    const BEFORE: &[&[&str]] = &[
        &["migrated", "away", "from"],
        &["migrated", "from"],
        &["moved", "away", "from"],
        &["moved", "from"],
        &["moving", "away", "from"],
        &["moving", "from"],
        &["migrating", "away", "from"],
        &["migrating", "from"],
        &["migrated", "off"],
        &["moved", "off"],
        &["moving", "off"],
        &["migrating", "off"],
        &["replaced"],
        &["removed"],
        &["removing"],
        &["dropping"],
        &["dropped"],
        &["deprecated"],
        &["legacy"],
        &["obsolete"],
        &["phased", "out"],
        &["phasing", "out"],
    ];
    for phrase in BEFORE {
        if let Some(range) = suffix_range(&before, phrase) {
            return Some(range);
        }
    }
    let tail_start = before.len().saturating_sub(5);
    if let Some(range) = sequence_range(&before[tail_start..], &["no", "longer"]) {
        return Some(range);
    }

    const AFTER: &[&[&str]] = &[
        &["is", "deprecated"],
        &["is", "legacy"],
        &["is", "obsolete"],
        &["was", "removed"],
        &["is", "removed"],
        &["is", "being", "removed"],
        &["is", "no", "longer", "used"],
        &["is", "no", "longer", "supported"],
        &["has", "been", "replaced"],
        &["was", "migrated", "away", "from"],
        &["is", "being", "phased", "out"],
        &["will", "be", "removed"],
        &["to", "be", "deprecated"],
    ];
    AFTER.iter().find_map(|phrase| prefix_range(&after, phrase))
}

fn negation_cue(words: &[&Word], unit: &Range<usize>) -> Option<Range<usize>> {
    let before: Vec<&Word> = words.iter().copied().filter(|word| word.end <= unit.start).collect();
    let after: Vec<&Word> = words.iter().copied().filter(|word| word.start >= unit.end).collect();
    let before_tail = &before[before.len().saturating_sub(6)..];
    let after_head = &after[..after.len().min(7)];

    const AFTER: &[&[&str]] = &[
        &["not", "required"],
        &["not", "require"],
        &["not", "requires"],
        &["not", "necessary"],
        &["not", "needed"],
        &["not", "mandatory"],
        &["not", "essential"],
        &["not", "expected"],
        &["not", "a", "requirement"],
        &["isn", "t", "required"],
        &["isn", "t", "necessary"],
        &["isn", "t", "needed"],
        &["aren", "t", "required"],
        &["doesn", "t", "require"],
        &["doesn", "t", "need"],
        &["don", "t", "need"],
        &["don", "t", "require"],
        &["doesnt", "require"],
        &["dont", "need"],
        &["isnt", "required"],
        &["no", "longer", "required"],
        &["no", "longer", "needed"],
    ];
    if let Some(range) = AFTER.iter().find_map(|phrase| sequence_range(after_head, phrase)) {
        return Some(range);
    }

    if sequence_range(before_tail, &["not", "only"]).is_some()
        || sequence_range(before_tail, &["no", "doubt"]).is_some()
    {
        return None;
    }
    before_tail.iter().rev().find_map(|word| {
        matches!(
            word.text.as_str(),
            "no" | "not"
                | "without"
                | "never"
                | "neither"
                | "don"
                | "doesn"
                | "isn"
                | "aren"
                | "won"
                | "cannot"
                | "cant"
                | "dont"
                | "doesnt"
                | "isnt"
        )
        .then(|| word.start..word.end)
    })
}

fn exclusion_cues(layout: &FieldLayout<'_>, term_span: &Range<usize>) -> Vec<Range<usize>> {
    let segment = segment_for(layout, term_span);
    let segment_text = &layout.text[segment.clone()];
    let segment_words = words(segment_text);
    let unit = term_span.start - segment.start..term_span.end - segment.start;
    let borrowed: Vec<&Word> = segment_words.iter().collect();
    let mut cues = Vec::new();
    for range in [historical_cue(&borrowed, &unit), negation_cue(&borrowed, &unit)]
        .into_iter()
        .flatten()
    {
        cues.push(segment.start + range.start..segment.start + range.end);
    }
    cues
}

fn has_phrase(words: &[&Word], phrases: &[&[&str]]) -> bool {
    phrases.iter().any(|phrase| sequence_range(words, phrase).is_some())
}

fn context_intent(layout: &FieldLayout<'_>, term_span: &Range<usize>) -> Intent {
    if layout.field == Field::Title {
        return Intent::Mention;
    }
    let segment = segment_for(layout, term_span);
    let segment_text = &layout.text[segment.clone()];
    let segment_words = words(segment_text);
    let unit = term_span.start - segment.start..term_span.end - segment.start;
    let borrowed: Vec<&Word> = segment_words.iter().collect();
    let has_negation = historical_cue(&borrowed, &unit).is_some() || negation_cue(&borrowed, &unit).is_some();
    if has_negation {
        return Intent::Excluded;
    }
    if has_phrase(&borrowed, PREFERRED_PHRASES) {
        return Intent::Preferred;
    }
    if has_phrase(&borrowed, REQUIRED_PHRASES) {
        return Intent::Required;
    }

    let line = layout.line_at(term_span.start);
    let section = line.and_then(|line| line.section);
    if section == Some(SectionKind::Excluded) {
        return Intent::Excluded;
    }
    let will = segment_words.iter().any(|word| word.text == "will");
    let action = segment_words
        .iter()
        .any(|word| ACTION_VERBS.contains(&word.text.as_str()));
    if will || action {
        return Intent::Responsibility;
    }
    if let Some(kind) = section {
        return section_intent(kind);
    }
    if line.is_some_and(|line| line.is_heading_line) {
        return Intent::Mention;
    }
    Intent::Mention
}

fn section_intent(kind: SectionKind) -> Intent {
    match kind {
        SectionKind::Required => Intent::Required,
        SectionKind::Preferred => Intent::Preferred,
        SectionKind::Responsibility => Intent::Responsibility,
        SectionKind::Mention => Intent::Mention,
        SectionKind::Excluded => Intent::Excluded,
    }
}
